# Wayland-Native Remote Desktop — Architecture Overview

## Project Codename: `wlrd` (Wayland Remote Display)

---

## 1. Core Design Goals

| Constraint | Rationale |
|---|---|
| Zero X11 dependency | Pure `wl_display` path; no `libX11`, no `xcb`, no `XWayland` socket |
| Zero unnecessary copies | DMA-BUF fd passed directly from PipeWire → GPU encoder VRAM |
| Fully GPU-accelerated | Encode/decode never touches system RAM for pixel data |
| DMA-BUF aware | `zwp_linux_dmabuf_v1` negotiation; `gbm_bo` import/export |
| Secure by default | Noise Protocol IK handshake before any frame data flows |
| WAN scalable | QUIC with BBR congestion; adaptive bitrate; FEC |

---

## 2. Rust Ecosystem Stack

### Wayland Layer
```
wayland-client     = "0.31"       # Core Wayland protocol bindings
wayland-protocols  = "0.32"       # xdg-shell, linux-dmabuf, etc.
smithay-client-toolkit = "0.19"   # High-level toolkit (seat, output, etc.)
```

### Screen Capture
```
pipewire-rs        = "0.8"        # PipeWire client bindings (libpipewire FFI)
libspa-sys         = "0.8"        # SPA pod negotiation
zbus               = "4.0"        # D-Bus client for xdg-desktop-portal
```

### Video Encoding/Decoding
```
ffmpeg-sys-next    = "7.0"        # FFI to libavcodec/libavutil/libavfilter
```

**Justification: `ffmpeg-sys` over direct VAAPI/NVENC bindings:**

1. **Unified API surface** — `avcodec_send_frame` / `avcodec_receive_packet` abstracts over `h264_vaapi`, `hevc_nvenc`, `h264_amf` without separate codepaths
2. **Hardware frame context** — `AVHWFramesContext` manages DMA-BUF import via `AV_HWDEVICE_TYPE_VAAPI` or `AV_HWDEVICE_TYPE_CUDA` with a single `av_hwframe_transfer_data` path
3. **Battle-tested format conversion** — When DMA-BUF direct import fails (modifier mismatch), `libswscale` provides GPU-assisted fallback
4. **Direct VAAPI** (`libva-sys`) would save ~2μs per frame but requires maintaining separate NVENC (`cuvidCreateEncoder`) and AMF (`AMFFactory::CreateComponent`) codepaths — not worth >3x code complexity

### Networking
```
quinn              = "0.11"       # QUIC implementation (rustls-based)
rustls             = "0.23"       # TLS 1.3 for QUIC
```

### Cryptography
```
snow               = "0.9"        # Noise Protocol Framework
ed25519-dalek      = "2.1"        # Identity keys
x25519-dalek       = "2.0"        # ECDH for Noise
chacha20poly1305   = "0.10"       # AEAD cipher
```

### Runtime
```
tokio              = "1.36"       # Async runtime (io_uring backend via tokio-uring where applicable)
crossbeam-channel  = "0.5"        # Lock-free MPMC for hot path (capture→encode)
```

---

## 3. Glass-to-Glass Pipeline

### Complete Data Flow

```
┌─────────────────── SERVER (NixOS) ───────────────────┐
│                                                       │
│  KWin/Hyprland Compositor                             │
│       │                                               │
│       │ wl_buffer (DMA-BUF fd)                        │
│       ▼                                               │
│  xdg-desktop-portal-kde / xdg-desktop-portal-hyprland │
│       │                                               │
│       │ D-Bus: CreateSession → SelectSources → Start  │
│       ▼                                               │
│  PipeWire (pw_stream)                                 │
│       │                                               │
│       │ SPA_DATA_DmaBuf { fd, offset, stride, mod }   │
│       ▼                                               │
│  ┌──────────────────────────────┐                     │
│  │ DMA-BUF Import (zero-copy)  │                     │
│  │ ioctl(DRM_IOCTL_PRIME_FD_   │                     │
│  │   TO_HANDLE) → VASurfaceID  │                     │
│  │   or CUdeviceptr            │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ GPU Encoder                 │                     │
│  │ vaBeginPicture / nvEncEnc   │                     │
│  │ odeFrame                    │                     │
│  │ Output: H.264/H.265 NALUs  │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ Packetizer                  │                     │
│  │ NALUs → MTU-sized chunks    │                     │
│  │ seq_no + timestamp + flags  │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ QUIC Stream (quinn)         │                     │
│  │ ChaCha20-Poly1305 AEAD      │                     │
│  │ BBR congestion control      │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
└─────────────────┼───────────────────────────────────────┘
                  │ UDP packets
┌─────────────────┼─────────── CLIENT (Windows/Linux) ──┐
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ QUIC Receive (quinn)        │                     │
│  │ Decrypt + reassemble stream │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ Depacketizer                │                     │
│  │ Reconstruct NAL units       │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ GPU Decoder                 │                     │
│  │ Win: D3D11VA / DXVA2        │                     │
│  │ Linux: VAAPI                │                     │
│  │ Output: GPU texture         │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ Renderer                    │                     │
│  │ Win: D3D11 blit to swap     │                     │
│  │ Linux: Vulkan/EGL composite │                     │
│  │ Triple buffer swapchain     │                     │
│  └──────────────┬───────────────┘                     │
│                 │                                     │
│                 ▼                                     │
│  ┌──────────────────────────────┐                     │
│  │ Present (VSync or mailbox)  │                     │
│  └──────────────────────────────┘                     │
│                                                       │
└───────────────────────────────────────────────────────┘
```

### How DMA-BUF Avoids CPU Readback

