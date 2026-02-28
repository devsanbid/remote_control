//! Rendering abstraction.
//!
//! Defines the `Renderer` trait for presenting decoded video frames.
//! The default implementation is `WgpuRenderer` (GPU-accelerated).

use thiserror::Error;

use crate::decode::DecodedFrame;

/// Trait for frame renderers.
pub trait Renderer: Send {
    /// Present a decoded frame to the display.
    fn present_frame(&mut self, frame: &DecodedFrame) -> Result<(), RenderError>;

    /// Handle window resize.
    fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError>;

    /// Get presentation statistics.
    fn stats(&self) -> PresentStats;
}

/// Presentation statistics for latency monitoring.
#[derive(Debug, Clone, Default)]
pub struct PresentStats {
    /// Total frames presented
    pub frames_presented: u64,

    /// Frames dropped (decode too slow)
    pub frames_dropped: u64,

    /// Last present latency (μs)
    pub last_present_us: u64,

    /// Running average present latency (μs)
    pub avg_present_us: u64,
}

/// Rendering errors.
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("renderer initialization failed: {0}")]
    Init(String),

    #[error("presentation failed: {0}")]
    Present(String),

    #[error("swapchain lost, reconfigure needed")]
    SwapchainLost,

    #[error("GPU device lost")]
    DeviceLost,
}
