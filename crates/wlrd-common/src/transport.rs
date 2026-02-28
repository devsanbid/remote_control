//! QUIC transport layer with multiplexed streams.
//!
//! ## Stream Architecture
//!
//! | Stream | Direction | Purpose |
//! |--------|-----------|---------|
//! | 0 (bidi) | Bidirectional | Control (ping/pong, quality, resolution) |
//! | 1 (uni)  | Server → Client | Video frames |
//! | 2 (uni)  | Server → Client | Audio (future) |
//! | 3 (uni)  | Client → Server | Input events |

use std::net::SocketAddr;
use std::sync::Arc;

use quinn::{
    ClientConfig as QuinnClientConfig, Connection, Endpoint, RecvStream, SendStream,
    ServerConfig as QuinnServerConfig, TransportConfig,
};
use thiserror::Error;
use tokio::time::Duration;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("QUIC connection error: {0}")]
    Connection(#[from] quinn::ConnectionError),

    #[error("QUIC connect error: {0}")]
    Connect(#[from] quinn::ConnectError),

    #[error("QUIC write error: {0}")]
    Write(#[from] quinn::WriteError),

    #[error("QUIC read error: {0}")]
    ReadExact(#[from] quinn::ReadExactError),

    #[error("QUIC read error: {0}")]
    ReadToEnd(#[from] quinn::ReadToEndError),

    #[error("TLS error: {0}")]
    Rustls(#[from] rustls::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("stream closed unexpectedly")]
    StreamClosed,

    #[error("rcgen error: {0}")]
    Rcgen(#[from] rcgen::Error),
}

/// QUIC transport abstraction.
pub struct QuicTransport;

impl QuicTransport {
    /// Create a QUIC server endpoint with BBR congestion control.
    pub fn server_endpoint(bind_addr: SocketAddr) -> Result<Endpoint, TransportError> {
        let (server_config, _cert) = Self::generate_server_config()?;
        let endpoint = Endpoint::server(server_config, bind_addr)?;
        tracing::info!(%bind_addr, "QUIC server listening");
        Ok(endpoint)
    }

    /// Create a QUIC client endpoint.
    pub fn client_endpoint(bind_addr: SocketAddr) -> Result<Endpoint, TransportError> {
        let mut endpoint = Endpoint::client(bind_addr)?;
        endpoint.set_default_client_config(Self::insecure_client_config());
        Ok(endpoint)
    }

    /// Build transport config optimized for low-latency streaming.
    fn transport_config() -> TransportConfig {
        let mut config = TransportConfig::default();

        // BBR congestion control (better than CUBIC for LAN streaming)
        config.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));

        // Keep-alive to prevent NAT timeout
        config.keep_alive_interval(Some(Duration::from_secs(5)));

        // Idle timeout
        config.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));

        // Increase stream receive window for video
        config.stream_receive_window(quinn::VarInt::from_u32(4 * 1024 * 1024)); // 4 MiB

        // Increase connection receive window
        config.receive_window(quinn::VarInt::from_u32(16 * 1024 * 1024)); // 16 MiB

        // Increase max data per stream
        config.send_window(4 * 1024 * 1024); // 4 MiB

        config
    }

    /// Generate self-signed TLS config for the server.
    /// Note: In production, TLS is used only for QUIC handshake;
    /// application-level encryption uses Noise Protocol.
    fn generate_server_config() -> Result<(QuinnServerConfig, Vec<u8>), TransportError> {
        let key_pair = rcgen::KeyPair::generate()?;
        let cert_params = rcgen::CertificateParams::new(vec!["wlrd-server".into()])?;
        let cert = cert_params.self_signed(&key_pair)?;
        let cert_der = cert.der().to_vec();
        let key_der = key_pair.serialize_der();

        let cert_chain = vec![rustls::pki_types::CertificateDer::from(cert_der.clone())];
        let key = rustls::pki_types::PrivateKeyDer::try_from(key_der)
            .map_err(|e| TransportError::Io(std::io::Error::other(format!("key error: {e}"))))?;

        let mut server_crypto = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(cert_chain, key)?;
        server_crypto.alpn_protocols = vec![b"wlrd/1".to_vec()];

        let quinn_server_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto)
            .map_err(|e| {
                TransportError::Io(std::io::Error::other(format!("quinn crypto error: {e}")))
            })?;

        let mut server_config = QuinnServerConfig::with_crypto(Arc::new(quinn_server_crypto));
        server_config.transport_config(Arc::new(Self::transport_config()));

        Ok((server_config, cert_der))
    }

    /// Client config that skips certificate verification.
    /// Security is provided by the Noise Protocol layer, not TLS.
    fn insecure_client_config() -> QuinnClientConfig {
        let mut crypto = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(SkipServerVerification))
            .with_no_client_auth();
        crypto.alpn_protocols = vec![b"wlrd/1".to_vec()];

        let quinn_client_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
            .expect("failed to create QUIC client crypto config");

        let mut client_config = QuinnClientConfig::new(Arc::new(quinn_client_crypto));
        client_config.transport_config(Arc::new(Self::transport_config()));
        client_config
    }
}

/// Multiplexed connection with named streams.
pub struct MultiplexedConnection {
    connection: Connection,
}

