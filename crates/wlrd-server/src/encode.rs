//! Video encoding abstraction and stub encoder.
//!
//! In production, this module wraps FFmpeg's `libavcodec` via `ffmpeg-sys-next`
//! to provide hardware-accelerated encoding (VAAPI, NVENC, AMF).

use crossbeam_channel::Receiver;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use wlrd_common::config::EncoderConfig;

use crate::capture::CapturedFrame;

/// An encoded video packet (NAL units).
#[derive(Debug)]
pub struct EncodedPacket {
    /// Raw encoded data (H.264/H.265 NAL units)
    pub data: Vec<u8>,

    /// Frame sequence number (matches CapturedFrame.seq)
    pub frame_seq: u32,

    /// Original capture timestamp (μs)
    pub capture_timestamp: u64,

    /// True if this is a keyframe (IDR)
    pub is_keyframe: bool,

    /// Frame width
    pub width: u16,

    /// Frame height
    pub height: u16,
}

/// Trait for video encoders.
pub trait Encoder: Send {
    /// Encode a captured frame. Returns encoded packet or None if encoder is buffering.
    fn encode_frame(&mut self, frame: &CapturedFrame)
    -> Result<Option<EncodedPacket>, EncodeError>;

    /// Flush the encoder pipeline (drain remaining frames).
    fn flush(&mut self) -> Result<Vec<EncodedPacket>, EncodeError>;

    /// Force the next frame to be a keyframe (IDR).
    fn force_keyframe(&mut self);

    /// Reconfigure encoder (e.g., after resolution change).
    fn reconfigure(&mut self, width: u32, height: u32) -> Result<(), EncodeError>;
}

/// Encoding errors.
#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    #[error("encoder initialization failed: {0}")]
    Init(String),

    #[error("encoding failed: {0}")]
    Encode(String),

    #[error("DMA-BUF import failed: {0}")]
    DmaBufImport(String),

    #[error("hardware encoder not available: {0}")]
    NoHardwareEncoder(String),

    #[error("unsupported pixel format: {0}")]
    UnsupportedFormat(String),
}

/// Run the encoder loop.
///
/// Receives CapturedFrames from the capture thread, encodes them,
/// and sends EncodedPackets to the network thread.
pub fn run_encode_loop(
    config: &EncoderConfig,
    frame_rx: Receiver<CapturedFrame>,
    packet_tx: mpsc::UnboundedSender<EncodedPacket>,
) {
    info!(
        codec = %config.codec,
        bitrate = config.bitrate_kbps,
        fps = config.fps,
        "Encoder loop starting"
    );

    // Try to create H.264 encoder, fall back to stub passthrough
    let mut encoder: Box<dyn Encoder> = match H264Encoder::new(config) {
        Ok(enc) => {
            info!("H.264 encoder initialized (OpenH264)");
            Box::new(enc)
        }
        Err(e) => {
            warn!("H.264 encoder failed: {e}, using stub passthrough");
            Box::new(StubEncoder::new(config))
        }
    };

    while let Ok(frame) = frame_rx.recv() {
        match encoder.encode_frame(&frame) {
            Ok(Some(packet)) => {
                debug!(
                    seq = packet.frame_seq,
                    size = packet.data.len(),
                    keyframe = packet.is_keyframe,
                    "Frame encoded"
                );
                if packet_tx.send(packet).is_err() {
                    info!("Network channel closed, stopping encoder");
                    return;
                }
            }
            Ok(None) => {
                debug!("Encoder returned no packet");
            }
            Err(e) => {
                warn!("Encode error: {e}");
            }
        }
    }

    info!("Capture channel closed, flushing encoder");
    if let Ok(packets) = encoder.flush() {
        for packet in packets {
            let _ = packet_tx.send(packet);
        }
    }
}

// ---------------------------------------------------------------------------
// H.264 encoder using OpenH264
// ---------------------------------------------------------------------------

use openh264::OpenH264API;
use openh264::encoder::{
    Encoder as OpenH264Encoder, EncoderConfig as OpenH264Config, FrameType as OpenH264FrameType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer};

/// Real H.264 encoder using OpenH264.
///
/// Converts RGBA frames → YUV I420 → H.264 NAL units.
struct H264Encoder {
    encoder: OpenH264Encoder,
    frame_count: u32,
    force_next_keyframe: bool,
    keyframe_interval: u32,
    /// Reusable YUV buffer to avoid per-frame allocation
    yuv_buf: Option<YUVBuffer>,
    last_width: u32,
    last_height: u32,
}

