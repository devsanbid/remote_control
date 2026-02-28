//! # wlrd-server
//!
//! Wayland-native remote display server.
//!
//! ## Thread Architecture
//!
//! ```text
//! Thread 1: PipeWire capture (real-time, SCHED_FIFO)
//! Thread 2: GPU encoder (real-time, SCHED_FIFO)
//! Thread 3: Tokio async runtime (network I/O, D-Bus)
//! Thread 4: Wayland input injection (wl_display event loop)
//! ```

mod capture;
mod encode;
mod enigo_input;
mod input;

#[cfg(target_os = "linux")]
mod session;

#[cfg(all(target_os = "linux", feature = "pipewire"))]
mod portal;

#[cfg(all(target_os = "linux", feature = "pipewire"))]
mod pipewire_capture;

#[cfg(target_os = "windows")]
mod dxgi_capture;

#[cfg(feature = "ffmpeg")]
mod ffmpeg_enc;

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use crossbeam_channel as channel;
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use wlrd_common::config::ServerConfig;
use wlrd_common::crypto::Identity;
use wlrd_common::transport::{MultiplexedConnection, QuicTransport};
use wlrd_protocol::messages::frame_flags;
use wlrd_protocol::{ControlMessage, InputEvent, VideoFrameHeader};

use capture::CapturedFrame;
use encode::EncodedPacket;

/// wlrd remote display server
#[derive(Parser, Debug)]
#[command(name = "wlrd-server", version, about)]
struct Cli {
    /// Config file path
    #[arg(short, long, default_value = "~/.config/wlrd/server.toml")]
    config: PathBuf,

    /// Bind port (overrides config)
    #[arg(short, long)]
    port: Option<u16>,

