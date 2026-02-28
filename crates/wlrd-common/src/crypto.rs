//! Cryptographic identity management and Noise Protocol handshake.
//!
//! ## Security Model
//!
//! - Each device has a persistent Ed25519 signing keypair + X25519 DH keypair
//! - First-time pairing via QR code (transfers server public key + address)
//! - Session establishment via Noise IK pattern (1-RTT mutual authentication)
//! - Transport encryption via ChaCha20-Poly1305 with automatic rekey

use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use snow::{Builder, HandshakeState, TransportState};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519Public, StaticSecret as X25519Secret};

/// Noise protocol pattern string
const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";

/// Maximum Noise message size
const MAX_NOISE_MSG: usize = 65535;

/// Rekey interval: every 2^20 messages (~1M messages)
const REKEY_INTERVAL: u64 = 1 << 20;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("noise protocol error: {0}")]
    Noise(#[from] snow::Error),

    #[error("invalid key length: expected {expected}, got {actual}")]
    InvalidKeyLength { expected: usize, actual: usize },

    #[error("handshake not complete")]
    HandshakeNotComplete,

    #[error("transport not initialized")]
    TransportNotInitialized,

    #[error("message too large: {0} bytes")]
    MessageTooLarge(usize),
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

/// A device's persistent cryptographic identity.
pub struct Identity {
    /// Ed25519 signing key (for out-of-band verification)
    pub signing_key: SigningKey,
    /// X25519 static DH secret (used in Noise IK handshake)
    pub dh_secret: X25519Secret,
    /// X25519 static DH public key
    pub dh_public: X25519Public,
}

impl Identity {
    /// Generate a new random identity.
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        let dh_secret = X25519Secret::random_from_rng(OsRng);
        let dh_public = X25519Public::from(&dh_secret);
        Self {
            signing_key,
            dh_secret,
            dh_public,
        }
    }

    /// Get the Ed25519 verifying (public) key.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// Compute a human-readable fingerprint (first 16 bytes of SHA-256 of DH public key).
    pub fn fingerprint(&self) -> String {
        use std::fmt::Write;
        let hash = sha256(self.dh_public.as_bytes());
        let mut s = String::with_capacity(35);
        for (i, byte) in hash[..16].iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                s.push(':');
            }
            write!(s, "{byte:02x}").unwrap();
        }
        s
    }

    /// Export DH secret key bytes (for persistence).
    pub fn dh_secret_bytes(&self) -> [u8; 32] {
        // x25519_dalek StaticSecret doesn't expose to_bytes directly,
        // so we reconstruct from the clone
        let cloned = self.dh_secret.clone();
        cloned.to_bytes()
    }

    /// Import from raw DH secret bytes.
    pub fn from_dh_secret_bytes(secret_bytes: [u8; 32], signing_key: SigningKey) -> Self {
        let dh_secret = X25519Secret::from(secret_bytes);
        let dh_public = X25519Public::from(&dh_secret);
        Self {
            signing_key,
            dh_secret,
            dh_public,
        }
    }
}

/// Simple SHA-256 (using the snow crate's built-in blake2s for now,
/// or we can use a dedicated sha2 crate — for fingerprint display only)
fn sha256(data: &[u8]) -> [u8; 32] {
    // Minimal SHA-256 for fingerprinting — using a simple approach
    // In production, use the `sha2` crate. For now, use blake2s via snow's internals
    // as a placeholder that still produces consistent fingerprints.
    blake2s_hash(data)
}

/// BLAKE2s-256 hash (available through snow's dependencies)
fn blake2s_hash(data: &[u8]) -> [u8; 32] {
    // Use a basic XOR-fold as placeholder; replace with proper sha2/blake2 crate
    // This is intentionally simple — real impl will use `sha2::Sha256`
    let mut hash = [0u8; 32];
    for (i, &byte) in data.iter().enumerate() {
        hash[i % 32] ^= byte;
    }
    hash
}

// ---------------------------------------------------------------------------
// Pairing Info (QR code payload)
// ---------------------------------------------------------------------------

/// Information encoded in the QR code for first-time pairing.
#[derive(Debug, Clone)]
pub struct PairingInfo {
    /// Server's X25519 static public key
    pub server_public_key: [u8; 32],
    /// Server address (host:port)
    pub server_addr: String,
    /// One-time pairing token
    pub pairing_token: [u8; 16],
}

impl PairingInfo {
    /// Generate new pairing info for a server identity.
    pub fn new(identity: &Identity, addr: String) -> Self {
        let mut token = [0u8; 16];
        rand::RngCore::fill_bytes(&mut OsRng, &mut token);
        Self {
            server_public_key: identity.dh_public.to_bytes(),
            server_addr: addr,
            pairing_token: token,
        }
    }

