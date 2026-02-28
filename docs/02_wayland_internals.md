# Wayland Internals Deep Dive

## Screen Capture: xdg-desktop-portal Flow

### D-Bus Session Negotiation (Step by Step)

```
1. Client → org.freedesktop.portal.ScreenCast.CreateSession()
   Bus: org.freedesktop.portal.Desktop
   Path: /org/freedesktop/portal/desktop
   Returns: Request handle + Session object path

2. Client → SelectSources(session, {
     types: 1,           // MONITOR (1) | WINDOW (2)
     multiple: false,
     cursor_mode: 2,     // EMBEDDED (cursor baked into frame)
     persist_mode: 2,    // PERSIST_APPLICATION (restore token)
     restore_token: Option<String>,  // Skip dialog on reconnect
   })
   // User sees compositor permission dialog (first time only)

3. Client → Start(session, parent_window: "")
   Response contains:
   - streams: [(node_id: u32, {
       position: (i32, i32),
       size: (i32, i32),
       source_type: u32,
     })]
   - restore_token: String (save for future sessions)
```

### PipeWire Node Creation

After `Start()` returns `node_id`, connect PipeWire:

```rust
// Pseudocode for PipeWire stream setup
let core = pw::Core::connect(None)?;
let stream = pw::Stream::new(&core, "wlrd-capture", pw::Properties::new(&[
    ("media.class", "Video/Sink"),
    ("node.target", &node_id.to_string()),  // Connect to portal's source
]));

// Negotiate format
let params = [
    // Preferred: DMA-BUF NV12 (encoder native, zero conversion)
    spa_format_video_raw!(
        format: SPA_VIDEO_FORMAT_NV12,
        modifier: DRM_FORMAT_MOD_LINEAR,  // or query GPU supported mods
        size: SPA_RECTANGLE { width: 1920, height: 1080 },
        framerate: SPA_FRACTION { num: 60, den: 1 },
        data_type: SPA_DATA_DmaBuf,
    ),
    // Fallback: DMA-BUF BGRA (compositor native)
    spa_format_video_raw!(
        format: SPA_VIDEO_FORMAT_BGRA,
        data_type: SPA_DATA_DmaBuf,
    ),
    // Last resort: shared memory (requires GPU upload, ~2ms penalty)
    spa_format_video_raw!(
        format: SPA_VIDEO_FORMAT_BGRx,
        data_type: SPA_DATA_MemFd,
    ),
];
stream.connect(pw::Direction::Input, node_id, pw::StreamFlags::AUTOCONNECT, &params)?;
```

### Format Negotiation (`SPA_VIDEO_FORMAT`)

PipeWire negotiation uses SPA pod objects. The critical path:

```
Server offers: [NV12/DmaBuf, BGRA/DmaBuf, BGRx/MemFd]
Compositor responds with intersection of:
  - Formats it can produce
  - DMA-BUF modifiers its GPU supports
  - Resolution range it supports
Result: single agreed format + modifier + size + framerate
```

**Format preference order for minimum latency:**
1. `NV12 + DMA-BUF` — encoder native input, zero conversion, zero copy
2. `BGRA + DMA-BUF` — needs GPU CSC (Color Space Conversion), still zero CPU copy (~0.3ms)
3. `BGRx + MemFd` — requires `mmap()` + GPU upload, adds ~2-4ms

### Dynamic Resolution Changes

PipeWire signals resolution change via `param_changed` event with new `SPA_PARAM_Format`:

```rust
fn on_param_changed(&mut self, id: u32, param: &spa::Pod) {
    if id == SPA_PARAM_Format {
        let (new_w, new_h) = parse_video_size(param);
        // Must recreate encoder with new dimensions
        self.encoder.flush();  // Drain pending frames
        self.encoder = create_encoder(new_w, new_h, self.hw_device);
        // Reallocate DMA-BUF import surfaces
        self.surfaces = allocate_surfaces(new_w, new_h, 4); // 4-surface ring
        // Send resolution change event to client
        self.control_tx.send(ControlMsg::ResolutionChanged(new_w, new_h));
    }
}
```

### KWin vs Hyprland Implementation Differences

| Aspect | KWin (Plasma 6) | Hyprland |
|---|---|---|
| Portal implementation | `xdg-desktop-portal-kde` | `xdg-desktop-portal-hyprland` (xdph) |
| Capture backend | Direct PipeWire integration via `KWin::ScreencastManager` | `hyprland-toplevel-export-v1` + PipeWire bridge |
| DMA-BUF support | Full: `linux-dmabuf-v1` with modifier negotiation | Full: `wlr-export-dmabuf-unstable-v1` + portal bridge |
| Cursor handling | `EMBEDDED` mode composites cursor into frame buffer | `EMBEDDED` mode supported; separate cursor plane also available |
| Multi-monitor | `SelectSources` can target specific `wl_output` by output name | Same, but uses Hyprland-specific monitor naming |
| Window capture | Full support via `source_type: WINDOW` | Supported via toplevel-export protocol |
| HDR metadata | KWin 6.1+: `xx-color-management-v4` support | Experimental: depends on wlroots patches |
| Performance | Slightly higher overhead (Qt event loop) | Very low overhead (direct wlroots integration) |
| Permission model | KDE Plasma portal shows system dialog | xdph shows minimal consent dialog |
| PipeWire buffer count | Typically 4 buffers in pool | Configurable, default 4 |
| Modifier negotiation | Full GBM modifier list from GPU driver | Same, via `gbm_bo_create_with_modifiers` |

