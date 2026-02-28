# Pseudocode, Competitive Analysis & Risk Assessment

---

## 1. Core Pipeline Pseudocode

### DMA-BUF Capture Loop

```rust
/// Runs on PipeWire's real-time thread (SCHED_FIFO)
fn pipewire_process_callback(stream: &pw::Stream, state: &Arc<CaptureState>) {
    // 1. Dequeue buffer from PipeWire
    let buffer = match stream.dequeue_buffer() {
        Some(b) => b,
        None => return,  // No buffer available, skip
    };

    let spa_buf = buffer.buffer();
    let data = &spa_buf.datas()[0];

    // 2. Check if DMA-BUF
    if data.type_() != SPA_DATA_DmaBuf {
        // Fallback: memfd path (slower)
        handle_memfd_buffer(data, state);
        buffer.queue();  // Return buffer to PipeWire
        return;
    }

    // 3. Extract DMA-BUF fd (borrow — PipeWire owns it)
    let dmabuf_fd = data.fd();
    let chunk = data.chunk();
    let stride = chunk.stride;
    let offset = chunk.offset;

    // 4. Dup fd for ownership transfer to encoder thread
    let owned_fd = unsafe { libc::dup(dmabuf_fd) };

    // 5. Get capture timestamp from SPA metadata
    let timestamp = match spa_buf.metas().find(SPA_META_Header) {
        Some(header) => header.pts,  // PipeWire presentation timestamp
        None => clock_gettime(CLOCK_MONOTONIC),
    };

    // 6. Send to encoder thread (bounded channel, cap=2)
    //    If channel full, drop oldest frame (try_send)
    let frame = CapturedFrame {
        fd: OwnedFd::from_raw_fd(owned_fd),
        width: state.format.width,
        height: state.format.height,
        stride: stride as u32,
        offset: offset as u32,
        modifier: state.format.modifier,
        format: state.format.drm_format,
        timestamp,
        seq: state.frame_counter.fetch_add(1, Ordering::Relaxed),
    };

    match state.frame_tx.try_send(frame) {
        Ok(()) => {},
        Err(TrySendError::Full(dropped)) => {
            // Close the old fd, it won't be encoded
            drop(dropped);
            state.stats.frames_dropped.fetch_add(1, Ordering::Relaxed);
            // Send new frame
            let _ = state.frame_tx.try_send(frame);
        }
        Err(TrySendError::Disconnected(_)) => {
            // Encoder thread crashed, log and exit
            eprintln!("Encoder channel disconnected");
        }
    }

    // 7. Return buffer to PipeWire (CRITICAL: must happen before callback returns)
    buffer.queue();
}
```

### Encoding Pipeline

```rust
/// Runs on dedicated encoder thread (SCHED_FIFO)
fn encoder_loop(
    frame_rx: crossbeam::Receiver<CapturedFrame>,
    packet_tx: tokio::sync::mpsc::UnboundedSender<EncodedPacket>,
    hw_device: &AVBufferRef,  // VAAPI or CUDA device
) {
    // 1. Initialize encoder
    let codec = avcodec_find_encoder_by_name("h264_vaapi");
    let ctx = avcodec_alloc_context3(codec);
    configure_low_latency(ctx);  // See encoder config in doc 03
    ctx.hw_device_ctx = av_buffer_ref(hw_device);
    ctx.hw_frames_ctx = create_hw_frames_ctx(hw_device, 1920, 1080, AV_PIX_FMT_VAAPI);
    avcodec_open2(ctx, codec, null_mut());

    // 2. Pre-allocate AVFrame for DMA-BUF import
    let frame = av_frame_alloc();
    frame.format = AV_PIX_FMT_VAAPI;
    frame.width = 1920;
    frame.height = 1080;

    // 3. Main encode loop
    loop {
        let captured = match frame_rx.recv() {
            Ok(f) => f,
            Err(_) => break,  // Channel closed, shutdown
        };

        // 4. Import DMA-BUF into VAAPI surface
        //    This is a kernel ioctl, NOT a data copy
        let va_surface = import_dmabuf_to_va_surface(
            hw_device,
            captured.fd.as_raw_fd(),
            captured.width, captured.height,
            captured.stride, captured.offset,
            captured.format, captured.modifier,
        );

        // 5. Wrap VASurface in AVFrame
        frame.data[3] = va_surface as *mut u8;  // VAAPI convention
        frame.pts = captured.seq as i64;

        // 6. Send frame to encoder
        avcodec_send_frame(ctx, frame);

        // 7. Receive encoded packets (may be 0 or 1)
        let mut pkt = av_packet_alloc();
        while avcodec_receive_packet(ctx, pkt) == 0 {
            let encoded = EncodedPacket {
                data: copy_av_packet_data(pkt),  // ~30KB for 1080p P-frame
                frame_seq: captured.seq,
                capture_timestamp: captured.timestamp,
                is_keyframe: (pkt.flags & AV_PKT_FLAG_KEY) != 0,
            };
            let _ = packet_tx.send(encoded);
            av_packet_unref(pkt);
        }

        // 8. Cleanup — drop CapturedFrame closes the DMA-BUF fd
        //    VASurface can still reference the GPU memory via kernel refcount
        drop(captured);
    }
}
```

