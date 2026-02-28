//! Video decoding abstraction.
//!
//! Defines the `Decoder` trait and frame types used by all decoder implementations.
//! The default implementation is `SoftDecoder` (openh264, pure Rust).

use thiserror::Error;

/// A decoded video frame ready for rendering.
pub struct DecodedFrame {
    /// Frame sequence number (matches encoded packet)
    pub frame_seq: u32,

    /// Original capture timestamp (μs, CLOCK_MONOTONIC from server)
    pub capture_timestamp: u64,

    /// Frame width in pixels
    pub width: u32,

    /// Frame height in pixels
    pub height: u32,

    /// Decoded pixel data
    pub data: DecodedFrameData,
}

/// Decoded frame data — either CPU-side pixels or a GPU texture handle.
pub enum DecodedFrameData {
    /// RGBA8 pixel data (from software decoder)
    Rgba(Vec<u8>),

    /// GPU texture handle (from hardware decoder, zero-copy path)
    GpuTexture {
        /// Platform-specific texture handle
        handle: u64,
    },

    /// Stub/test data
    Stub,
}

/// Trait for video decoders.
pub trait Decoder: Send {
    /// Decode one packet of encoded video data.
    ///
    /// Returns `None` if the decoder needs more data (fragmented NAL).
    fn decode_packet(
        &mut self,
        data: &[u8],
        frame_seq: u32,
        capture_timestamp: u64,
        is_keyframe: bool,
    ) -> Result<Option<DecodedFrame>, DecodeError>;

    /// Flush the decoder pipeline (drain remaining frames).
    fn flush(&mut self) -> Result<Vec<DecodedFrame>, DecodeError>;

    /// Reset the decoder (e.g., after seeking or stream discontinuity).
    fn reset(&mut self) -> Result<(), DecodeError>;
}

/// Decoding errors.
#[derive(Debug, Error)]
pub enum DecodeError {
    #[error("decoder initialization failed: {0}")]
    Init(String),

    #[error("decoding failed: {0}")]
    Decode(String),

    #[error("unsupported codec: {0}")]
    UnsupportedCodec(String),
}

/// Create the best available decoder for the given codec.
pub fn create_decoder(codec: &str) -> Result<Box<dyn Decoder>, DecodeError> {
    match codec {
        "h264" => {
            let decoder = crate::soft_decode::SoftDecoder::new()?;
            Ok(Box::new(decoder))
        }
        other => Err(DecodeError::UnsupportedCodec(other.into())),
    }
}

/// Stub decoder for pipeline testing — detects raw RGBA passthrough from stub encoder.
///
/// The stub encoder sends frames with an 8-byte "WLRDRGBA" magic header
/// followed by raw RGBA pixel data. This decoder strips the header and
/// wraps the pixels as a DecodedFrame.
pub struct StubDecoder;

impl StubDecoder {
    pub fn new() -> Self {
        Self
    }
}

/// Magic marker for raw RGBA passthrough from stub encoder.
const RGBA_MAGIC: &[u8; 8] = b"WLRDRGBA";

impl Decoder for StubDecoder {
    fn decode_packet(
        &mut self,
        data: &[u8],
        frame_seq: u32,
        capture_timestamp: u64,
        _is_keyframe: bool,
    ) -> Result<Option<DecodedFrame>, DecodeError> {
        // Detect raw RGBA passthrough
        if data.len() > 8 && &data[..8] == RGBA_MAGIC {
            let rgba = data[8..].to_vec();
            // Width/height will be set from the frame header by the caller
            Ok(Some(DecodedFrame {
                frame_seq,
                capture_timestamp,
                width: 0,  // Set by caller from VideoFrameHeader
                height: 0, // Set by caller from VideoFrameHeader
                data: DecodedFrameData::Rgba(rgba),
            }))
        } else {
            // Unknown data, return stub
            Ok(Some(DecodedFrame {
                frame_seq,
                capture_timestamp,
                width: 1920,
                height: 1080,
                data: DecodedFrameData::Stub,
            }))
        }
    }

    fn flush(&mut self) -> Result<Vec<DecodedFrame>, DecodeError> {
        Ok(vec![])
    }

    fn reset(&mut self) -> Result<(), DecodeError> {
        Ok(())
    }
}
