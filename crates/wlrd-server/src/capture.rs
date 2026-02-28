//! Screen capture via PipeWire + xdg-desktop-portal.
//!
//! This module defines the capture interface and provides a stub implementation.
//! The real PipeWire integration requires `pipewire-rs` with DMA-BUF support.

use crossbeam_channel::Sender;
use tracing::{debug, info};

use wlrd_common::config::CaptureConfig;

/// A captured frame from the compositor.
#[derive(Debug)]
pub struct CapturedFrame {
    /// Frame sequence number (monotonically increasing)
    pub seq: u32,

    /// Capture timestamp (microseconds, CLOCK_MONOTONIC)
    pub timestamp: u64,

    /// Frame width in pixels
    pub width: u32,

    /// Frame height in pixels
    pub height: u32,

    /// Pixel format (DRM fourcc)
    pub format: u32,

    /// DMA-BUF modifier (DRM_FORMAT_MOD_*)
    pub modifier: u64,

    /// Frame data. In production, this would be a DMA-BUF file descriptor.
    /// For now, we use a Vec<u8> placeholder.
    pub data: FrameData,
}

/// Frame data backing — either DMA-BUF fd or shared memory.
#[derive(Debug)]
pub enum FrameData {
    /// DMA-BUF file descriptor (zero-copy GPU path)
    #[cfg(unix)]
    DmaBuf {
        fd: std::os::unix::io::OwnedFd,
        stride: u32,
        offset: u32,
    },

    /// Shared memory fallback (requires GPU upload, slower)
    SharedMemory(Vec<u8>),

    /// Stub/test data
    Stub,
}

/// Trait for screen capture implementations.
pub trait CaptureSource: Send {
    /// Start capturing. Frames are sent through the channel.
    fn start(&mut self, tx: Sender<CapturedFrame>) -> Result<(), CaptureError>;

    /// Stop capturing and release resources.
    fn stop(&mut self) -> Result<(), CaptureError>;

    /// Request a format renegotiation (e.g., after resolution change).
    fn renegotiate_format(&mut self) -> Result<(), CaptureError>;
}

/// Capture errors.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("PipeWire error: {0}")]
    PipeWire(String),

    #[error("portal session error: {0}")]
    Portal(String),

    #[error("no suitable format negotiated")]
    NoFormat,

    #[error("capture source not started")]
    NotStarted,

    #[error("channel disconnected")]
    ChannelClosed,
}

/// Run the capture loop.
///
/// When the `pipewire` feature is enabled, this negotiates a real ScreenCast
/// session via xdg-desktop-portal and captures actual screen frames.
/// Otherwise, it generates an animated test pattern.
pub fn run_capture_loop(config: &CaptureConfig, tx: Sender<CapturedFrame>) {
    info!(
        format = %config.preferred_format,
        cursor = config.embed_cursor,
        "Capture loop starting"
    );

    // Windows: use DXGI Desktop Duplication
    #[cfg(target_os = "windows")]
    {
        info!("Windows: using DXGI Desktop Duplication");
        crate::dxgi_capture::run_dxgi_capture(tx.clone());
        return;
    }

    // Linux: if PipeWire feature is enabled, try real capture first
    #[cfg(all(target_os = "linux", feature = "pipewire"))]
    {
        info!("PipeWire feature enabled — attempting real screen capture");
        match try_pipewire_capture(config, tx.clone()) {
            Ok(()) => {
                info!("PipeWire capture ended normally");
                return;
            }
            Err(e) => {
                warn!("PipeWire capture failed: {e}, falling back to test pattern");
            }
        }
    }

    // Test pattern dimensions (small for bandwidth, client will upscale)
    let width: u32 = 320;
    let height: u32 = 180;

    let mut seq = 0u32;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(16)); // ~60fps

        // Generate animated RGBA gradient test pattern
        let rgba = generate_test_pattern(width, height, seq);

        let frame = CapturedFrame {
            seq,
            timestamp: current_timestamp_us(),
            width,
            height,
            format: 0x34325241, // DRM_FORMAT_ARGB8888
            modifier: 0,
            data: FrameData::SharedMemory(rgba),
        };

        match tx.try_send(frame) {
            Ok(()) => {
                if seq % 300 == 0 {
                    debug!(seq, "Frame captured (test pattern)");
                }
            }
            Err(crossbeam_channel::TrySendError::Full(_)) => {
                debug!(seq, "Frame dropped (encoder backpressure)");
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                info!("Capture channel closed, stopping");
                return;
            }
        }

        seq = seq.wrapping_add(1);
    }
}

/// Generate an animated RGBA test pattern.
///
/// Creates a colorful gradient that shifts over time, making it visually
/// obvious that frames are updating. Pattern includes:
/// - Horizontal: hue gradient (rainbow)
/// - Vertical: brightness gradient
/// - Temporal: hue offset shifts with frame number
fn generate_test_pattern(width: u32, height: u32, frame_seq: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    let hue_offset = (frame_seq as f32) * 2.0; // Shift 2° per frame

    for y in 0..height {
        for x in 0..width {
            let hue = ((x as f32 / width as f32) * 360.0 + hue_offset) % 360.0;
            let brightness = 0.3 + 0.7 * (y as f32 / height as f32);
            let (r, g, b) = hsv_to_rgb(hue, 0.9, brightness);

            data.push(r);
            data.push(g);
            data.push(b);
            data.push(255); // Alpha
        }
    }
    data
}

/// Simple HSV → RGB conversion.
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r1 + m) * 255.0) as u8,
        ((g1 + m) * 255.0) as u8,
        ((b1 + m) * 255.0) as u8,
    )
}

/// Get current timestamp in microseconds (CLOCK_MONOTONIC).
fn current_timestamp_us() -> u64 {
    use std::time::Instant;
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_micros() as u64
}

// ---------------------------------------------------------------------------
// PipeWire capture via xdg-desktop-portal
// ---------------------------------------------------------------------------

/// Attempt real screen capture via xdg-desktop-portal + PipeWire.
///
/// 1. Negotiates a ScreenCast session via D-Bus (portal.rs)
/// 2. Gets the PipeWire node_id for the selected monitor
/// 3. Connects a PipeWire stream and runs the main loop
#[cfg(all(target_os = "linux", feature = "pipewire"))]
fn try_pipewire_capture(
    config: &CaptureConfig,
    tx: Sender<CapturedFrame>,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::portal::ScreenCastPortal;

    info!("Negotiating ScreenCast session via xdg-desktop-portal...");

    // Run the async portal negotiation on a temporary tokio runtime
    // (the capture thread doesn't have a tokio runtime)
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let node_id = rt.block_on(async {
        let mut portal = ScreenCastPortal::new().await?;
        portal.create_session().await?;
        portal.select_sources(config.embed_cursor).await?;
        let node_id = portal.start().await?;
        info!(node_id, "Portal negotiation complete");
        Ok::<u32, Box<dyn std::error::Error>>(node_id)
    })?;

    // Drop the temporary runtime before starting PipeWire
    drop(rt);

    // Now run PipeWire capture (blocks until stream ends or channel closes)
    crate::pipewire_capture::run_pipewire_capture(node_id, tx)
}