### Network Send Loop

```rust
/// Runs as tokio task on async runtime
async fn network_send_loop(
    mut packet_rx: tokio::sync::mpsc::UnboundedReceiver<EncodedPacket>,
    quic_connection: quinn::Connection,
) {
    // Open unidirectional stream for video
    let mut video_stream = quic_connection.open_uni().await.unwrap();

    while let Some(packet) = packet_rx.recv().await {
        // 1. Construct frame message header (25 bytes)
        let header = VideoFrameHeader {
            magic: 0x5652,
            msg_type: 0x01,
            frame_seq: packet.frame_seq,
            capture_ts: packet.capture_timestamp,
            flags: if packet.is_keyframe { 0x01 } else { 0x00 },
            width: 1920,
            height: 1080,
            codec: 0x01,  // H.264
            payload_len: packet.data.len() as u32,
        };

        // 2. Write header + payload to QUIC stream
        //    QUIC handles encryption (ChaCha20-Poly1305), packetization (MTU), and congestion
        video_stream.write_all(&header.to_bytes()).await.unwrap();
        video_stream.write_all(packet.as_bytes()).await.unwrap();

        // 3. For real-time, we do NOT call flush() per frame —
        //    quinn's BBR sends as fast as congestion window allows
    }
}
```

### Input Injection Handler

```rust
/// Runs on Wayland event loop thread
fn handle_input_event(
    event: InputEvent,
    vk: &ZwpVirtualKeyboardV1,
    vp: &ZwlrVirtualPointerV1,
    monitors: &[MonitorInfo],
) {
    let timestamp = event.timestamp; // microseconds

    match event.event_type {
        InputEventType::KeyDown { scancode } => {
            vk.key(timestamp as u32, scancode, WL_KEYBOARD_KEY_STATE_PRESSED);
        }
        InputEventType::KeyUp { scancode } => {
            vk.key(timestamp as u32, scancode, WL_KEYBOARD_KEY_STATE_RELEASED);
        }
        InputEventType::MouseMoveAbs { x, y, client_w, client_h, monitor_idx } => {
            let mon = &monitors[monitor_idx as usize];
            // Transform client coords → compositor coords
            let server_x = mon.x + (x as f64 / client_w as f64 * mon.width as f64) as i32;
            let server_y = mon.y + (y as f64 / client_h as f64 * mon.height as f64) as i32;
            let extent_x = monitors.iter().map(|m| m.x + m.width as i32).max().unwrap() as u32;
            let extent_y = monitors.iter().map(|m| m.y + m.height as i32).max().unwrap() as u32;
            vp.motion_absolute(timestamp as u32, server_x as u32, server_y as u32, extent_x, extent_y);
            vp.frame();  // Commit event
        }
        InputEventType::MouseMoveRel { dx, dy } => {
            vp.motion(timestamp as u32, dx, dy);
            vp.frame();
        }
        InputEventType::MouseButton { button, pressed } => {
            let state = if pressed { WL_POINTER_BUTTON_STATE_PRESSED } else { WL_POINTER_BUTTON_STATE_RELEASED };
            vp.button(timestamp as u32, button, state);
            vp.frame();
        }
        InputEventType::Scroll { axis, value } => {
            vp.axis(timestamp as u32, axis, value.into());
            vp.frame();
        }
    }
}
```

---

## 2. Competitive Analysis

### RustDesk

| Aspect | Assessment |
|---|---|
| Architecture | Client-server with relay, written in Rust + Flutter |
| Wayland capture | Uses `pipewire` via `scrap` crate — basic implementation |
| Why it struggles on Wayland | 1) Falls back to X11 `xcb_shm_get_image` when PipeWire unavailable; 2) No DMA-BUF — copies frames through shared memory (MemFd path); 3) Portal integration is late addition, not first-class; 4) No hardware encoding on Linux server (uses libvpx software encode → 20-40ms encode time for 1080p) |
| Encoding | VP8/VP9 software, no VAAPI/NVENC path on Linux |
| Network | Custom TCP+UDP with basic reliability |
| Latency | 50-150ms typical (software encode + no zero-copy) |
| Security | RSA-2048 key exchange, AES-256 transport |

### Sunshine + Moonlight