    /// Log level
    #[arg(long, default_value = "info")]
    log_level: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| cli.log_level.parse().unwrap_or_default()),
        )
        .init();

    info!("wlrd-server starting");

    // Detect Wayland session
    let wayland_session = session::detect_wayland_session()?;
    info!(
        compositor = ?wayland_session.compositor,
        display = %wayland_session.display,
        "Wayland session detected"
    );

    // Load config
    let config_path = expand_tilde(&cli.config);
    let mut config = ServerConfig::load(&config_path).unwrap_or_else(|e| {
        warn!(
            "Failed to load config from {}: {e}, using defaults",
            config_path.display()
        );
        ServerConfig::default()
    });

    // Override port if specified on CLI
    if let Some(port) = cli.port {
        config.bind_addr.set_port(port);
    }

    info!(bind_addr = %config.bind_addr, "Configuration loaded");

    // Load or generate identity
    let identity = load_or_generate_identity(&config.identity_path)?;
    info!(fingerprint = %identity.fingerprint(), "Server identity loaded");

    // Create channels for pipeline
    // Capture → Encoder: bounded(2) for backpressure, drop oldest on overflow
    let (frame_tx, frame_rx) = channel::bounded::<CapturedFrame>(2);
    // Encoder → Network: unbounded (NALUs are small, don't drop encoded frames)
    let (packet_tx, packet_rx) = mpsc::unbounded_channel::<EncodedPacket>();
    // Network → Input: bounded (prevent OOM from input flood)
    let (input_tx, mut input_rx) = mpsc::channel::<InputEvent>(64);

    // Start QUIC server
    let endpoint = QuicTransport::server_endpoint(config.bind_addr)?;
    info!("Waiting for client connection...");

    // Accept first connection
    let incoming = endpoint
        .accept()
        .await
        .ok_or_else(|| anyhow::anyhow!("endpoint closed before connection"))?;
    let connection: quinn::Connection = incoming.await?;

    let remote = connection.remote_address();
    info!(%remote, "Client connected");

    let mux = MultiplexedConnection::new(connection);

    // TODO: Noise IK handshake over control stream before accepting video/input

    // Spawn pipeline threads/tasks
    let config = Arc::new(config);

    // Thread 1: Capture (stub — would be PipeWire in real impl)
    let capture_config = config.clone();
    let capture_handle = std::thread::Builder::new()
        .name("wlrd-capture".into())
        .spawn(move || {
            info!("Capture thread started (stub)");
            // In real impl: PipeWire main loop with DMA-BUF dequeue
            // For now, just log that we'd be capturing
            capture::run_capture_loop(&capture_config.capture, frame_tx);
        })?;

    // Thread 2: Encoder (stub — would be VAAPI/NVENC in real impl)
    let encode_config = config.clone();
    let encode_handle = std::thread::Builder::new()
        .name("wlrd-encode".into())
        .spawn(move || {
            info!("Encoder thread started (stub)");
            encode::run_encode_loop(&encode_config.encoder, frame_rx, packet_tx);
        })?;

    // Task: Network send loop (tokio)
    let mux_arc = Arc::new(mux);
    let mux_send = mux_arc.clone();
    let network_handle = tokio::spawn(async move {
        if let Err(e) = run_network_send(mux_send, packet_rx).await {
            error!("Network send loop error: {e}");
        }
    });

    // Task: Control channel handler
    let mux_ctrl = mux_arc.clone();
    let control_handle = tokio::spawn(async move {
        if let Err(e) = run_control_channel(mux_ctrl).await {
            error!("Control channel error: {e}");
        }
    });

    // Task: Input receiver (QUIC → channel)
    let mux_input = mux_arc.clone();
    let input_recv_handle = tokio::spawn(async move {
        if let Err(e) = run_input_receiver(mux_input, input_tx).await {
            error!("Input receiver error: {e}");
        }
    });

    // Thread: Input injection (channel → OS)
    let input_handle_thread = std::thread::Builder::new()
        .name("wlrd-input".into())
        .spawn(move || {
            info!("Input injection thread started");

            // Create input injector
            let mut injector: Box<dyn input::InputInjector> =
                match enigo_input::EnigoInputInjector::new() {
                    Ok(inj) => {
                        info!("Enigo input injector active");
                        Box::new(inj)
                    }
                    Err(e) => {
                        warn!("Enigo init failed: {e}, using stub");
                        Box::new(input::StubInputInjector)
                    }
                };

            // Default monitor info (single 1920x1080)
            let monitors = vec![input::MonitorInfo {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale: 1.0,
                name: "default".into(),
            }];

            // Block on receiving input events
            while let Some(event) = input_rx.blocking_recv() {
                if let Err(e) = input::handle_input_event(&event, injector.as_mut(), &monitors) {
                    warn!("Input injection error: {e}");
                }
            }

            info!("Input injection thread ending");
        })?;

    // Wait for shutdown signal
    tokio::signal::ctrl_c().await?;
    info!("Shutdown signal received, cleaning up...");

    // Cleanup
    mux_arc.close("server shutdown");
    endpoint.close(quinn::VarInt::from_u32(0), b"shutdown");

    // Wait for threads (with timeout)
    let _ = capture_handle.join();
    let _ = encode_handle.join();
    network_handle.abort();
    control_handle.abort();
    input_recv_handle.abort();
    let _ = input_handle_thread.join();

    info!("wlrd-server shut down cleanly");
    Ok(())
}

/// Network send loop: reads encoded packets and writes to QUIC video stream.
async fn run_network_send(
    mux: Arc<MultiplexedConnection>,
    mut packet_rx: mpsc::UnboundedReceiver<EncodedPacket>,
) -> anyhow::Result<()> {
    let mut video_stream = mux.open_video_send().await?;
    info!("Video send stream opened");

    while let Some(packet) = packet_rx.recv().await {
        let header = VideoFrameHeader {
            frame_seq: packet.frame_seq,
            capture_ts: packet.capture_timestamp,
            flags: if packet.is_keyframe {
                frame_flags::KEYFRAME
            } else {
                0
            },
            width: packet.width,
            height: packet.height,
            codec: wlrd_protocol::VideoCodec::H264,
            payload_len: packet.data.len() as u32,
        };

        let mut buf =
            bytes::BytesMut::with_capacity(VideoFrameHeader::WIRE_SIZE + packet.data.len());
        header.encode(&mut buf);
        buf.extend_from_slice(&packet.data);

        video_stream.write_all(&buf).await?;
    }

    Ok(())
}

