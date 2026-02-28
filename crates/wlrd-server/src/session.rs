//! Wayland session detection and compositor identification.

use std::path::PathBuf;
use thiserror::Error;
use tracing::info;

/// Detected Wayland compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compositor {
    /// KDE Plasma 6 (KWin Wayland)
    KWin,
    /// Hyprland
    Hyprland,
    /// wlroots-based (Sway, etc.)
    Wlroots,
    /// Unknown Wayland compositor
    Unknown,
}

/// Information about the active Wayland session.
#[derive(Debug, Clone)]
pub struct WaylandSession {
    /// Wayland display name (e.g., "wayland-1")
    pub display: String,
    /// Path to Wayland socket
    pub socket_path: PathBuf,
    /// Detected compositor
    pub compositor: Compositor,
    /// XDG_RUNTIME_DIR
    pub runtime_dir: PathBuf,
}

/// Session detection errors.
#[derive(Debug, Error)]
pub enum SessionError {
    #[error("not a Wayland session (XDG_SESSION_TYPE={0:?})")]
    NotWayland(Option<String>),

    #[error("WAYLAND_DISPLAY not set")]
    NoWaylandDisplay,

    #[error("XDG_RUNTIME_DIR not set")]
    NoRuntimeDir,

    #[error("Wayland socket not found: {0}")]
    NoSocket(PathBuf),
}

/// Detect the current Wayland session.
///
/// Checks environment variables and socket files to determine:
/// - Whether we're running under Wayland
/// - Which compositor is active
/// - Where the Wayland socket is
pub fn detect_wayland_session() -> Result<WaylandSession, SessionError> {
    // Check XDG_SESSION_TYPE
    let session_type = std::env::var("XDG_SESSION_TYPE").ok();
    if session_type.as_deref() != Some("wayland") {
        // Also check if WAYLAND_DISPLAY is set (some systems don't set XDG_SESSION_TYPE)
        if std::env::var("WAYLAND_DISPLAY").is_err() {
            return Err(SessionError::NotWayland(session_type));
        }
    }

    // Get WAYLAND_DISPLAY
    let wl_display = std::env::var("WAYLAND_DISPLAY")
        .map_err(|_| SessionError::NoWaylandDisplay)?;

    // Get XDG_RUNTIME_DIR
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map_err(|_| SessionError::NoRuntimeDir)?;

    // Check socket exists
    let socket_path = runtime_dir.join(&wl_display);
    if !socket_path.exists() {
        // Some compositors use a different path format
        let alt_path = runtime_dir.join(format!("{wl_display}.lock"));
        if !alt_path.exists() {
            // Don't fail hard — socket might be in a non-standard location
            info!("Wayland socket not found at {}, continuing anyway", socket_path.display());
        }
    }

    // Detect compositor
    let compositor = detect_compositor();
    info!(compositor = ?compositor, wayland_display = %wl_display, "Detected Wayland session");

    Ok(WaylandSession {
        display: wl_display,
        socket_path,
        compositor,
        runtime_dir,
    })
}

/// Detect which Wayland compositor is running.
fn detect_compositor() -> Compositor {
    // Hyprland sets HYPRLAND_INSTANCE_SIGNATURE
    if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok() {
        return Compositor::Hyprland;
    }

    // KDE sets KDE_FULL_SESSION and/or KDE_SESSION_VERSION
    if std::env::var("KDE_FULL_SESSION").is_ok() || std::env::var("KDE_SESSION_VERSION").is_ok() {
        return Compositor::KWin;
    }

    // Sway sets SWAYSOCK
    if std::env::var("SWAYSOCK").is_ok() {
        return Compositor::Wlroots;
    }

    // Check XDG_CURRENT_DESKTOP as fallback
    if let Ok(desktop) = std::env::var("XDG_CURRENT_DESKTOP") {
        let desktop_lower = desktop.to_lowercase();
        if desktop_lower.contains("kde") || desktop_lower.contains("plasma") {
            return Compositor::KWin;
        }
        if desktop_lower.contains("hyprland") {
            return Compositor::Hyprland;
        }
        if desktop_lower.contains("sway") {
            return Compositor::Wlroots;
        }
    }

    Compositor::Unknown
}

impl std::fmt::Display for Compositor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Compositor::KWin => write!(f, "KWin (KDE Plasma)"),
            Compositor::Hyprland => write!(f, "Hyprland"),
            Compositor::Wlroots => write!(f, "wlroots-based"),
            Compositor::Unknown => write!(f, "Unknown"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositor_display() {
        assert_eq!(format!("{}", Compositor::KWin), "KWin (KDE Plasma)");
        assert_eq!(format!("{}", Compositor::Hyprland), "Hyprland");
    }
}
