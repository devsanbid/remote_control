# Ultra-Low Latency Optimization & Transport Protocol Engineering

---

## 1. Encoder Configuration for Minimum Latency

### H.264 VAAPI (Intel/AMD) — `h264_vaapi`

```c
// AVCodecContext configuration via ffmpeg-sys
codec_ctx.codec_id    = AV_CODEC_ID_H264;
codec_ctx.width       = 1920;
codec_ctx.height      = 1080;
codec_ctx.time_base   = (AVRational){1, 60};
codec_ctx.framerate   = (AVRational){60, 1};
codec_ctx.gop_size    = 0;          // Infinite GOP — no periodic IDR (use intra refresh)
codec_ctx.max_b_frames = 0;         // CRITICAL: B-frames add ≥1 frame latency
codec_ctx.pix_fmt     = AV_PIX_FMT_VAAPI;
codec_ctx.bit_rate    = 15_000_000; // 15 Mbps for 1080p60

// VAAPI-specific options
av_opt_set(codec_ctx.priv_data, "rc_mode", "CBR", 0);     // Constant bitrate
av_opt_set(codec_ctx.priv_data, "quality", "1", 0);       // Speed preset (1=fastest)
av_opt_set_int(codec_ctx.priv_data, "idr_interval", 0, 0); // No periodic IDR
av_opt_set_int(codec_ctx.priv_data, "async_depth", 1, 0);  // No pipeline depth
```

### H.264 NVENC (NVIDIA) — `h264_nvenc`

```c
av_opt_set(priv, "preset", "p1", 0);        // Fastest preset
av_opt_set(priv, "tune", "ull", 0);         // Ultra-low latency tune
av_opt_set(priv, "rc", "cbr", 0);           // CBR
av_opt_set(priv, "delay", "0", 0);          // Zero frame delay
av_opt_set(priv, "zerolatency", "1", 0);    // No reordering
av_opt_set_int(priv, "g", 300, 0);          // Keyframe every 5s
av_opt_set_int(priv, "bf", 0, 0);           // No B-frames
av_opt_set(priv, "forced-idr", "1", 0);     // Allow forced IDR on demand
```

### Intra Refresh (Replaces Periodic IDR)

IDR frames are 5-10x larger than P-frames → network spike → jitter. Instead, use **cyclic intra refresh**:

```
Frame 0: [IIII PPPP PPPP PPPP]  ← Intra macroblocks sweep left-to-right
Frame 1: [PPPP IIII PPPP PPPP]
Frame 2: [PPPP PPPP IIII PPPP]
Frame 3: [PPPP PPPP PPPP IIII]  ← Full refresh complete over 4 frames
Frame 4: [IIII PPPP PPPP PPPP]  ← Cycle repeats
```

Every frame is roughly the same size. Error recovery takes 4 frames (~67ms at 60fps) instead of waiting for next IDR.

```c
// NVENC intra refresh
av_opt_set_int(priv, "intra-refresh", 1, 0);
av_opt_set_int(priv, "intra-refresh-period", 120, 0);  // Refresh cycle = 2 seconds
```

---

## 2. Frame Pacing Strategy

### Server-Side Frame Pacing

```
Capture timestamp (T0) ──► Encode start ──► Encode end (T1)
                                              │
                                              ▼
                                         Network send
                                              │
                              T_encode = T1 - T0 (track moving average)
```

**Adaptive frame dropping:**
```rust
fn should_drop_frame(&self, capture_time: Instant) -> bool {
    let since_last_encode = capture_time - self.last_encode_start;
    let frame_budget = Duration::from_micros(1_000_000 / self.target_fps);

    // If encoder is still busy with previous frame, drop this one
    if self.encoder_busy.load(Ordering::Relaxed) {
        self.stats.frames_dropped += 1;
        return true;
    }

    // If frame arrived too early (compositor ahead of encoder), drop
    if since_last_encode < frame_budget * 80 / 100 {
        return true; // Don't waste encode cycles on duplicate-ish content
    }

    false
}
```

### Client-Side Jitter Buffer

