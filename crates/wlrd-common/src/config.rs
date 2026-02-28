//! Configuration types for server and client.
//!
//! Uses TOML for human-readable config files.

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// Server configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Bind address for QUIC listener
    #[serde(default = "default_bind_addr")]
    pub bind_addr: SocketAddr,

    /// Path to identity key file
    #[serde(default = "default_identity_path")]
    pub identity_path: PathBuf,

    /// Encoder settings
    #[serde(default)]
    pub encoder: EncoderConfig,

    /// Capture settings
    #[serde(default)]
    pub capture: CaptureConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_bind_addr(),
            identity_path: default_identity_path(),
            encoder: EncoderConfig::default(),
            capture: CaptureConfig::default(),
        }
    }
}

impl ServerConfig {
    /// Load config from TOML file, falling back to defaults for missing fields.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        if path.exists() {
            let content = std::fs::read_to_string(path)?;
            let config: Self = toml::from_str(&content)?;
            Ok(config)
        } else {
            Ok(Self::default())
        }
    }

    /// Save config to TOML file.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = toml::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }
}

/// Client configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientConfig {
    /// Server address to connect to
    pub server_addr: SocketAddr,

    /// Path to identity key file
    #[serde(default = "default_client_identity_path")]
    pub identity_path: PathBuf,

    /// Path to known server keys file
    #[serde(default = "default_known_servers_path")]
    pub known_servers_path: PathBuf,

    /// Display settings
    #[serde(default)]
    pub display: DisplayConfig,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            server_addr: "127.0.0.1:9867".parse().unwrap(),
            identity_path: default_client_identity_path(),
            known_servers_path: default_known_servers_path(),
            display: DisplayConfig::default(),
        }
    }
}

impl ClientConfig {
    /// Load config from TOML file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        if path.exists() {
            let content = std::fs::read_to_string(path)?;
            let config: Self = toml::from_str(&content)?;
            Ok(config)
        } else {
            Ok(Self::default())
        }
    }

    /// Save config to TOML file.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = toml::to_string_pretty(self)?;
        std::fs::write(path, content)?;
        Ok(())
    }
}

/// Encoder configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncoderConfig {
    /// Video codec
    #[serde(default = "default_codec")]
    pub codec: String,

    /// Target bitrate in kbps
    #[serde(default = "default_bitrate")]
    pub bitrate_kbps: u32,

    /// Target framerate
    #[serde(default = "default_fps")]
    pub fps: u32,

    /// Encoder preset (speed vs quality tradeoff)
    #[serde(default = "default_preset")]
    pub preset: String,

    /// Maximum B-frames (0 for low latency)
    #[serde(default)]
    pub max_b_frames: u32,

    /// GOP size (0 = infinite, use intra refresh)
    #[serde(default = "default_gop")]
    pub gop_size: u32,

    /// Enable intra refresh (replaces IDR frames)
    #[serde(default = "default_true")]
    pub intra_refresh: bool,

    /// Hardware encoder preference order
    #[serde(default = "default_hw_encoders")]
    pub hw_priority: Vec<String>,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            codec: default_codec(),
            bitrate_kbps: default_bitrate(),
            fps: default_fps(),
            preset: default_preset(),
            max_b_frames: 0,
            gop_size: default_gop(),
            intra_refresh: true,
            hw_priority: default_hw_encoders(),
        }
    }
}

/// Capture configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureConfig {
    /// Preferred pixel format (e.g., "NV12", "BGRA")
    #[serde(default = "default_pixel_format")]
    pub preferred_format: String,

    /// Whether to embed cursor in frame
    #[serde(default = "default_true")]
    pub embed_cursor: bool,

    /// Maximum capture resolution (0 = native)
    #[serde(default)]
    pub max_width: u32,

    /// Maximum capture resolution (0 = native)
    #[serde(default)]
    pub max_height: u32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            preferred_format: default_pixel_format(),
            embed_cursor: true,
            max_width: 0,
            max_height: 0,
        }
    }
}

/// Client display configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayConfig {
    /// Present mode: "immediate" (no VSync, possible tearing, lowest latency)
    /// or "mailbox" (VSync, no tearing, +1 frame latency)
    #[serde(default = "default_present_mode")]
    pub present_mode: String,

    /// Enable fullscreen on connect
    #[serde(default)]
    pub fullscreen: bool,

    /// Window width (0 = match server resolution)
    #[serde(default)]
    pub width: u32,

    /// Window height (0 = match server resolution)
    #[serde(default)]
    pub height: u32,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            present_mode: default_present_mode(),
            fullscreen: false,
            width: 0,
            height: 0,
        }
    }
}

/// Configuration errors.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("TOML parse error: {0}")]
    TomlRead(#[from] toml::de::Error),

    #[error("TOML serialize error: {0}")]
    TomlWrite(#[from] toml::ser::Error),
}

// --- Default value functions ---

fn default_bind_addr() -> SocketAddr {
    "0.0.0.0:9867".parse().unwrap()
}

fn default_identity_path() -> PathBuf {
    dirs_path("wlrd/server_identity.key")
}

fn default_client_identity_path() -> PathBuf {
    dirs_path("wlrd/client_identity.key")
}

fn default_known_servers_path() -> PathBuf {
    dirs_path("wlrd/known_servers.toml")
}

fn default_codec() -> String {
    "h264".into()
}

fn default_bitrate() -> u32 {
    15_000
}

fn default_fps() -> u32 {
    60
}

fn default_preset() -> String {
    "ultrafast".into()
}

fn default_gop() -> u32 {
    0
}

fn default_true() -> bool {
    true
}

fn default_hw_encoders() -> Vec<String> {
    vec![
        "h264_nvenc".into(),
        "h264_vaapi".into(),
        "h264_amf".into(),
    ]
}

fn default_pixel_format() -> String {
    "NV12".into()
}

fn default_present_mode() -> String {
    "immediate".into()
}

/// Get a path under XDG_CONFIG_HOME (or ~/.config)
fn dirs_path(relative: &str) -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".config")
        });
    base.join(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_config_defaults() {
        let config = ServerConfig::default();
        assert_eq!(config.bind_addr.port(), 9867);
        assert_eq!(config.encoder.bitrate_kbps, 15_000);
        assert_eq!(config.encoder.max_b_frames, 0);
        assert!(config.encoder.intra_refresh);
        assert_eq!(config.encoder.fps, 60);
    }

    #[test]
    fn server_config_toml_roundtrip() {
        let config = ServerConfig::default();
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: ServerConfig = toml::from_str(&toml_str).unwrap();
        assert_eq!(config.bind_addr, parsed.bind_addr);
        assert_eq!(config.encoder.bitrate_kbps, parsed.encoder.bitrate_kbps);
    }

    #[test]
    fn client_config_defaults() {
        let config = ClientConfig::default();
        assert_eq!(config.display.present_mode, "immediate");
        assert!(!config.display.fullscreen);
    }
}
