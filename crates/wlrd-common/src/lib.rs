//! # wlrd-common
//!
//! Shared utilities for the wlrd remote display system:
//! - Cryptographic identity and Noise Protocol handshake
//! - QUIC transport with stream multiplexing
//! - Configuration (TOML-based)

pub mod config;
pub mod crypto;
pub mod transport;

pub use config::{ClientConfig, ServerConfig};
pub use crypto::{Identity, NoiseHandshake, NoiseTransport, PairingInfo};
pub use transport::QuicTransport;
