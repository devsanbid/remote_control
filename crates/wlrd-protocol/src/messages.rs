//! Wire-format message definitions for the wlrd protocol.
//!
//! # Message Types
//!
//! | Type | ID | Direction | Stream |
//! |------|-----|-----------|--------|
//! | VideoFrame | 0x01 | Server → Client | Unidirectional (video) |
//! | InputEvent | 0x02 | Client → Server | Unidirectional (input) |
//! | Control | 0x03 | Bidirectional | Bidirectional (control) |
//!
//! All multi-byte integers are little-endian.

use bytes::{Buf, BufMut, Bytes, BytesMut};

use crate::error::ProtocolError;
use crate::{MAX_PAYLOAD_SIZE, PROTOCOL_MAGIC};

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

/// Message type discriminator (1 byte)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    VideoFrame = 0x01,
    InputEvent = 0x02,
    Control = 0x03,
}

impl TryFrom<u8> for MessageType {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x01 => Ok(Self::VideoFrame),
            0x02 => Ok(Self::InputEvent),
            0x03 => Ok(Self::Control),
            other => Err(ProtocolError::UnknownMessageType(other)),
        }
    }
}

/// Video codec identifier
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoCodec {
    H264 = 0x01,
    H265 = 0x02,
    AV1 = 0x03,
}

impl TryFrom<u8> for VideoCodec {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x01 => Ok(Self::H264),
            0x02 => Ok(Self::H265),
            0x03 => Ok(Self::AV1),
            other => Err(ProtocolError::UnknownCodec(other)),
        }
    }
}

/// Control message types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ControlType {
    Ping = 0x01,
    Pong = 0x02,
    QualityAdjust = 0x03,
    ResolutionChange = 0x04,
    RequestKeyframe = 0x05,
    LatencyReport = 0x06,
}

impl TryFrom<u8> for ControlType {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x01 => Ok(Self::Ping),
            0x02 => Ok(Self::Pong),
            0x03 => Ok(Self::QualityAdjust),
            0x04 => Ok(Self::ResolutionChange),
            0x05 => Ok(Self::RequestKeyframe),
            0x06 => Ok(Self::LatencyReport),
            other => Err(ProtocolError::UnknownControlType(other)),
        }
    }
}

/// Input event types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InputEventType {
    KeyDown = 0x01,
    KeyUp = 0x02,
    MouseMoveAbs = 0x03,
    MouseMoveRel = 0x04,
    MouseButton = 0x05,
    Scroll = 0x06,
}

impl TryFrom<u8> for InputEventType {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x01 => Ok(Self::KeyDown),
            0x02 => Ok(Self::KeyUp),
            0x03 => Ok(Self::MouseMoveAbs),
            0x04 => Ok(Self::MouseMoveRel),
            0x05 => Ok(Self::MouseButton),
            0x06 => Ok(Self::Scroll),
            other => Err(ProtocolError::UnknownInputEventType(other)),
        }
    }
}

// ---------------------------------------------------------------------------
// Video frame flags
// ---------------------------------------------------------------------------

/// Video frame flag bits
pub mod frame_flags {
    /// This frame is a keyframe (IDR)
    pub const KEYFRAME: u8 = 0x01;
    /// Resolution changed from previous frame
    pub const RESOLUTION_CHANGED: u8 = 0x02;
    /// HDR metadata present in payload prefix
    pub const HDR_METADATA: u8 = 0x04;
}

// ---------------------------------------------------------------------------
// VideoFrameHeader (25 bytes on wire)
// ---------------------------------------------------------------------------

/// Video frame header — prefixes every encoded video frame on the video stream.
///
/// Wire layout (25 bytes, little-endian):
/// ```text
/// magic:       u16  (2)  — 0x5652 "VR"
/// msg_type:    u8   (1)  — 0x01
/// frame_seq:   u32  (4)  — monotonic frame sequence number
/// capture_ts:  u64  (8)  — capture timestamp (μs since CLOCK_MONOTONIC epoch)
/// flags:       u8   (1)  — bit field (keyframe, resolution_changed, hdr)
/// width:       u16  (2)  — frame width in pixels
/// height:      u16  (2)  — frame height in pixels
/// codec:       u8   (1)  — VideoCodec discriminant
/// payload_len: u32  (4)  — length of following NAL unit payload
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrameHeader {
    pub frame_seq: u32,
    pub capture_ts: u64,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub codec: VideoCodec,
    pub payload_len: u32,
}

