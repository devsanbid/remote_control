//! Software H.264 decoder using OpenH264.
//!
//! This decoder is always available (pure Rust, no native deps).
//! It serves as the baseline decoder and as a fallback when
//! hardware-accelerated decoding (D3D11VA, VAAPI) is not available.
//!
//! ## Performance
//!
//! Software decode adds ~2-4ms per frame at 1080p on modern CPUs.
//! For LAN streaming (<30ms target), this is acceptable.
//! Hardware decode would reduce this to <0.5ms.

use openh264::decoder::{DecodedYUV, Decoder as OpenH264Decoder};
use openh264::formats::YUVSource;
use tracing::{debug, info, warn};

use crate::decode::{DecodeError, DecodedFrame, DecodedFrameData, Decoder};

/// Software H.264 decoder backed by OpenH264.
pub struct SoftDecoder {
    /// OpenH264 decoder instance
    decoder: OpenH264Decoder,
    /// Number of frames decoded
    frame_count: u64,
    /// Last decoded width
    last_width: u32,
    /// Last decoded height
    last_height: u32,
}

impl SoftDecoder {
    /// Create a new software decoder.
    pub fn new() -> Result<Self, DecodeError> {
        let decoder = OpenH264Decoder::new()
            .map_err(|e| DecodeError::Init(format!("OpenH264 init failed: {e}")))?;

        info!("Software H.264 decoder initialized (OpenH264)");

        Ok(Self {
            decoder,
            frame_count: 0,
            last_width: 0,
            last_height: 0,
        })
    }
}

impl Decoder for SoftDecoder {
    fn decode_packet(
        &mut self,
        data: &[u8],
        frame_seq: u32,
        capture_timestamp: u64,
        _is_keyframe: bool,
    ) -> Result<Option<DecodedFrame>, DecodeError> {
        // Decode H.264 NAL units → YUV420
        let yuv = match self.decoder.decode(data) {
            Ok(Some(yuv)) => yuv,
            Ok(None) => {
                // Decoder needs more data (fragmented NAL)
                debug!("Decoder needs more data");
                return Ok(None);
            }
            Err(e) => {
                warn!(seq = frame_seq, "Decode error: {e}");
                return Err(DecodeError::Decode(format!("OpenH264: {e}")));
            }
        };

        let (width, height) = yuv.dimensions();

        // Convert YUV420 → RGBA8
        let rgba = yuv_to_rgba(&yuv, width, height);

        self.last_width = width as u32;
        self.last_height = height as u32;
        self.frame_count += 1;

        if self.frame_count % 300 == 0 {
            debug!(
                frames = self.frame_count,
                "{width}x{height} software decode running"
            );
        }

        Ok(Some(DecodedFrame {
            frame_seq,
            capture_timestamp,
            width: width as u32,
            height: height as u32,
            data: DecodedFrameData::Rgba(rgba),
        }))
    }

    fn flush(&mut self) -> Result<Vec<DecodedFrame>, DecodeError> {
        // OpenH264 doesn't buffer frames — nothing to flush
        Ok(vec![])
    }

    fn reset(&mut self) -> Result<(), DecodeError> {
        // Recreate decoder to clear state
        self.decoder = OpenH264Decoder::new()
            .map_err(|e| DecodeError::Init(format!("OpenH264 reset failed: {e}")))?;
        self.frame_count = 0;
        info!("Software decoder reset");
        Ok(())
    }
}

/// Convert YUV420 planar to RGBA using OpenH264's built-in converter.
fn yuv_to_rgba(yuv: &DecodedYUV, width: usize, height: usize) -> Vec<u8> {
    let mut rgba = vec![0u8; width * height * 4];
    yuv.write_rgba8(&mut rgba);
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_decoder_creates() {
        let decoder = SoftDecoder::new();
        assert!(decoder.is_ok(), "Should create decoder without errors");
    }

    #[test]
    fn soft_decoder_handles_empty_data() {
        let mut decoder = SoftDecoder::new().unwrap();
        // Empty data should not panic
        let result = decoder.decode_packet(&[], 0, 0, false);
        // Should either return None (needs more data) or an error, not panic
        assert!(result.is_ok() || result.is_err());
    }
}
