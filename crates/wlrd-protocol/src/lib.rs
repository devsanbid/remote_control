//! # wlrd-protocol
//!
//! Wire-format protocol definitions for the wlrd remote display system.
//! All message types are codec-agnostic, zero-copy where possible,
//! and designed for sub-microsecond encode/decode.

pub mod error;
pub mod messages;

pub use error::ProtocolError;
pub use messages::{
    ControlMessage, ControlType, InputEvent, InputEventType, MessageType, VideoCodec,
    VideoFrameHeader, frame_flags,
};

/// Protocol magic bytes: "VR" (0x56 0x52)
pub const PROTOCOL_MAGIC: u16 = 0x5652;

/// Protocol version
pub const PROTOCOL_VERSION: u8 = 1;

/// Maximum payload size (16 MiB — enough for 4K IDR frame)
pub const MAX_PAYLOAD_SIZE: u32 = 16 * 1024 * 1024;