impl VideoFrameHeader {
    /// Encoded size in bytes (constant)
    pub const WIRE_SIZE: usize = 25;

    /// Encode header into a byte buffer.
    pub fn encode(&self, buf: &mut BytesMut) {
        buf.reserve(Self::WIRE_SIZE);
        buf.put_u16_le(PROTOCOL_MAGIC);
        buf.put_u8(MessageType::VideoFrame as u8);
        buf.put_u32_le(self.frame_seq);
        buf.put_u64_le(self.capture_ts);
        buf.put_u8(self.flags);
        buf.put_u16_le(self.width);
        buf.put_u16_le(self.height);
        buf.put_u8(self.codec as u8);
        buf.put_u32_le(self.payload_len);
    }

    /// Decode header from a byte buffer.
    pub fn decode(buf: &mut impl Buf) -> Result<Self, ProtocolError> {
        if buf.remaining() < Self::WIRE_SIZE {
            return Err(ProtocolError::BufferTooSmall {
                needed: Self::WIRE_SIZE,
                available: buf.remaining(),
            });
        }

        let magic = buf.get_u16_le();
        if magic != PROTOCOL_MAGIC {
            return Err(ProtocolError::InvalidMagic(magic));
        }

        let msg_type = MessageType::try_from(buf.get_u8())?;
        if msg_type != MessageType::VideoFrame {
            return Err(ProtocolError::UnknownMessageType(msg_type as u8));
        }

        let frame_seq = buf.get_u32_le();
        let capture_ts = buf.get_u64_le();
        let flags = buf.get_u8();
        let width = buf.get_u16_le();
        let height = buf.get_u16_le();
        let codec = VideoCodec::try_from(buf.get_u8())?;
        let payload_len = buf.get_u32_le();

        if payload_len > MAX_PAYLOAD_SIZE {
            return Err(ProtocolError::PayloadTooLarge(payload_len, MAX_PAYLOAD_SIZE));
        }

        Ok(Self {
            frame_seq,
            capture_ts,
            flags,
            width,
            height,
            codec,
            payload_len,
        })
    }

    /// Returns true if this is a keyframe (IDR).
    pub fn is_keyframe(&self) -> bool {
        self.flags & frame_flags::KEYFRAME != 0
    }
}

// ---------------------------------------------------------------------------
// InputEvent (41 bytes on wire)
// ---------------------------------------------------------------------------

/// Input event data payload (16 bytes, interpretation depends on event_type).
///
/// Layout per event type:
/// - KeyDown/KeyUp:      scancode: u32, padding: [u8; 12]
/// - MouseMoveAbs:       x: u32, y: u32, client_w: u16, client_h: u16, monitor_idx: u8, pad: [u8; 3]
/// - MouseMoveRel:       dx: i32, dy: i32, padding: [u8; 8]
/// - MouseButton:        button: u32, pressed: u8, padding: [u8; 11]
/// - Scroll:             axis: u8, value_fixed: i32, padding: [u8; 11]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEvent {
    pub input_seq: u32,
    pub timestamp: u64,
    pub event_type: InputEventType,
    pub event_data: [u8; 16],
}

impl InputEvent {
    /// Encoded size in bytes (constant)
    pub const WIRE_SIZE: usize = 32;

    /// Create a key down event.
    pub fn key_down(seq: u32, ts: u64, scancode: u32) -> Self {
        let mut data = [0u8; 16];
        data[0..4].copy_from_slice(&scancode.to_le_bytes());
        Self {
            input_seq: seq,
            timestamp: ts,
            event_type: InputEventType::KeyDown,
            event_data: data,
        }
    }

    /// Create a key up event.
    pub fn key_up(seq: u32, ts: u64, scancode: u32) -> Self {
        let mut data = [0u8; 16];
        data[0..4].copy_from_slice(&scancode.to_le_bytes());
        Self {
            input_seq: seq,
            timestamp: ts,
            event_type: InputEventType::KeyUp,
            event_data: data,
        }
    }