| Aspect | Assessment |
|---|---|
| Architecture | Sunshine (server, C++) + Moonlight (client, C/Java/Swift) |
| Wayland capture | **Best existing**: Full PipeWire + DMA-BUF support via `wlr-export-dmabuf` and portal |
| Why it works better | 1) FFmpeg with VAAPI/NVENC hardware encode; 2) DMA-BUF import in capture pipeline; 3) GameStream protocol is low-latency by design |
| Encoding | H.264/H.265 with VAAPI, NVENC, AMF — full hardware path |
| Network | GameStream protocol (proprietary) → custom RTP-like over UDP |
| Latency | 15-40ms typical on LAN with NVENC |
| Weakness | 1) Tied to GameStream protocol (NVIDIA heritage); 2) Not designed for desktop productivity (game streaming focus); 3) KWin Wayland capture still has edge cases; 4) No Noise Protocol — uses HTTPS for pairing, SRTP for stream |

### Parsec

| Aspect | Assessment |
|---|---|
| Architecture | Proprietary, closed-source, C++ |
| Why lowest latency | 1) **Custom ASIC-aware encoder pipeline** — talks directly to NVENC SDK, not through FFmpeg; 2) **Proprietary BUD protocol** — optimized for interactive streaming, not video conferencing; 3) **Predictive input** — client sends input events speculatively, server applies them to next frame; 4) **Client-side frame interpolation** — generates intermediate frames during network hiccups; 5) **Direct D3D11 capture** — DXGI Desktop Duplication with zero-copy to NVENC on Windows server |
| Encoding | NVENC direct API, H.265 Main 10, tuned CBR with custom rate control |
| Network | BUD (proprietary UDP protocol with selective ACK, FEC, custom congestion) |
| Latency | 5-15ms LAN (Windows server + NVENC) |
| Weakness | 1) Windows server only (no Linux server); 2) Proprietary/closed; 3) Requires Parsec account/cloud; 4) No Wayland support at all |

### Where `wlrd` Fits

```
                  Latency ──────────────────────────►
              5ms      15ms      30ms      50ms     100ms

  Parsec      ████
  Sunshine         ████████
  wlrd (target)      ████████
  RustDesk                              ██████████████
```

`wlrd` targets Sunshine-class latency with Wayland-first architecture, Rust memory safety, and proper security (Noise Protocol). Key advantage over Sunshine: purpose-built for desktop remoting (not game streaming), Rust ownership model prevents buffer lifecycle bugs that plague C++ FFI code.

---

## 3. Risk Analysis

### High Risk

| Risk | Impact | Mitigation |
|---|---|---|
| **Wayland protocol instability** | `wlr-export-dmabuf-unstable-v1` may be removed or changed; KWin periodically breaks portal APIs between major versions | Always use stable `xdg-desktop-portal` D-Bus interface as primary path; direct compositor protocols as optimization only; version-gate compositor-specific code |
| **PipeWire DMA-BUF modifier mismatch** | GPU driver may not support modifier that compositor uses → silent fallback to MemFd (+4ms) | Query `gbm_bo_get_modifier()` at startup; log warning when falling back; maintain fast MemFd path |
| **FFmpeg API breakage** | `ffmpeg-sys-next` tracks FFmpeg HEAD; API changes break builds | Pin to FFmpeg 7.x; vendor FFmpeg source in Nix flake; test CI against FFmpeg 6.x and 7.x |

### Medium Risk

| Risk | Impact | Mitigation |
|---|---|---|
| **VAAPI driver bugs** | Intel iGPU drivers have known issues with certain DMA-BUF modifiers and NV12 encode | Test matrix: Intel Gen12+, AMD RDNA2+, NVIDIA 535+; maintain per-driver quirk table |
| **Compositor permission revocation** | User accidentally denies portal permission → all capture stops | Monitor PipeWire stream state; auto-trigger re-authorization dialog; cache restore token |
| **QUIC performance under load** | `quinn` may not saturate Gigabit LAN due to async overhead | Benchmark QUIC vs raw UDP; maintain raw UDP+FEC fallback for ultra-low-latency mode |
| **Windows Defender false positive** | Unsigned exe with UDP traffic + keyboard injection → flagged as RAT | Get EV code signing certificate; submit to Microsoft for SmartScreen reputation |

### Low Risk

| Risk | Impact | Mitigation |
|---|---|---|
| **HDR breakage** | Color management protocols still under development | Implement SDR path first; HDR as opt-in feature behind flag |
| **Multi-GPU systems** | DMA-BUF fd from one GPU cannot be imported by encoder on another GPU | Detect multi-GPU via DRM; ensure capture and encode use same `renderD128` node |
| **Tokio runtime latency** | Tokio's work-stealing scheduler adds ~1-5μs task wake latency | Real-time threads for capture/encode; tokio only for I/O; pin tokio threads to specific cores |
