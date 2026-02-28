//! Cross-platform input injection using the `enigo` crate.
//!
//! Implements the `InputInjector` trait using enigo for keyboard and mouse
//! simulation on both Linux (X11/Wayland) and Windows.

use enigo::{Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use tracing::{debug, info};

use crate::input::{InputError, InputInjector};

/// Input injector backed by enigo (cross-platform).
pub struct EnigoInputInjector {
    enigo: Enigo,
    /// Screen width for absolute positioning
    screen_width: u32,
    /// Screen height for absolute positioning
    screen_height: u32,
}

impl EnigoInputInjector {
    /// Create a new enigo-based input injector.
    pub fn new() -> Result<Self, InputError> {
        let enigo = Enigo::new(&Settings::default())
            .map_err(|e| InputError::Protocol(format!("enigo init failed: {e}")))?;

        info!("Enigo input injector initialized");

        Ok(Self {
            enigo,
            screen_width: 1920,
            screen_height: 1080,
        })
    }

    /// Update screen dimensions.
    pub fn set_screen_size(&mut self, width: u32, height: u32) {
        self.screen_width = width;
        self.screen_height = height;
    }
}

/// Map a Linux evdev scancode to an enigo Key.
///
/// This maps common scancodes. For unmapped scancodes, we use raw keycodes.
fn scancode_to_enigo_key(scancode: u32) -> Option<enigo::Key> {
    use enigo::Key;

    match scancode {
        1 => Some(Key::Escape),
        14 => Some(Key::Backspace),
        15 => Some(Key::Tab),
        28 => Some(Key::Return),
        29 => Some(Key::Control), // Left Ctrl
        42 => Some(Key::Shift),   // Left Shift
        54 => Some(Key::Shift),   // Right Shift
        56 => Some(Key::Alt),     // Left Alt
        57 => Some(Key::Space),
        58 => Some(Key::CapsLock),
        // F1-F12
        59 => Some(Key::F1),
        60 => Some(Key::F2),
        61 => Some(Key::F3),
        62 => Some(Key::F4),
        63 => Some(Key::F5),
        64 => Some(Key::F6),
        65 => Some(Key::F7),
        66 => Some(Key::F8),
        67 => Some(Key::F9),
        68 => Some(Key::F10),
        87 => Some(Key::F11),
        88 => Some(Key::F12),
        // Arrow keys
        103 => Some(Key::UpArrow),
        105 => Some(Key::LeftArrow),
        106 => Some(Key::RightArrow),
        108 => Some(Key::DownArrow),
        // Navigation
        102 => Some(Key::Home),
        107 => Some(Key::End),
        104 => Some(Key::PageUp),
        109 => Some(Key::PageDown),
        110 => Some(Key::Home), // Insert - map to Home as fallback
        111 => Some(Key::Delete),
        // Modifier keys
        97 => Some(Key::Control), // Right Ctrl
        100 => Some(Key::Alt),    // Right Alt
        125 => Some(Key::Meta),   // Left Super/Win
        126 => Some(Key::Meta),   // Right Super/Win
        // Letter keys (a-z) - scancodes 16-25 (qwertyuiop), 30-38 (asdfghjkl), 44-50 (zxcvbnm)
        16 => Some(Key::Unicode('q')),
        17 => Some(Key::Unicode('w')),
        18 => Some(Key::Unicode('e')),
        19 => Some(Key::Unicode('r')),
        20 => Some(Key::Unicode('t')),
        21 => Some(Key::Unicode('y')),
        22 => Some(Key::Unicode('u')),
        23 => Some(Key::Unicode('i')),
        24 => Some(Key::Unicode('o')),
        25 => Some(Key::Unicode('p')),
        30 => Some(Key::Unicode('a')),
        31 => Some(Key::Unicode('s')),
        32 => Some(Key::Unicode('d')),
        33 => Some(Key::Unicode('f')),
        34 => Some(Key::Unicode('g')),
        35 => Some(Key::Unicode('h')),
        36 => Some(Key::Unicode('j')),
        37 => Some(Key::Unicode('k')),
        38 => Some(Key::Unicode('l')),
        44 => Some(Key::Unicode('z')),
        45 => Some(Key::Unicode('x')),
        46 => Some(Key::Unicode('c')),
        47 => Some(Key::Unicode('v')),
        48 => Some(Key::Unicode('b')),
        49 => Some(Key::Unicode('n')),
        50 => Some(Key::Unicode('m')),
        // Number keys
        2 => Some(Key::Unicode('1')),
        3 => Some(Key::Unicode('2')),
        4 => Some(Key::Unicode('3')),
        5 => Some(Key::Unicode('4')),
        6 => Some(Key::Unicode('5')),
        7 => Some(Key::Unicode('6')),
        8 => Some(Key::Unicode('7')),
        9 => Some(Key::Unicode('8')),
        10 => Some(Key::Unicode('9')),
        11 => Some(Key::Unicode('0')),
        // Punctuation
        12 => Some(Key::Unicode('-')),
        13 => Some(Key::Unicode('=')),
        26 => Some(Key::Unicode('[')),
        27 => Some(Key::Unicode(']')),
        39 => Some(Key::Unicode(';')),
        40 => Some(Key::Unicode('\'')),
        41 => Some(Key::Unicode('`')),
        43 => Some(Key::Unicode('\\')),
        51 => Some(Key::Unicode(',')),
        52 => Some(Key::Unicode('.')),
        53 => Some(Key::Unicode('/')),
        _ => {
            debug!(scancode, "Unmapped scancode");
            None
        }
    }
}

/// Map a Linux button code to an enigo Button.
fn linux_button_to_enigo(button: u32) -> Button {
    match button {
        0x110 => Button::Left,
        0x111 => Button::Right,
        0x112 => Button::Middle,
        0x113 => Button::Back,
        0x114 => Button::Forward,
        _ => Button::Left,
    }
}

impl InputInjector for EnigoInputInjector {
    fn inject_key(
        &mut self,
        scancode: u32,
        pressed: bool,
        _timestamp: u32,
    ) -> Result<(), InputError> {
        if let Some(key) = scancode_to_enigo_key(scancode) {
            let direction = if pressed {
                Direction::Press
            } else {
                Direction::Release
            };
            self.enigo
                .key(key, direction)
                .map_err(|e| InputError::Protocol(format!("key injection: {e}")))?;
        }
        Ok(())
    }

    fn inject_pointer_abs(
        &mut self,
        x: u32,
        y: u32,
        _extent_x: u32,
        _extent_y: u32,
        _timestamp: u32,
    ) -> Result<(), InputError> {
        self.enigo
            .move_mouse(x as i32, y as i32, Coordinate::Abs)
            .map_err(|e| InputError::Protocol(format!("mouse move: {e}")))?;
        Ok(())
    }

    fn inject_pointer_rel(&mut self, dx: f64, dy: f64, _timestamp: u32) -> Result<(), InputError> {
        self.enigo
            .move_mouse(dx as i32, dy as i32, Coordinate::Rel)
            .map_err(|e| InputError::Protocol(format!("mouse rel: {e}")))?;
        Ok(())
    }

    fn inject_button(
        &mut self,
        button: u32,
        pressed: bool,
        _timestamp: u32,
    ) -> Result<(), InputError> {
        let btn = linux_button_to_enigo(button);
        let direction = if pressed {
            Direction::Press
        } else {
            Direction::Release
        };
        self.enigo
            .button(btn, direction)
            .map_err(|e| InputError::Protocol(format!("button: {e}")))?;
        Ok(())
    }

    fn inject_scroll(&mut self, axis: u8, value: f64, _timestamp: u32) -> Result<(), InputError> {
        let length = value as i32;
        if axis == 0 {
            // Vertical scroll
            self.enigo
                .scroll(length, enigo::Axis::Vertical)
                .map_err(|e| InputError::Protocol(format!("scroll: {e}")))?;
        } else {
            // Horizontal scroll
            self.enigo
                .scroll(length, enigo::Axis::Horizontal)
                .map_err(|e| InputError::Protocol(format!("scroll: {e}")))?;
        }
        Ok(())
    }
}