    /// Create an absolute mouse move event.
    pub fn mouse_move_abs(
        seq: u32,
        ts: u64,
        x: u32,
        y: u32,
        client_w: u16,
        client_h: u16,
        monitor_idx: u8,
    ) -> Self {
        let mut data = [0u8; 16];
        data[0..4].copy_from_slice(&x.to_le_bytes());
        data[4..8].copy_from_slice(&y.to_le_bytes());
        data[8..10].copy_from_slice(&client_w.to_le_bytes());
        data[10..12].copy_from_slice(&client_h.to_le_bytes());
        data[12] = monitor_idx;
        Self {
            input_seq: seq,
            timestamp: ts,
            event_type: InputEventType::MouseMoveAbs,
            event_data: data,
        }
    }

    /// Create a relative mouse move event.
    pub fn mouse_move_rel(seq: u32, ts: u64, dx: i32, dy: i32) -> Self {
        let mut data = [0u8; 16];
        data[0..4].copy_from_slice(&dx.to_le_bytes());
        data[4..8].copy_from_slice(&dy.to_le_bytes());
        Self {
            input_seq: seq,
            timestamp: ts,
            event_type: InputEventType::MouseMoveRel,
            event_data: data,
        }
    }

    /// Create a mouse button event.
    pub fn mouse_button(seq: u32, ts: u64, button: u32, pressed: bool) -> Self {
        let mut data = [0u8; 16];
        data[0..4].copy_from_slice(&button.to_le_bytes());
        data[4] = pressed as u8;
        Self {
            input_seq: seq,
            timestamp: ts,
            event_type: InputEventType::MouseButton,
            event_data: data,
        }
    }

    /// Create a scroll event.
    pub fn scroll(seq: u32, ts: u64, axis: u8, value: i32) -> Self {
        let mut data = [0u8; 16];
        data[0] = axis;
        data[1..5].copy_from_slice(&value.to_le_bytes());
        Self {
            input_seq: seq,
            timestamp: ts,
            event_type: InputEventType::Scroll,
            event_data: data,
        }
    }

    /// Extract scancode from key events.
    pub fn scancode(&self) -> u32 {
        u32::from_le_bytes(self.event_data[0..4].try_into().unwrap())
    }

    /// Encode into byte buffer.
    pub fn encode(&self, buf: &mut BytesMut) {
        buf.reserve(Self::WIRE_SIZE);
        buf.put_u16_le(PROTOCOL_MAGIC);
        buf.put_u8(MessageType::InputEvent as u8);
        buf.put_u32_le(self.input_seq);
        buf.put_u64_le(self.timestamp);
        buf.put_u8(self.event_type as u8);
        buf.put_slice(&self.event_data);
    }

    /// Decode from byte buffer.
    pub fn decode(buf: &mut impl Buf) -> Result<Self, ProtocolError> {
        if buf.remaining() < Self::WIRE_SIZE {
            return Err(ProtocolError::BufferTooSmall {
                needed: Self::WIRE_SIZE,
                available: buf.remaining(),
            });
        }

        let magic = buf.get_u16_le();
        if magic != PROTOCOL_MAGIC {
            return Err(ProtocolError::InvalidMagic(magic));
        }

        let msg_type = MessageType::try_from(buf.get_u8())?;
        if msg_type != MessageType::InputEvent {
            return Err(ProtocolError::UnknownMessageType(msg_type as u8));
        }

        let input_seq = buf.get_u32_le();
        let timestamp = buf.get_u64_le();
        let event_type = InputEventType::try_from(buf.get_u8())?;
        let mut event_data = [0u8; 16];
        buf.copy_to_slice(&mut event_data);

        Ok(Self {
            input_seq,
            timestamp,
            event_type,
            event_data,
        })
    }
}

// ---------------------------------------------------------------------------
// ControlMessage (variable length)
// ---------------------------------------------------------------------------

/// Control channel message.
///
/// Wire layout:
/// ```text
/// magic:       u16  (2)  — 0x5652
/// msg_type:    u8   (1)  — 0x03
/// ctrl_type:   u8   (1)
/// payload_len: u16  (2)
/// payload:     [u8] (N)
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlMessage {
    pub ctrl_type: ControlType,
    pub payload: Bytes,
}

impl ControlMessage {
    /// Minimum header size (without payload)
    pub const HEADER_SIZE: usize = 6;

    /// Create a Ping message with the given timestamp.
    pub fn ping(timestamp: u64) -> Self {
        Self {
            ctrl_type: ControlType::Ping,
            payload: Bytes::copy_from_slice(&timestamp.to_le_bytes()),
        }
    }