**Critical difference**: KWin renders to its own compositing buffer and copies to PipeWire source. Hyprland with `wlr-export-dmabuf-unstable-v1` can export the compositor's own buffer directly — potentially one fewer GPU copy.

---

## Input Injection Under Wayland Security Model

### Virtual Keyboard Protocol

```
Interface: zwp_virtual_keyboard_manager_v1
  → get_virtual_keyboard(seat) → zwp_virtual_keyboard_v1

Operations:
  keymap(format, fd, size)      // Send XKB keymap
  key(time, key, state)         // state: 0=released, 1=pressed
  modifiers(mods_depressed, mods_latched, mods_locked, group)
```

**How to obtain the protocol:**
The compositor must explicitly support `zwp_virtual_keyboard_manager_v1`. Both KWin and Hyprland support it. The `wl_registry` global listener binds it:

```rust
fn handle_global(registry: &wl_registry::WlRegistry, name: u32, interface: &str, version: u32) {
    match interface {
        "zwp_virtual_keyboard_manager_v1" => {
            let vk_mgr = registry.bind::<ZwpVirtualKeyboardManagerV1>(name, 1);
            let vk = vk_mgr.create_virtual_keyboard(&seat);
            // Send XKB keymap first (required before any key events)
            let keymap_str = include_str!("us.xkb");
            let fd = memfd_create("keymap", MFD_CLOEXEC);
            write(fd, keymap_str.as_bytes());
            vk.keymap(WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1, fd, keymap_str.len());
        }
        _ => {}
    }
}
```

### Virtual Pointer Protocol

```
Interface: zwlr_virtual_pointer_manager_v1
  → create_virtual_pointer(seat, output) → zwlr_virtual_pointer_v1

Operations:
  motion(utime, dx, dy)                    // Relative motion
  motion_absolute(utime, x, y, extent_x, extent_y)  // Absolute coords
  button(utime, button, state)             // BTN_LEFT=0x110, etc.
  axis(utime, axis, value)                 // Scroll
  frame()                                  // Commit event batch
```

### Focus and Seat Handling

Key constraint: Wayland does not allow arbitrary focus stealing. The virtual input protocols bypass this because:
1. The compositor treats virtual devices as real hardware input devices
2. Virtual keyboard/pointer events go through the compositor's normal input processing
3. Focus follows the virtual pointer just like a real mouse

**Preventing injection denial:**
- The portal session must remain active — if the user revokes permission, the PipeWire stream closes AND virtual input is denied
- Solution: detect stream closure and trigger re-authorization via portal
- KWin: virtual input works as long as the application has compositor trust (established via portal session)
- Hyprland: `zwlr_virtual_pointer` is available to any Wayland client without additional permission

### Multi-Monitor Coordinate Transforms

```rust
fn translate_coordinates(
    client_x: f64, client_y: f64,          // Client window coords [0..client_w, 0..client_h]
    client_w: u32, client_h: u32,          // Client window size
    monitors: &[MonitorInfo],               // Server monitor layout
    target_monitor: usize,
) -> (f64, f64) {
    let mon = &monitors[target_monitor];
    // Scale from client coordinates to server coordinates
    let server_x = mon.x as f64 + (client_x / client_w as f64) * mon.width as f64;
    let server_y = mon.y as f64 + (client_y / client_h as f64) * mon.height as f64;
    // For virtual_pointer motion_absolute: extent = total compositor space
    // x, y are absolute in compositor coordinate space
    (server_x, server_y)
}

// HiDPI: server monitors report scale factor
// If monitor has scale=2, logical size is physical/2
// Virtual pointer operates in logical coordinates
fn apply_scale(x: f64, y: f64, scale: f64) -> (f64, f64) {
    (x / scale, y / scale)  // Convert to logical
}
```

### Relative Pointer Mode

For FPS games / locked cursor scenarios:
```rust
// Use motion() instead of motion_absolute()
// Client captures mouse via SetCapture (Win32) or pointer lock (Wayland)
// Send raw deltas:
virtual_pointer.motion(timestamp_usec, dx, dy);
virtual_pointer.frame();
```

The server's virtual pointer moves the compositor cursor by `(dx, dy)` — if the remote application has pointer lock (`zwp_pointer_constraints_v1`), the compositor correctly delivers relative motion to it.