impl MultiplexedConnection {
    /// Wrap a quinn Connection.
    pub fn new(connection: Connection) -> Self {
        Self { connection }
    }

    /// Get the underlying connection.
    pub fn inner(&self) -> &Connection {
        &self.connection
    }

    /// Open a bidirectional stream (for control channel).
    pub async fn open_control(&self) -> Result<(SendStream, RecvStream), TransportError> {
        let (send, recv) = self.connection.open_bi().await?;
        tracing::debug!("opened control stream (bidirectional)");
        Ok((send, recv))
    }

    /// Open a unidirectional send stream (for video or audio).
    pub async fn open_video_send(&self) -> Result<SendStream, TransportError> {
        let send = self.connection.open_uni().await?;
        tracing::debug!("opened video send stream (unidirectional)");
        Ok(send)
    }

    /// Accept a unidirectional receive stream (client side, for video).
    pub async fn accept_video_recv(&self) -> Result<RecvStream, TransportError> {
        let recv = self.connection.accept_uni().await?;
        tracing::debug!("accepted video recv stream (unidirectional)");
        Ok(recv)
    }

    /// Open a unidirectional send stream (for input events, client side).
    pub async fn open_input_send(&self) -> Result<SendStream, TransportError> {
        let send = self.connection.open_uni().await?;
        tracing::debug!("opened input send stream (unidirectional)");
        Ok(send)
    }

    /// Accept a unidirectional receive stream (server side, for input).
    pub async fn accept_input_recv(&self) -> Result<RecvStream, TransportError> {
        let recv = self.connection.accept_uni().await?;
        tracing::debug!("accepted input recv stream (unidirectional)");
        Ok(recv)
    }

    /// Accept a bidirectional stream (server side, for control).
    pub async fn accept_control(&self) -> Result<(SendStream, RecvStream), TransportError> {
        let (send, recv) = self.connection.accept_bi().await?;
        tracing::debug!("accepted control stream (bidirectional)");
        Ok((send, recv))
    }

    /// Get the remote address.
    pub fn remote_addr(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    /// Get connection statistics.
    pub fn stats(&self) -> quinn::ConnectionStats {
        self.connection.stats()
    }

    /// Close the connection gracefully.
    pub fn close(&self, reason: &str) {
        self.connection
            .close(quinn::VarInt::from_u32(0), reason.as_bytes());
    }
}

// ---------------------------------------------------------------------------
// TLS certificate verification skip (security via Noise Protocol instead)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct SkipServerVerification;

impl rustls::client::danger::ServerCertVerifier for SkipServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        // TLS is only used for QUIC transport bootstrapping.
        // Real authentication happens via Noise Protocol IK handshake
        // over the established QUIC connection.
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
            rustls::SignatureScheme::ED25519,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA384,
            rustls::SignatureScheme::RSA_PSS_SHA512,
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA384,
            rustls::SignatureScheme::RSA_PKCS1_SHA512,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transport_config_creates() {
        let config = QuicTransport::transport_config();
        // Just verify it doesn't panic
        let _ = config;
    }

    #[tokio::test]
    async fn server_endpoint_binds() {
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let endpoint = QuicTransport::server_endpoint(addr).unwrap();
        let local_addr = endpoint.local_addr().unwrap();
        assert_ne!(local_addr.port(), 0); // OS assigned a port
        endpoint.close(quinn::VarInt::from_u32(0), b"test");
    }

    /// QUIC client↔server integration test.
    /// Requires UDP loopback — run with `cargo test -- --ignored` on a real host.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires UDP loopback (may fail in sandboxed/CI environments)"]
    async fn client_server_connection() {
        use std::time::Duration;
        use tokio::time::timeout;

        // Start server
        let server_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let server_ep = QuicTransport::server_endpoint(server_addr).unwrap();
        let server_addr = server_ep.local_addr().unwrap();

        // Start client
        let client_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let client_ep = QuicTransport::client_endpoint(client_addr).unwrap();

        // Spawn server accept task
        let server_task = tokio::spawn(async move {
            let conn = server_ep.accept().await.unwrap().await.unwrap();
            MultiplexedConnection::new(conn)
        });

        // Client connects
        let client_conn = timeout(
            Duration::from_secs(5),
            client_ep.connect(server_addr, "wlrd-server").unwrap(),
        )
        .await
        .expect("client connect timed out")
        .unwrap();

        let mux_client = MultiplexedConnection::new(client_conn);
        let mux_server = server_task.await.unwrap();

        // Spawn server accept_control task
        let server_ctrl = tokio::spawn(async move { mux_server.accept_control().await.unwrap() });

        // Client opens control stream
        let (mut client_send, mut client_recv) =
            timeout(Duration::from_secs(5), mux_client.open_control())
                .await
                .expect("open_control timed out")
                .unwrap();

        let (mut server_send, mut server_recv) = server_ctrl.await.unwrap();

        // Client sends data
        client_send.write_all(b"hello").await.unwrap();
        client_send.finish().unwrap();

        let mut buf = vec![0u8; 5];
        server_recv.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello");

        // Server responds
        server_send.write_all(b"world").await.unwrap();
        server_send.finish().unwrap();

        let mut buf = vec![0u8; 5];
        client_recv.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"world");

        mux_client.close("test done");
    }
}