    /// Create a Pong message echoing the ping timestamp.
    pub fn pong(timestamp: u64) -> Self {
        Self {
            ctrl_type: ControlType::Pong,
            payload: Bytes::copy_from_slice(&timestamp.to_le_bytes()),
        }
    }

    /// Create a keyframe request.
    pub fn request_keyframe() -> Self {
        Self {
            ctrl_type: ControlType::RequestKeyframe,
            payload: Bytes::new(),
        }
    }

    /// Create a latency report (client → server).
    pub fn latency_report(latency_us: u64, jitter_us: u32) -> Self {
        let mut data = BytesMut::with_capacity(12);
        data.put_u64_le(latency_us);
        data.put_u32_le(jitter_us);
        Self {
            ctrl_type: ControlType::LatencyReport,
            payload: data.freeze(),
        }
    }

    /// Create a quality adjustment (server → client or client → server).
    pub fn quality_adjust(bitrate_kbps: u32, fps: u8) -> Self {
        let mut data = BytesMut::with_capacity(5);
        data.put_u32_le(bitrate_kbps);
        data.put_u8(fps);
        Self {
            ctrl_type: ControlType::QualityAdjust,
            payload: data.freeze(),
        }
    }

    /// Create a resolution change notification.
    pub fn resolution_change(width: u16, height: u16) -> Self {
        let mut data = BytesMut::with_capacity(4);
        data.put_u16_le(width);
        data.put_u16_le(height);
        Self {
            ctrl_type: ControlType::ResolutionChange,
            payload: data.freeze(),
        }
    }

    /// Encode into byte buffer.
    pub fn encode(&self, buf: &mut BytesMut) {
        let payload_len = self.payload.len() as u16;
        buf.reserve(Self::HEADER_SIZE + self.payload.len());
        buf.put_u16_le(PROTOCOL_MAGIC);
        buf.put_u8(MessageType::Control as u8);
        buf.put_u8(self.ctrl_type as u8);
        buf.put_u16_le(payload_len);
        buf.put_slice(&self.payload);
    }

