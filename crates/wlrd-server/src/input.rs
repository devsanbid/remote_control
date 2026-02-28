//! Input injection via Wayland virtual keyboard and pointer protocols.
//!
//! Uses:
//! - `zwp_virtual_keyboard_manager_v1` for keyboard events
//! - `zwlr_virtual_pointer_manager_v1` for pointer events

use tracing::debug;
use wlrd_protocol::InputEvent;
use wlrd_protocol::InputEventType;

/// Monitor information for coordinate transforms.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    /// X position in compositor coordinate space
    pub x: i32,
    /// Y position in compositor coordinate space
    pub y: i32,
    /// Width in logical pixels
    pub width: u32,
    /// Height in logical pixels
    pub height: u32,
    /// Scale factor (1 for 96dpi, 2 for HiDPI)
    pub scale: f64,
    /// Monitor name (e.g., "eDP-1")
    pub name: String,
}

/// Trait for input injection implementations.
pub trait InputInjector: Send {
    /// Inject a keyboard key event.
    fn inject_key(
        &mut self,
        scancode: u32,
        pressed: bool,
        timestamp: u32,
    ) -> Result<(), InputError>;

    /// Inject an absolute pointer motion.
    fn inject_pointer_abs(
        &mut self,
        x: u32,
        y: u32,
        extent_x: u32,
        extent_y: u32,
        timestamp: u32,
    ) -> Result<(), InputError>;

    /// Inject a relative pointer motion.
    fn inject_pointer_rel(&mut self, dx: f64, dy: f64, timestamp: u32) -> Result<(), InputError>;

    /// Inject a mouse button event.
    fn inject_button(
        &mut self,
        button: u32,
        pressed: bool,
        timestamp: u32,
    ) -> Result<(), InputError>;

    /// Inject a scroll event.
    fn inject_scroll(&mut self, axis: u8, value: f64, timestamp: u32) -> Result<(), InputError>;
}

/// Input injection errors.
#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("Wayland protocol error: {0}")]
    Protocol(String),

    #[error("virtual keyboard not available")]
    NoVirtualKeyboard,

    #[error("virtual pointer not available")]
    NoVirtualPointer,

    #[error("no monitors detected")]
    NoMonitors,
}

/// Handle an input event from the network, dispatching to the appropriate injector method.
pub fn handle_input_event(
    event: &InputEvent,
    injector: &mut dyn InputInjector,
    monitors: &[MonitorInfo],
) -> Result<(), InputError> {
    let ts = (event.timestamp & 0xFFFF_FFFF) as u32;

    match event.event_type {
        InputEventType::KeyDown => {
            let scancode = event.scancode();
            debug!(scancode, "Key down");
            injector.inject_key(scancode, true, ts)?;
        }
        InputEventType::KeyUp => {
            let scancode = event.scancode();
            debug!(scancode, "Key up");
            injector.inject_key(scancode, false, ts)?;
        }
        InputEventType::MouseMoveAbs => {
            let data = &event.event_data;
            let x = u32::from_le_bytes(data[0..4].try_into().unwrap());
            let y = u32::from_le_bytes(data[4..8].try_into().unwrap());
            let client_w = u16::from_le_bytes(data[8..10].try_into().unwrap());
            let client_h = u16::from_le_bytes(data[10..12].try_into().unwrap());
            let monitor_idx = data[12] as usize;

            let (server_x, server_y, extent_x, extent_y) =
                translate_coordinates(x, y, client_w, client_h, monitors, monitor_idx);

            injector.inject_pointer_abs(server_x, server_y, extent_x, extent_y, ts)?;
        }
        InputEventType::MouseMoveRel => {
            let data = &event.event_data;
            let dx = i32::from_le_bytes(data[0..4].try_into().unwrap());
            let dy = i32::from_le_bytes(data[4..8].try_into().unwrap());
            injector.inject_pointer_rel(dx as f64, dy as f64, ts)?;
        }
        InputEventType::MouseButton => {
            let data = &event.event_data;
            let button = u32::from_le_bytes(data[0..4].try_into().unwrap());
            let pressed = data[4] != 0;
            debug!(button, pressed, "Mouse button");
            injector.inject_button(button, pressed, ts)?;
        }
        InputEventType::Scroll => {
            let data = &event.event_data;
            let axis = data[0];
            let value = i32::from_le_bytes(data[1..5].try_into().unwrap());
            injector.inject_scroll(axis, value as f64, ts)?;
        }
    }

    Ok(())
}