/// Control channel handler: ping/pong, quality adjustments, etc.
async fn run_control_channel(mux: Arc<MultiplexedConnection>) -> anyhow::Result<()> {
    let (mut send, mut recv) = mux.accept_control().await?;
    info!("Control channel established");

    let mut buf = vec![0u8; 1024];
    loop {
        match recv.read(&mut buf).await? {
            Some(n) => {
                let mut data = bytes::Bytes::copy_from_slice(&buf[..n]);
                match ControlMessage::decode(&mut data) {
                    Ok(msg) => {
                        info!(?msg.ctrl_type, "Control message received");
                        // Handle control messages
                        match msg.ctrl_type {
                            wlrd_protocol::ControlType::Ping => {
                                let pong = ControlMessage::pong(u64::from_le_bytes(
                                    msg.payload[..8].try_into().unwrap_or_default(),
                                ));
                                let mut resp = bytes::BytesMut::new();
                                pong.encode(&mut resp);
                                send.write_all(&resp).await?;
                            }
                            wlrd_protocol::ControlType::RequestKeyframe => {
                                info!("Keyframe requested by client");
                                // TODO: signal encoder to emit IDR
                            }
                            wlrd_protocol::ControlType::LatencyReport => {
                                if msg.payload.len() >= 12 {
                                    let latency =
                                        u64::from_le_bytes(msg.payload[..8].try_into().unwrap());
                                    let jitter =
                                        u32::from_le_bytes(msg.payload[8..12].try_into().unwrap());
                                    info!(
                                        latency_us = latency,
                                        jitter_us = jitter,
                                        "Latency report"
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                    Err(e) => {
                        warn!("Failed to decode control message: {e}");
                    }
                }
            }
            None => {
                info!("Control channel closed");
                break;
            }
        }
    }

    Ok(())
}

/// Input event receiver: reads input events from client and forwards to injector.
async fn run_input_receiver(
    mux: Arc<MultiplexedConnection>,
    input_tx: mpsc::Sender<InputEvent>,
) -> anyhow::Result<()> {
    let mut recv = mux.accept_input_recv().await?;
    info!("Input stream accepted");

    let mut buf = vec![0u8; InputEvent::WIRE_SIZE];
    loop {
        match recv.read_exact(&mut buf).await {
            Ok(()) => {
                let mut data = bytes::Bytes::copy_from_slice(&buf);
                match InputEvent::decode(&mut data) {
                    Ok(event) => {
                        if input_tx.send(event).await.is_err() {
                            warn!("Input injector channel closed");
                            break;
                        }
                    }
                    Err(e) => {
                        warn!("Failed to decode input event: {e}");
                    }
                }
            }
            Err(_) => {
                info!("Input stream closed");
                break;
            }
        }
    }

    Ok(())
}

/// Load or generate a persistent identity.
fn load_or_generate_identity(path: &std::path::Path) -> anyhow::Result<Identity> {
    // TODO: persist to disk with proper key serialization
    // For now, generate a new identity each time
    let identity = Identity::generate();
    info!("Generated new server identity (persistence not yet implemented)");
    let _ = path; // Will be used for key file storage
    Ok(identity)
}

/// Expand ~ to home directory.
fn expand_tilde(path: &std::path::Path) -> PathBuf {
    if let Ok(stripped) = path.strip_prefix("~") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(stripped);
        }
    }
    path.to_path_buf()
}