    /// Decode from byte buffer.
    pub fn decode(buf: &mut impl Buf) -> Result<Self, ProtocolError> {
        if buf.remaining() < Self::HEADER_SIZE {
            return Err(ProtocolError::BufferTooSmall {
                needed: Self::HEADER_SIZE,
                available: buf.remaining(),
            });
        }

        let magic = buf.get_u16_le();
        if magic != PROTOCOL_MAGIC {
            return Err(ProtocolError::InvalidMagic(magic));
        }

        let msg_type = MessageType::try_from(buf.get_u8())?;
        if msg_type != MessageType::Control {
            return Err(ProtocolError::UnknownMessageType(msg_type as u8));
        }

        let ctrl_type = ControlType::try_from(buf.get_u8())?;
        let payload_len = buf.get_u16_le() as usize;

        if buf.remaining() < payload_len {
            return Err(ProtocolError::BufferTooSmall {
                needed: payload_len,
                available: buf.remaining(),
            });
        }

        let payload = buf.copy_to_bytes(payload_len);

        Ok(Self { ctrl_type, payload })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_frame_header_roundtrip() {
        let header = VideoFrameHeader {
            frame_seq: 42,
            capture_ts: 1_000_000,
            flags: frame_flags::KEYFRAME | frame_flags::RESOLUTION_CHANGED,
            width: 1920,
            height: 1080,
            codec: VideoCodec::H264,
            payload_len: 32768,
        };

        let mut buf = BytesMut::new();
        header.encode(&mut buf);
        assert_eq!(buf.len(), VideoFrameHeader::WIRE_SIZE);

        let decoded = VideoFrameHeader::decode(&mut buf.freeze()).unwrap();
        assert_eq!(header, decoded);
        assert!(decoded.is_keyframe());
    }

    #[test]
    fn video_frame_header_h265() {
        let header = VideoFrameHeader {
            frame_seq: 0,
            capture_ts: 0,
            flags: 0,
            width: 3840,
            height: 2160,
            codec: VideoCodec::H265,
            payload_len: 0,
        };

        let mut buf = BytesMut::new();
        header.encode(&mut buf);
        let decoded = VideoFrameHeader::decode(&mut buf.freeze()).unwrap();
        assert_eq!(header, decoded);
        assert!(!decoded.is_keyframe());
    }

    #[test]
    fn video_frame_header_invalid_magic() {
        let mut buf = BytesMut::new();
        buf.put_u16_le(0xDEAD); // wrong magic
        buf.put_u8(0x01);
        buf.put_slice(&[0u8; 22]);

        let result = VideoFrameHeader::decode(&mut buf.freeze());
        assert!(matches!(result, Err(ProtocolError::InvalidMagic(0xDEAD))));
    }

    #[test]
    fn video_frame_header_buffer_too_small() {
        let buf = Bytes::from_static(&[0u8; 10]);
        let result = VideoFrameHeader::decode(&mut buf.clone());
        assert!(matches!(result, Err(ProtocolError::BufferTooSmall { .. })));
    }

    #[test]
    fn input_event_key_roundtrip() {
        let event = InputEvent::key_down(1, 500_000, 30); // scancode 30 = 'a'
        let mut buf = BytesMut::new();
        event.encode(&mut buf);
        assert_eq!(buf.len(), InputEvent::WIRE_SIZE);

        let decoded = InputEvent::decode(&mut buf.freeze()).unwrap();
        assert_eq!(event, decoded);
        assert_eq!(decoded.scancode(), 30);
    }

    #[test]
    fn input_event_mouse_abs_roundtrip() {
        let event = InputEvent::mouse_move_abs(5, 1000, 960, 540, 1920, 1080, 0);
        let mut buf = BytesMut::new();
        event.encode(&mut buf);
        let decoded = InputEvent::decode(&mut buf.freeze()).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn input_event_mouse_rel_roundtrip() {
        let event = InputEvent::mouse_move_rel(10, 2000, -5, 3);
        let mut buf = BytesMut::new();
        event.encode(&mut buf);
        let decoded = InputEvent::decode(&mut buf.freeze()).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn input_event_button_roundtrip() {
        let event = InputEvent::mouse_button(11, 3000, 0x110, true); // BTN_LEFT
        let mut buf = BytesMut::new();
        event.encode(&mut buf);
        let decoded = InputEvent::decode(&mut buf.freeze()).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn input_event_scroll_roundtrip() {
        let event = InputEvent::scroll(12, 4000, 0, -120);
        let mut buf = BytesMut::new();
        event.encode(&mut buf);
        let decoded = InputEvent::decode(&mut buf.freeze()).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn control_ping_pong_roundtrip() {
        let ping = ControlMessage::ping(123456789);
        let mut buf = BytesMut::new();
        ping.encode(&mut buf);
        let decoded = ControlMessage::decode(&mut buf.freeze()).unwrap();
        assert_eq!(ping, decoded);
        assert_eq!(decoded.ctrl_type, ControlType::Ping);
        assert_eq!(decoded.payload.len(), 8);
    }

    #[test]
    fn control_keyframe_request_roundtrip() {
        let msg = ControlMessage::request_keyframe();
        let mut buf = BytesMut::new();
        msg.encode(&mut buf);
        let decoded = ControlMessage::decode(&mut buf.freeze()).unwrap();
        assert_eq!(msg, decoded);
        assert!(decoded.payload.is_empty());
    }

    #[test]
    fn control_latency_report_roundtrip() {
        let msg = ControlMessage::latency_report(15000, 500);
        let mut buf = BytesMut::new();
        msg.encode(&mut buf);
        let decoded = ControlMessage::decode(&mut buf.freeze()).unwrap();
        assert_eq!(msg, decoded);
        assert_eq!(decoded.payload.len(), 12);
    }

    #[test]
    fn control_quality_adjust_roundtrip() {
        let msg = ControlMessage::quality_adjust(15000, 60);
        let mut buf = BytesMut::new();
        msg.encode(&mut buf);
        let decoded = ControlMessage::decode(&mut buf.freeze()).unwrap();
        assert_eq!(msg, decoded);
    }

    #[test]
    fn control_resolution_change_roundtrip() {
        let msg = ControlMessage::resolution_change(3840, 2160);
        let mut buf = BytesMut::new();
        msg.encode(&mut buf);
        let decoded = ControlMessage::decode(&mut buf.freeze()).unwrap();
        assert_eq!(msg, decoded);
    }
}