/// Translate client coordinates to compositor coordinate space.
fn translate_coordinates(
    client_x: u32,
    client_y: u32,
    client_w: u16,
    client_h: u16,
    monitors: &[MonitorInfo],
    monitor_idx: usize,
) -> (u32, u32, u32, u32) {
    let monitor_idx = monitor_idx.min(monitors.len().saturating_sub(1));

    if monitors.is_empty() {
        // Fallback: assume single 1920x1080 monitor
        return (client_x, client_y, 1920, 1080);
    }

    let mon = &monitors[monitor_idx];

    // Scale from client coordinates to server monitor coordinates
    let server_x =
        mon.x as f64 + (client_x as f64 / client_w.max(1) as f64) * (mon.width as f64 / mon.scale);
    let server_y =
        mon.y as f64 + (client_y as f64 / client_h.max(1) as f64) * (mon.height as f64 / mon.scale);

    // Compute total compositor extent
    let extent_x = monitors
        .iter()
        .map(|m| (m.x + m.width as i32) as u32)
        .max()
        .unwrap_or(1920);
    let extent_y = monitors
        .iter()
        .map(|m| (m.y + m.height as i32) as u32)
        .max()
        .unwrap_or(1080);

    (server_x as u32, server_y as u32, extent_x, extent_y)
}

// ---------------------------------------------------------------------------
// Stub input injector (for testing without Wayland)
// ---------------------------------------------------------------------------

/// Stub injector that logs events without sending to Wayland.
pub struct StubInputInjector;

impl InputInjector for StubInputInjector {
    fn inject_key(&mut self, scancode: u32, pressed: bool, _ts: u32) -> Result<(), InputError> {
        debug!(scancode, pressed, "STUB: inject_key");
        Ok(())
    }

    fn inject_pointer_abs(
        &mut self,
        x: u32,
        y: u32,
        _ex: u32,
        _ey: u32,
        _ts: u32,
    ) -> Result<(), InputError> {
        debug!(x, y, "STUB: inject_pointer_abs");
        Ok(())
    }

    fn inject_pointer_rel(&mut self, dx: f64, dy: f64, _ts: u32) -> Result<(), InputError> {
        debug!(dx, dy, "STUB: inject_pointer_rel");
        Ok(())
    }

    fn inject_button(&mut self, button: u32, pressed: bool, _ts: u32) -> Result<(), InputError> {
        debug!(button, pressed, "STUB: inject_button");
        Ok(())
    }

    fn inject_scroll(&mut self, axis: u8, value: f64, _ts: u32) -> Result<(), InputError> {
        debug!(axis, value, "STUB: inject_scroll");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinate_translation_single_monitor() {
        let monitors = vec![MonitorInfo {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.0,
            name: "eDP-1".into(),
        }];

        // Center of client window maps to center of monitor
        let (x, y, ex, ey) = translate_coordinates(960, 540, 1920, 1080, &monitors, 0);
        assert_eq!(x, 960);
        assert_eq!(y, 540);
        assert_eq!(ex, 1920);
        assert_eq!(ey, 1080);
    }

    #[test]
    fn coordinate_translation_hidpi() {
        let monitors = vec![MonitorInfo {
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
            scale: 2.0,
            name: "eDP-1".into(),
        }];

        // HiDPI: logical size is 1920x1080, physical is 3840x2160
        let (x, y, _, _) = translate_coordinates(960, 540, 1920, 1080, &monitors, 0);
        // With scale=2.0, full width maps to 3840/2=1920 logical
        assert_eq!(x, 960);
        assert_eq!(y, 540);
    }

    #[test]
    fn coordinate_translation_multi_monitor() {
        let monitors = vec![
            MonitorInfo {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                scale: 1.0,
                name: "HDMI-1".into(),
            },
            MonitorInfo {
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
                scale: 1.0,
                name: "DP-1".into(),
            },
        ];

        // Pointing at center of second monitor
        let (x, y, ex, ey) = translate_coordinates(1280, 720, 2560, 1440, &monitors, 1);
        assert_eq!(x, 1920 + 1280);
        assert_eq!(y, 720);
        assert_eq!(ex, 1920 + 2560);
        assert_eq!(ey, 1440);
    }
}
