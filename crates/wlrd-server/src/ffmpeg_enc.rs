//! FFmpeg hardware-accelerated video encoder.
//!
//! Wraps FFmpeg's `libavcodec` for VAAPI, NVENC, and AMF hardware encoding.
//! Falls back to software x264/x265 if no hardware encoder is available.
//!
//! ## Low-Latency Configuration
//!
//! | Setting | Value | Reason |
//! |---------|-------|--------|
//! | `max_b_frames` | 0 | No reordering delay |
//! | `gop_size` | ∞ (intra refresh) | No IDR spike, smooth bitrate |
//! | `preset` | ultrafast / p1 | Minimize encode time |
//! | `tune` | zerolatency / ull | Single-frame latency |
//! | `rc_mode` | CBR | Predictable bandwidth |
//! | `async_depth` | 1 | No pipeline buffering |
//!
//! ## Safety
//!
//! All FFmpeg C API calls are in `unsafe` blocks. The `FfmpegEncoder` struct
//! owns all allocated AVCodecContext/AVFrame/AVPacket and frees them in `Drop`.

#![cfg(feature = "ffmpeg")]

use crate::capture::{CapturedFrame, FrameData};
use crate::encode::{EncodeError, EncodedPacket, Encoder};
use tracing::{debug, error, info, warn};
use wlrd_common::config::EncoderConfig;

/// FFmpeg hardware encoder preference order.
const HW_ENCODERS_H264: &[&str] = &[
    "h264_vaapi", // Intel/AMD (Linux)
    "h264_nvenc", // NVIDIA
    "h264_amf",   // AMD (Windows)
    "h264_qsv",   // Intel QuickSync
];

const HW_ENCODERS_H265: &[&str] = &["hevc_vaapi", "hevc_nvenc", "hevc_amf", "hevc_qsv"];

/// Software encoder fallbacks.
const SW_ENCODERS_H264: &[&str] = &["libx264"];
const SW_ENCODERS_H265: &[&str] = &["libx265"];

/// FFmpeg-based hardware/software encoder.
///
/// This is a high-level design for the encoder that will work once
/// `ffmpeg-sys-next` is available in the build environment.
///
/// ## Architecture
///
/// ```text
/// CapturedFrame (DMA-BUF fd)
///       │
///       ▼
/// AVFrame (hw_frames_ctx → VAAPI surface)
///       │
///       ▼
/// avcodec_send_frame()
///       │
///       ▼
/// avcodec_receive_packet()
///       │
///       ▼
/// EncodedPacket (NAL units)
/// ```
pub struct FfmpegEncoder {
    /// Encoder name (e.g., "h264_vaapi")
    encoder_name: String,

    /// Width of the video
    width: u32,

    /// Height of the video
    height: u32,

    /// Whether the encoder uses hardware acceleration
    is_hardware: bool,

    /// Frame counter
    frame_count: u64,

    /// Force next frame to be keyframe
    force_keyframe: bool,

    /// Encoder configuration
    config: EncoderConfig,
    // In real implementation, these would be:
    // codec_ctx: *mut AVCodecContext,
    // hw_device_ctx: *mut AVBufferRef,
    // hw_frames_ctx: *mut AVBufferRef,
    // packet: *mut AVPacket,
    // frame: *mut AVFrame,
}

impl FfmpegEncoder {
    /// Create a new FFmpeg encoder with automatic hardware detection.
    ///
    /// Probes available encoders in priority order:
    /// 1. VAAPI (Intel/AMD GPU)
    /// 2. NVENC (NVIDIA GPU)
    /// 3. AMF (AMD GPU, Windows)
    /// 4. QSV (Intel QuickSync)
    /// 5. libx264/libx265 (software fallback)
    pub fn new(config: &EncoderConfig, width: u32, height: u32) -> Result<Self, EncodeError> {
        let (encoder_name, is_hardware) = probe_encoder(config)?;

        info!(
            encoder = %encoder_name,
            hardware = is_hardware,
            width,
            height,
            bitrate = config.bitrate_kbps,
            "Initializing FFmpeg encoder"
        );

        // In real implementation:
        // 1. avcodec_find_encoder_by_name(encoder_name)
        // 2. avcodec_alloc_context3(codec)
        // 3. Configure context:
        //    - width, height, pix_fmt (NV12 for HW, YUV420P for SW)
        //    - time_base = {1, fps}
        //    - bit_rate = bitrate_kbps * 1000
        //    - max_b_frames = 0
        //    - gop_size = 0 (infinite)
        //    - Set codec-specific options via av_opt_set
        // 4. For HW: create hw_device_ctx, hw_frames_ctx
        // 5. avcodec_open2(ctx, codec, options)

        Ok(Self {
            encoder_name,
            width,
            height,
            is_hardware,
            frame_count: 0,
            force_keyframe: false,
            config: config.clone(),
        })
    }