```
Traditional path (BAD):
  GPU VRAM → mmap() → memcpy to userspace → memcpy to encoder input → upload to GPU
  Cost: ~4ms for 1920x1080 BGRA (8MB), plus cache thrashing

DMA-BUF path (GOOD):
  GPU VRAM ──fd──► ioctl(DRM_IOCTL_PRIME_FD_TO_HANDLE) ──► VASurfaceID
  Cost: ~50μs (kernel fd import, no data movement)
```

The DMA-BUF file descriptor refers to the same physical GPU memory region. When PipeWire delivers `SPA_DATA_DmaBuf`, the `fd` field is a DRM PRIME handle. The encoder imports this handle:

- **VAAPI**: `vaCreateSurfaces` with `VASurfaceAttribExternalBuffers` pointing to the DMA-BUF fd → creates a `VASurfaceID` referencing the same VRAM pages
- **NVENC**: `cuExternalMemoryGetMappedBuffer` with `CUDA_EXTERNAL_MEMORY_HANDLE_DESC{.type = CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD}` → `CUdeviceptr` aliasing the same memory

### Preventing Format Conversions

Format negotiation happens at PipeWire stream setup:

```rust
// Server: negotiate format during pw_stream param_changed
let format_pod = spa::pod::serialize::PodSerializer::serialize(
    SpaVideoFormat::NV12,    // Preferred: encoder native
    SpaVideoFormat::BGRA,    // Fallback: compositor native
    SpaVideoFormat::BGRx,
);
```

Optimal path: compositor renders directly to NV12 DMA-BUF (KWin supports this with `DRM_FORMAT_NV12` when `EGL_EXT_image_dma_buf_import_modifiers` reports NV12 support). When compositor only provides BGRA, the GPU encoder's internal CSC handles conversion in VRAM — still zero CPU copies.

### Frame Clock Synchronization

```
Server frame_callback → capture_timestamp (CLOCK_MONOTONIC)
    ↓ encode
    ↓ packetize (embed capture_timestamp)
    ↓ network transit
Client receives → decode → present
    ↓
Client tracks: presentation_time - capture_timestamp = end-to-end latency
    ↓
Client sends latency report back → Server adjusts:
    - If latency > target: reduce resolution/quality
    - If jitter high: increase jitter buffer by 1 frame
```

Clock sync uses a Cristian's algorithm variant: client periodically sends NTP-like ping with `t1`, server responds with `t2, t3`, client records `t4`. Offset = `((t2-t1) + (t3-t4)) / 2`.

### HDR / Color Space

- Server queries `wp_color_management_v1` protocol (if compositor supports) for output color space
- PipeWire stream metadata carries `SPA_META_Header` with color space info
- If HDR10 (PQ transfer function, BT.2020 primaries): encode as HEVC Main 10 with SEI `mastering_display_colour_volume`
- Client: set DXGI swap chain to `DXGI_FORMAT_R10G10B10A2_UNORM` with `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`
- SDR fallback: tonemap to sRGB on server before encode using `libplacebo` or `libswscale` with `SWS_CS_BT2020` → `SWS_CS_BT709`

---

## 4. Thread Model

```
┌─────────────────────── SERVER PROCESS ───────────────────────┐
│                                                               │
│  Thread 1: PipeWire Loop (real-time, SCHED_FIFO)             │
│  ├─ pw_main_loop_run()                                       │
│  ├─ on_process callback: dequeue DMA-BUF fd                  │
│  └─ push fd + metadata → crossbeam::channel (bounded, cap=2) │
│                                                               │
│  Thread 2: Encoder (real-time, SCHED_FIFO)                   │
│  ├─ recv from crossbeam channel                               │
│  ├─ import DMA-BUF → VASurface                               │
│  ├─ vaBeginPicture → vaRenderPicture → vaEndPicture          │
│  ├─ vaSyncSurface (wait for GPU encode complete)             │
│  ├─ vaMapBuffer → get encoded NALUs (compressed, small)      │
│  └─ push NALUs → tokio::sync::mpsc (unbounded)              │
│                                                               │
│  Thread 3: Tokio Runtime (normal priority, multi-thread)     │
│  ├─ recv NALUs from mpsc                                     │
│  ├─ packetize into MTU-sized chunks                          │
│  ├─ quinn::SendStream::write_all()                           │
│  ├─ Handle input events from client                          │
│  ├─ Handle control channel (resize, quality, ping)           │
│  └─ D-Bus communication (xdg-desktop-portal)                │
│                                                               │
│  Thread 4: Input Injection (Wayland thread)                  │
│  ├─ wayland-client event loop                                │
│  ├─ virtual_keyboard_v1 / virtual_pointer                    │
│  └─ recv input events from tokio task via channel            │
│                                                               │
└───────────────────────────────────────────────────────────────┘
```

**Why this split:**
- PipeWire callback runs on PipeWire's real-time thread — must return fast (<1ms) or PipeWire drops frames
- Encoder is CPU-bound during `vaSync` wait — dedicated thread avoids blocking PipeWire
- Tokio handles I/O-bound network + D-Bus work efficiently with epoll
- Wayland client needs its own event loop (`wl_display_dispatch`) — cannot share with tokio without `AsyncFd` wrapper

**Channel design:**
- Capture→Encode: `crossbeam::channel::bounded(2)` — backpressure; if encoder is slow, drop oldest frame (lossy recv)
- Encode→Network: `tokio::sync::mpsc::unbounded` — NALUs are small (10-100KB), don't want to drop encoded frames
- Network→Input: `tokio::sync::mpsc::bounded(64)` — input events are small, bounded to prevent OOM from flood attacks