```
Target: 0-1 frame jitter buffer for LAN (< 1ms jitter)
        1-2 frame jitter buffer for WAN (10-50ms jitter)

Algorithm:
  - Track inter-arrival time of decoded frames
  - Compute jitter = stddev(inter_arrival_time)
  - If jitter < 2ms: present immediately (zero buffer)
  - If jitter > 2ms: buffer = ceil(jitter / frame_period) frames
  - Max buffer = 3 frames (50ms at 60fps) — beyond this, drop
```

### VSync Alignment

Client presentation strategy:
```
Option A: MAILBOX present mode (Vulkan VK_PRESENT_MODE_MAILBOX_KHR)
  - Always present latest decoded frame
  - If decode finishes mid-VSync, frame waits for next VSync
  - Adds up to 1 frame latency but prevents tearing

Option B: IMMEDIATE present mode (VK_PRESENT_MODE_IMMEDIATE_KHR)
  - Present as soon as decode finishes
  - Possible tearing but minimum latency
  - Preferred for LAN < 30ms target

Recommendation: IMMEDIATE for LAN, MAILBOX for WAN
```

---

## 3. Transport Protocol Deep Engineering

### QUIC (Recommended for Primary Transport)

**Why QUIC over raw UDP:**
1. Built-in encryption (TLS 1.3) — no separate crypto layer needed
2. BBR congestion control — adapts to link capacity without TCP's sawtooth
3. 0-RTT reconnection — resume session after WiFi switch in 0ms
4. Stream multiplexing — separate streams for video/audio/input/control without head-of-line blocking

**QUIC Stream Architecture:**
```
Stream 0 (bidirectional): Control channel
  - Resolution changes, quality adjustments, ping/pong
  - Reliable, ordered

Stream 1 (unidirectional, server→client): Video
  - Each frame = one QUIC stream? NO — too much overhead
  - Instead: single long-lived stream, framed with length-prefix
  - Loss recovery is per-packet, not per-frame

Stream 2 (unidirectional, server→client): Audio (future)
  - Opus encoded, separate stream to avoid HOL blocking with video

Stream 3 (unidirectional, client→server): Input events
  - Keyboard/mouse events
  - Reliable ordered (input events must not be lost or reordered)
```

**BBR vs CUBIC:**
```
BBR:  Models bandwidth × RTT product
      Probes bandwidth by increasing send rate
      Probes RTT by periodically draining queue
      BETTER for: LAN (fills pipe without bufferbloat)

CUBIC: Loss-based congestion control
       Backs off on packet loss
       WORSE for: LAN (interprets any loss as congestion, overreacts)

quinn configuration:
  let mut transport = quinn::TransportConfig::default();
  transport.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
  transport.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));
  transport.keep_alive_interval(Some(Duration::from_secs(5)));
```

### Packet Format (Application-Level Framing)

```
Video Frame Message (on QUIC stream 1):
┌─────────────────────────────────────────────┐
│ magic: u16 = 0x5652     (2 bytes) "VR"      │
│ msg_type: u8 = 0x01     (1 byte)  VIDEO      │
│ frame_seq: u32          (4 bytes)            │
│ capture_ts: u64         (8 bytes) μs since   │
│                          epoch               │
│ flags: u8               (1 byte)             │
│   bit 0: keyframe                            │
│   bit 1: resolution_changed                 │
│   bit 2: hdr_metadata_present               │
│ width: u16              (2 bytes)            │
│ height: u16             (2 bytes)            │
│ codec: u8               (1 byte)             │
│   0x01 = H.264, 0x02 = H.265                │
│ payload_len: u32        (4 bytes)            │
│ payload: [u8]           (N bytes) NAL units  │
└─────────────────────────────────────────────┘
Total header: 25 bytes

Input Event Message (on QUIC stream 3):
┌─────────────────────────────────────────────┐
│ magic: u16 = 0x5652     (2 bytes)            │
│ msg_type: u8 = 0x02     (1 byte) INPUT       │
│ input_seq: u32          (4 bytes)            │
│ timestamp: u64          (8 bytes)            │
│ event_type: u8          (1 byte)             │
│   0x01 = key_down                            │
│   0x02 = key_up                              │
│   0x03 = mouse_move_abs                      │
│   0x04 = mouse_move_rel                      │
│   0x05 = mouse_button                        │
│   0x06 = scroll                              │
│ event_data: [u8; 16]    (16 bytes) varies    │
└─────────────────────────────────────────────┘
Total: 41 bytes per input event

Control Message (on QUIC stream 0):
┌─────────────────────────────────────────────┐
│ magic: u16 = 0x5652     (2 bytes)            │
│ msg_type: u8 = 0x03     (1 byte) CONTROL     │
│ ctrl_type: u8           (1 byte)             │
│   0x01 = ping                                │
│   0x02 = pong                                │
│   0x03 = quality_adjust                      │
│   0x04 = resolution_change                   │
│   0x05 = request_keyframe                    │
│   0x06 = latency_report                      │
│ payload_len: u16        (2 bytes)            │
│ payload: [u8]           (N bytes)            │
└─────────────────────────────────────────────┘
```