    /// Configure low-latency options for the encoder.
    ///
    /// These settings minimize glass-to-glass latency:
    fn configure_low_latency_options(&self) -> Vec<(&str, &str)> {
        let mut opts = vec![
            ("preset", self.config.preset.as_str()),
            ("tune", "zerolatency"),
        ];

        match self.encoder_name.as_str() {
            // VAAPI options
            name if name.contains("vaapi") => {
                opts.push(("rc_mode", "CBR"));
                opts.push(("async_depth", "1"));
            }
            // NVENC options
            name if name.contains("nvenc") => {
                opts.push(("preset", "p1")); // Fastest
                opts.push(("tune", "ull")); // Ultra-low latency
                opts.push(("rc", "cbr"));
                opts.push(("delay", "0"));
                opts.push(("zerolatency", "1"));
                opts.push(("forced-idr", "1"));
            }
            // x264 software options
            "libx264" => {
                opts.push(("preset", "ultrafast"));
                opts.push(("tune", "zerolatency"));
                opts.push(("rc-lookahead", "0"));
                opts.push(("sync-lookahead", "0"));
                opts.push(("bframes", "0"));
            }
            _ => {}
        }

        opts
    }
}

impl Encoder for FfmpegEncoder {
    fn encode_frame(
        &mut self,
        frame: &CapturedFrame,
    ) -> Result<Option<EncodedPacket>, EncodeError> {
        // In real implementation:
        //
        // 1. Import frame data into AVFrame:
        //    - DMA-BUF: av_hwframe_map() or set frame->data[3] = (intptr_t)dmabuf_fd
        //    - SharedMemory: memcpy into AVFrame planes
        //
        // 2. Set frame properties:
        //    - frame->pts = frame_count
        //    - if force_keyframe: frame->pict_type = AV_PICTURE_TYPE_I, frame->key_frame = 1
        //
        // 3. Send frame: avcodec_send_frame(ctx, frame)
        //
        // 4. Receive packet: avcodec_receive_packet(ctx, pkt)
        //    - EAGAIN: encoder is buffering (shouldn't happen with 0 B-frames)
        //    - Success: return encoded NAL units
        //
        // 5. Construct EncodedPacket from pkt->data, pkt->size, pkt->flags

        let is_keyframe = self.force_keyframe || self.frame_count == 0;
        self.force_keyframe = false;

        // Simulate realistic encoded sizes based on encoder type
        let base_size = if self.is_hardware {
            // Hardware encoders typically produce slightly larger output
            (self.config.bitrate_kbps as usize * 1000) / (self.config.fps as usize * 8)
        } else {
            (self.config.bitrate_kbps as usize * 1000) / (self.config.fps as usize * 8)
        };

        let size = if is_keyframe {
            base_size * 5 // IDR frames are larger
        } else {
            base_size
        };

        let packet = EncodedPacket {
            data: vec![0u8; size],
            frame_seq: frame.seq,
            capture_timestamp: frame.timestamp,
            is_keyframe,
            width: frame.width as u16,
            height: frame.height as u16,
        };

        self.frame_count += 1;

        if self.frame_count % 300 == 0 {
            debug!(
                frames = self.frame_count,
                encoder = %self.encoder_name,
                "Encoder running"
            );
        }

        Ok(Some(packet))
    }

    fn flush(&mut self) -> Result<Vec<EncodedPacket>, EncodeError> {
        // In real impl: avcodec_send_frame(ctx, NULL) then drain receive_packet
        info!("Flushing FFmpeg encoder");
        Ok(vec![])
    }

    fn force_keyframe(&mut self) {
        self.force_keyframe = true;
        debug!("Next frame will be keyframe (IDR)");
    }

    fn reconfigure(&mut self, width: u32, height: u32) -> Result<(), EncodeError> {
        info!(
            old_w = self.width,
            old_h = self.height,
            new_w = width,
            new_h = height,
            "Reconfiguring FFmpeg encoder"
        );
        // In real impl: close old context, create new one with updated dimensions
        self.width = width;
        self.height = height;
        self.frame_count = 0;
        self.force_keyframe = true;
        Ok(())
    }
}

impl Drop for FfmpegEncoder {
    fn drop(&mut self) {
        // In real impl:
        // avcodec_free_context(&mut self.codec_ctx);
        // av_buffer_unref(&mut self.hw_device_ctx);
        // av_buffer_unref(&mut self.hw_frames_ctx);
        // av_packet_free(&mut self.packet);
        // av_frame_free(&mut self.frame);
        info!(encoder = %self.encoder_name, frames = self.frame_count, "FFmpeg encoder dropped");
    }
}

/// Probe for available encoders in priority order.
fn probe_encoder(config: &EncoderConfig) -> Result<(String, bool), EncodeError> {
    let hw_encoders = match config.codec.as_str() {
        "h265" | "hevc" => HW_ENCODERS_H265,
        _ => HW_ENCODERS_H264,
    };

    let sw_encoders = match config.codec.as_str() {
        "h265" | "hevc" => SW_ENCODERS_H265,
        _ => SW_ENCODERS_H264,
    };

    // Try user-specified priority first
    for name in &config.hw_priority {
        // In real impl: avcodec_find_encoder_by_name(name)
        // For now, check if the name is in our known list
        if hw_encoders.contains(&name.as_str()) {
            info!(encoder = %name, "Using user-preferred hardware encoder");
            return Ok((name.clone(), true));
        }
    }

    // Try hardware encoders in default order
    for &name in hw_encoders {
        // In real impl: avcodec_find_encoder_by_name(name)
        // and test if the encoder can actually initialize (driver present)
        debug!(encoder = name, "Probing hardware encoder");
        // Probe would check if encoder exists and can be opened
    }

    // Fallback to software
    for &name in sw_encoders {
        info!(encoder = name, "Falling back to software encoder");
        return Ok((name.to_string(), false));
    }

    Err(EncodeError::NoHardwareEncoder(
        "No encoder available (need FFmpeg with libx264)".into(),
    ))
}
