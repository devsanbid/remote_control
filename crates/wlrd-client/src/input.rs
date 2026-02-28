//! Local input capture and conversion to protocol InputEvents.
//!
//! Converts winit keyboard/mouse events into wlrd protocol InputEvent messages
//! for transmission to the server.

use wlrd_protocol::InputEvent;

/// Captures local input and converts to protocol events.
pub struct InputCapture {
    /// Monotonically increasing input sequence number
    seq: u32,

    /// Client window width (for coordinate normalization)
    client_width: u16,

    /// Client window height
    client_height: u16,

    /// Target monitor index on the server
    monitor_idx: u8,
}

impl InputCapture {
    pub fn new(client_width: u16, client_height: u16) -> Self {
        Self {
            seq: 0,
            client_width,
            client_height,
            monitor_idx: 0,
        }
    }

    /// Update window dimensions (call on resize).
    pub fn set_window_size(&mut self, width: u16, height: u16) {
        self.client_width = width;
        self.client_height = height;
    }

    /// Set the target monitor on the server.
    pub fn set_monitor(&mut self, idx: u8) {
        self.monitor_idx = idx;
    }

    /// Convert a key press to InputEvent.
    pub fn key_down(&mut self, scancode: u32, timestamp: u64) -> InputEvent {
        let seq = self.next_seq();
        InputEvent::key_down(seq, timestamp, scancode)
    }

    /// Convert a key release to InputEvent.
    pub fn key_up(&mut self, scancode: u32, timestamp: u64) -> InputEvent {
        let seq = self.next_seq();
        InputEvent::key_up(seq, timestamp, scancode)
    }

    /// Convert an absolute cursor position to InputEvent.
    pub fn mouse_move_abs(&mut self, x: f64, y: f64, timestamp: u64) -> InputEvent {
        let seq = self.next_seq();
        InputEvent::mouse_move_abs(
            seq,
            timestamp,
            x as u32,
            y as u32,
            self.client_width,
            self.client_height,
            self.monitor_idx,
        )
    }

    /// Convert relative mouse motion to InputEvent.
    pub fn mouse_move_rel(&mut self, dx: f64, dy: f64, timestamp: u64) -> InputEvent {
        let seq = self.next_seq();
        InputEvent::mouse_move_rel(seq, timestamp, dx as i32, dy as i32)
    }

    /// Convert a mouse button event to InputEvent.
    /// `button`: Linux button code (0x110 = BTN_LEFT, 0x111 = BTN_RIGHT, 0x112 = BTN_MIDDLE)
    pub fn mouse_button(&mut self, button: u32, pressed: bool, timestamp: u64) -> InputEvent {
        let seq = self.next_seq();
        InputEvent::mouse_button(seq, timestamp, button, pressed)
    }

    /// Convert a scroll event to InputEvent.
    /// `axis`: 0 = vertical, 1 = horizontal
    pub fn scroll(&mut self, axis: u8, value: f64, timestamp: u64) -> InputEvent {
        let seq = self.next_seq();
        InputEvent::scroll(seq, timestamp, axis, value as i32)
    }

    fn next_seq(&mut self) -> u32 {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        seq
    }
}

/// Map winit mouse button to Linux button code.
pub fn winit_button_to_linux(button: winit::event::MouseButton) -> u32 {
    match button {
        winit::event::MouseButton::Left => 0x110,     // BTN_LEFT
        winit::event::MouseButton::Right => 0x111,    // BTN_RIGHT
        winit::event::MouseButton::Middle => 0x112,   // BTN_MIDDLE
        winit::event::MouseButton::Back => 0x113,     // BTN_SIDE
        winit::event::MouseButton::Forward => 0x114,  // BTN_EXTRA
        winit::event::MouseButton::Other(code) => 0x110 + code as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_capture_sequence() {
        let mut capture = InputCapture::new(1920, 1080);
        let ev1 = capture.key_down(30, 1000);
        let ev2 = capture.key_up(30, 2000);
        assert_eq!(ev1.input_seq, 0);
        assert_eq!(ev2.input_seq, 1);
    }

    #[test]
    fn button_mapping() {
        assert_eq!(winit_button_to_linux(winit::event::MouseButton::Left), 0x110);
        assert_eq!(winit_button_to_linux(winit::event::MouseButton::Right), 0x111);
        assert_eq!(winit_button_to_linux(winit::event::MouseButton::Middle), 0x112);
    }
}