### WebRTC — Why Not Primary

| Issue | Impact |
|---|---|
| SRTP encryption overhead | ~80 bytes/packet header vs QUIC's ~30 bytes |
| ICE negotiation | 2-10s setup time for STUN/TURN candidates |
| DTLS handshake | Separate crypto from SRTP, adds complexity |
| SDP offer/answer | Complex state machine for codec negotiation |
| Mandatory RTCP | Receiver reports every 5s, adds protocol overhead |
| jitter buffer assumptions | WebRTC implementations assume video conferencing jitter (50-300ms) — inappropriate for LAN remoting |

**When to consider WebRTC**: WAN with NAT traversal needed. Use `webrtc-rs` crate with custom jitter buffer size (5ms instead of default 200ms). ICE provides automatic NAT holepunching that QUIC lacks.

### Custom UDP — When Needed

Use FEC (Forward Error Correction) for unreliable video delivery:

```
For every K source packets, generate N-K parity packets (Reed-Solomon)
Receiver can reconstruct any K of N packets

Example: K=4 source, N=6 total (2 parity)
  Can survive any 2 packet losses without retransmission
  Overhead: 50% bandwidth increase
  Latency savings: avoids 1 RTT retransmission delay

Rust crate: reed-solomon-erasure = "6.0"
```

Custom UDP packet structure:
```
┌────────────────────────────────────────────┐
│ Connection ID: u64      (8 bytes)          │
│ Packet seq: u32         (4 bytes)          │
│ Timestamp: u32          (4 bytes) ms       │
│ FEC group: u16          (2 bytes)          │
│ FEC index: u8           (1 byte)           │
│ FEC count: u8           (1 byte)           │
│ Payload len: u16        (2 bytes)          │
│ Payload: [u8]           (up to 1200 bytes) │
│ AEAD tag: [u8; 16]      (16 bytes)         │
└────────────────────────────────────────────┘
```

---

## 4. Latency Budget Breakdown (LAN Target: < 30ms)

```
Component              Target    Notes
─────────────────────────────────────────────────
PipeWire capture       1-2ms     DMA-BUF fd dequeue
DMA-BUF import         0.05ms    ioctl, no data copy
GPU encode (VAAPI)     3-5ms     1080p60 H.264 on Intel iGPU
  (NVENC)              1-2ms     Dedicated ASIC
Packetize              0.1ms     Header construction
QUIC encrypt+send      0.5ms     ChaCha20-Poly1305
Network transit        0.1ms     LAN Gigabit Ethernet
QUIC recv+decrypt      0.5ms     
Depacketize            0.1ms     
GPU decode             1-3ms     D3D11VA / VAAPI
Render to swapchain    0.5ms     Blit texture to back buffer
VSync wait             0-16ms    Worst case: just missed VSync
─────────────────────────────────────────────────
Total (IMMEDIATE)      7-12ms    Without VSync wait
Total (MAILBOX)        7-28ms    With VSync wait
```

With NVENC + IMMEDIATE present mode: **~7-10ms** achievable on LAN.