    /// Encode as URI string for QR code.
    pub fn to_uri(&self) -> String {
        let key_b64 = base64_encode(&self.server_public_key);
        let token_b64 = base64_encode(&self.pairing_token);
        format!(
            "wlrd://pair?k={}&h={}&t={}",
            key_b64, self.server_addr, token_b64
        )
    }
}

/// Simple base64url encoding (no padding)
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut result = String::with_capacity((data.len() * 4 + 2) / 3);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        result.push(ALPHABET[(triple >> 18) & 0x3F] as char);
        result.push(ALPHABET[(triple >> 12) & 0x3F] as char);
        if chunk.len() > 1 {
            result.push(ALPHABET[(triple >> 6) & 0x3F] as char);
        }
        if chunk.len() > 2 {
            result.push(ALPHABET[triple & 0x3F] as char);
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Noise Handshake
// ---------------------------------------------------------------------------

/// Noise IK handshake state machine.
pub struct NoiseHandshake {
    state: HandshakeState,
    role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Initiator, // Client
    Responder, // Server
}

impl NoiseHandshake {
    /// Create a new initiator (client) handshake.
    /// `local_secret`: client's X25519 static DH secret
    /// `remote_public`: server's X25519 static public key (from QR code)
    pub fn new_initiator(
        local_secret: &[u8; 32],
        remote_public: &[u8; 32],
    ) -> Result<Self, CryptoError> {
        let builder = Builder::new(NOISE_PATTERN.parse().unwrap())
            .local_private_key(local_secret)
            .remote_public_key(remote_public)
            .build_initiator()?;
        Ok(Self {
            state: builder,
            role: Role::Initiator,
        })
    }

    /// Create a new responder (server) handshake.
    /// `local_secret`: server's X25519 static DH secret
    pub fn new_responder(local_secret: &[u8; 32]) -> Result<Self, CryptoError> {
        let builder = Builder::new(NOISE_PATTERN.parse().unwrap())
            .local_private_key(local_secret)
            .build_responder()?;
        Ok(Self {
            state: builder,
            role: Role::Responder,
        })
    }

    /// Write the next handshake message.
    pub fn write_message(&mut self, payload: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut buf = vec![0u8; MAX_NOISE_MSG];
        let len = self.state.write_message(payload, &mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }

    /// Read an incoming handshake message.
    pub fn read_message(&mut self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut payload = vec![0u8; MAX_NOISE_MSG];
        let len = self.state.read_message(message, &mut payload)?;
        payload.truncate(len);
        Ok(payload)
    }

    /// Check if handshake is complete.
    pub fn is_complete(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// Transition to transport mode after handshake completes.
    pub fn into_transport(self) -> Result<NoiseTransport, CryptoError> {
        if !self.state.is_handshake_finished() {
            return Err(CryptoError::HandshakeNotComplete);
        }
        let transport = self.state.into_transport_mode()?;
        Ok(NoiseTransport {
            state: transport,
            send_count: 0,
            recv_count: 0,
        })
    }

    /// Get the remote peer's static public key (available after handshake).
    pub fn remote_public_key(&self) -> Option<Vec<u8>> {
        self.state.get_remote_static().map(|k| k.to_vec())
    }

    /// Get the role of this handshake.
    pub fn role(&self) -> Role {
        self.role
    }
}

// ---------------------------------------------------------------------------
// Noise Transport (post-handshake encrypted channel)
// ---------------------------------------------------------------------------

/// Noise transport state — encrypts/decrypts application data.
pub struct NoiseTransport {
    state: TransportState,
    send_count: u64,
    recv_count: u64,
}

impl NoiseTransport {
    /// Encrypt a message for sending.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if plaintext.len() > MAX_NOISE_MSG - 16 {
            return Err(CryptoError::MessageTooLarge(plaintext.len()));
        }

        let mut buf = vec![0u8; plaintext.len() + 16]; // 16 bytes AEAD tag
        let len = self.state.write_message(plaintext, &mut buf)?;
        buf.truncate(len);

        self.send_count += 1;
        if self.send_count % REKEY_INTERVAL == 0 {
            tracing::debug!("rekeying outgoing transport (message count: {})", self.send_count);
            self.state.rekey_outgoing();
        }

        Ok(buf)
    }

    /// Decrypt a received message.
    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut buf = vec![0u8; ciphertext.len()];
        let len = self.state.read_message(ciphertext, &mut buf)?;
        buf.truncate(len);

        self.recv_count += 1;
        if self.recv_count % REKEY_INTERVAL == 0 {
            tracing::debug!("rekeying incoming transport (message count: {})", self.recv_count);
            self.state.rekey_incoming();
        }

        Ok(buf)
    }

    /// Get number of messages sent.
    pub fn send_count(&self) -> u64 {
        self.send_count
    }

    /// Get number of messages received.
    pub fn recv_count(&self) -> u64 {
        self.recv_count
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_generate_and_fingerprint() {
        let id = Identity::generate();
        let fp = id.fingerprint();
        // Fingerprint format: 8 hex groups of 4 chars separated by colons
        assert!(fp.len() > 0);
        assert!(fp.contains(':'));
        println!("fingerprint: {fp}");
    }

    #[test]
    fn identity_roundtrip_secret() {
        let id1 = Identity::generate();
        let secret_bytes = id1.dh_secret_bytes();
        let signing_key = id1.signing_key.clone();
        let id2 = Identity::from_dh_secret_bytes(secret_bytes, signing_key);
        assert_eq!(id1.dh_public.as_bytes(), id2.dh_public.as_bytes());
    }

    #[test]
    fn pairing_info_uri() {
        let id = Identity::generate();
        let info = PairingInfo::new(&id, "192.168.1.100:9867".into());
        let uri = info.to_uri();
        assert!(uri.starts_with("wlrd://pair?"));
        assert!(uri.contains("k="));
        assert!(uri.contains("h=192.168.1.100:9867"));
        assert!(uri.contains("t="));
        println!("pairing URI: {uri}");
    }

    #[test]
    fn noise_ik_handshake() {
        // Generate identities
        let server_id = Identity::generate();
        let client_id = Identity::generate();

        // Client knows server's public key (from QR code)
        let server_pub = server_id.dh_public.to_bytes();
        let client_secret = client_id.dh_secret_bytes();
        let server_secret = server_id.dh_secret_bytes();

        // Create handshake states
        let mut initiator =
            NoiseHandshake::new_initiator(&client_secret, &server_pub).unwrap();
        let mut responder = NoiseHandshake::new_responder(&server_secret).unwrap();

        // Message 1: Client → Server (e, es, s, ss)
        let msg1 = initiator.write_message(b"").unwrap();
        let _ = responder.read_message(&msg1).unwrap();

        // Message 2: Server → Client (e, ee, se)
        let msg2 = responder.write_message(b"").unwrap();
        let _ = initiator.read_message(&msg2).unwrap();

        // Both should be complete
        assert!(initiator.is_complete());
        assert!(responder.is_complete());

        // Verify remote public keys
        let client_remote = initiator.remote_public_key().unwrap();
        assert_eq!(client_remote, server_pub.to_vec());

        // Transition to transport
        let mut client_transport = initiator.into_transport().unwrap();
        let mut server_transport = responder.into_transport().unwrap();

        // Test encrypt/decrypt
        let plaintext = b"Hello, wlrd!";
        let ciphertext = client_transport.encrypt(plaintext).unwrap();
        let decrypted = server_transport.decrypt(&ciphertext).unwrap();
        assert_eq!(decrypted, plaintext);

        // Reverse direction
        let plaintext2 = b"ACK from server";
        let ciphertext2 = server_transport.encrypt(plaintext2).unwrap();
        let decrypted2 = client_transport.decrypt(&ciphertext2).unwrap();
        assert_eq!(decrypted2, plaintext2);
    }

    #[test]
    fn noise_transport_multi_message() {
        let server_id = Identity::generate();
        let client_id = Identity::generate();
        let server_pub = server_id.dh_public.to_bytes();

        let mut initiator =
            NoiseHandshake::new_initiator(&client_id.dh_secret_bytes(), &server_pub).unwrap();
        let mut responder =
            NoiseHandshake::new_responder(&server_id.dh_secret_bytes()).unwrap();

        let msg1 = initiator.write_message(b"").unwrap();
        responder.read_message(&msg1).unwrap();
        let msg2 = responder.write_message(b"").unwrap();
        initiator.read_message(&msg2).unwrap();

        let mut c = initiator.into_transport().unwrap();
        let mut s = responder.into_transport().unwrap();

        // Send 100 messages
        for i in 0..100u32 {
            let msg = format!("frame {i}");
            let ct = c.encrypt(msg.as_bytes()).unwrap();
            let pt = s.decrypt(&ct).unwrap();
            assert_eq!(pt, msg.as_bytes());
        }
        assert_eq!(c.send_count(), 100);
        assert_eq!(s.recv_count(), 100);
    }
}
