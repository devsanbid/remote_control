use thiserror::Error;

/// Protocol-level errors
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid magic bytes: expected 0x5652, got 0x{0:04X}")]
    InvalidMagic(u16),

    #[error("unknown message type: 0x{0:02X}")]
    UnknownMessageType(u8),

    #[error("unknown codec: 0x{0:02X}")]
    UnknownCodec(u8),

    #[error("unknown control type: 0x{0:02X}")]
    UnknownControlType(u8),

    #[error("unknown input event type: 0x{0:02X}")]
    UnknownInputEventType(u8),

    #[error("payload too large: {0} bytes (max {1})")]
    PayloadTooLarge(u32, u32),

    #[error("buffer too small: need {needed} bytes, have {available}")]
    BufferTooSmall { needed: usize, available: usize },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