impl H264Encoder {
    fn new(config: &EncoderConfig) -> Result<Self, EncodeError> {
        let bitrate_bps = config.bitrate_kbps * 1000;

        let oh264_config = OpenH264Config::new()
            .set_bitrate_bps(bitrate_bps)
            .max_frame_rate(config.fps as f32)
            .enable_skip_frame(false);

        let api = OpenH264API::from_source();
        let encoder = OpenH264Encoder::with_api_config(api, oh264_config)
            .map_err(|e| EncodeError::Init(format!("OpenH264: {e}")))?;

        Ok(Self {
            encoder,
            frame_count: 0,
            force_next_keyframe: false,
            keyframe_interval: if config.gop_size > 0 {
                config.gop_size
            } else {
                300 // Every 5 seconds at 60fps
            },
            yuv_buf: None,
            last_width: 0,
            last_height: 0,
        })
    }
}

impl Encoder for H264Encoder {
    fn encode_frame(
        &mut self,
        frame: &CapturedFrame,
    ) -> Result<Option<EncodedPacket>, EncodeError> {
        let rgba = match &frame.data {
            crate::capture::FrameData::SharedMemory(data) => data,
            _ => return Ok(None),
        };

        let w = frame.width as usize;
        let h = frame.height as usize;

        if w == 0 || h == 0 || rgba.len() < w * h * 4 {
            return Ok(None);
        }

        // Force keyframe if requested or at interval
        if self.force_next_keyframe || self.frame_count % self.keyframe_interval == 0 {
            self.encoder.force_intra_frame();
            self.force_next_keyframe = false;
        }

        // Convert RGBA → YUV I420
        let rgb_source = RgbaSliceU8::new(rgba, (w, h));

        // Reuse YUV buffer if dimensions match
        if self.last_width != frame.width || self.last_height != frame.height {
            self.yuv_buf = Some(YUVBuffer::from_rgb_source(rgb_source));
            self.last_width = frame.width;
            self.last_height = frame.height;
        } else if let Some(ref mut yuv) = self.yuv_buf {
            yuv.read_rgb(rgb_source);
        } else {
            self.yuv_buf = Some(YUVBuffer::from_rgb_source(rgb_source));
        }

        let yuv = self.yuv_buf.as_ref().unwrap();

        // Encode YUV → H.264
        let bitstream = self
            .encoder
            .encode(yuv)
            .map_err(|e| EncodeError::Encode(format!("OpenH264: {e}")))?;

        let is_keyframe = bitstream.frame_type() == OpenH264FrameType::IDR
            || bitstream.frame_type() == OpenH264FrameType::I;

        let data = bitstream.to_vec();

        if data.is_empty() {
            self.frame_count += 1;
            return Ok(None);
        }

        let packet = EncodedPacket {
            data,
            frame_seq: frame.seq,
            capture_timestamp: frame.timestamp,
            is_keyframe,
            width: frame.width as u16,
            height: frame.height as u16,
        };

        self.frame_count += 1;
        Ok(Some(packet))
    }

    fn flush(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        Ok(vec![]) // OpenH264 doesn't buffer with 0 B-frames
    }

    fn force_keyframe(&mut self) {
        self.force_next_keyframe = true;
    }

    fn reconfigure(&mut self, width: u32, height: u32) -> Result<(), EncodeError> {
        info!(
            width,
            height, "Encoder reconfigure (will reinit on next frame)"
        );
        self.frame_count = 0;
        self.force_next_keyframe = true;
        self.yuv_buf = None;
        self.last_width = 0;
        self.last_height = 0;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Stub encoder (raw RGBA passthrough for testing)
// ---------------------------------------------------------------------------

struct StubEncoder {
    frame_count: u32,
    force_next_keyframe: bool,
    keyframe_interval: u32,
}

impl StubEncoder {
    fn new(config: &EncoderConfig) -> Self {
        Self {
            frame_count: 0,
            force_next_keyframe: false,
            keyframe_interval: if config.gop_size > 0 {
                config.gop_size
            } else {
                300
            },
        }
    }
}

impl Encoder for StubEncoder {
    fn encode_frame(
        &mut self,
        frame: &CapturedFrame,
    ) -> Result<Option<EncodedPacket>, EncodeError> {
        let is_keyframe =
            self.force_next_keyframe || self.frame_count % self.keyframe_interval == 0;
        self.force_next_keyframe = false;

        let data = match &frame.data {
            crate::capture::FrameData::SharedMemory(rgba) => {
                let mut buf = Vec::with_capacity(8 + rgba.len());
                buf.extend_from_slice(b"WLRDRGBA");
                buf.extend_from_slice(rgba);
                buf
            }
            _ => vec![0u8; 1000],
        };

        let packet = EncodedPacket {
            data,
            frame_seq: frame.seq,
            capture_timestamp: frame.timestamp,
            is_keyframe,
            width: frame.width as u16,
            height: frame.height as u16,
        };

        self.frame_count += 1;
        Ok(Some(packet))
    }

    fn flush(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        Ok(vec![])
    }

    fn force_keyframe(&mut self) {
        self.force_next_keyframe = true;
    }

    fn reconfigure(&mut self, width: u32, height: u32) -> Result<(), EncodeError> {
        info!(width, height, "Encoder reconfigured (stub)");
        self.frame_count = 0;
        self.force_next_keyframe = true;
        Ok(())
    }
}
