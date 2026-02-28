# Security Model & Windows Client

---

## 1. Security Architecture

### Identity & Key Management

```
Each device has a persistent identity:
  - Ed25519 signing keypair (stored in OS keyring / DPAPI)
  - X25519 static DH keypair (derived or separate)
  - Device fingerprint = SHA-256(Ed25519_public_key)[0..16] displayed as base32

First-time pairing:
  Server generates QR code containing:
    server_public_key (32 bytes) + server_ip:port + pairing_token (16 bytes)
  Encoded as: wlrd://pair?k=<base64>&h=<ip:port>&t=<base64>
  Client scans QR → initiates Noise IK handshake with known server key
```

### Noise Protocol Framework — IK Pattern

**Why IK**: Initiator (client) knows responder's (server's) static key from QR pairing. Provides mutual authentication in 1-RTT.

```
Handshake pattern IK:
  ← s                                        // Server's static key known to client (from QR)
  ...
  → e, es, s, ss                             // Client sends ephemeral + static
  ← e, ee, se                                // Server sends ephemeral

Concrete:
  Client → Server:
    e = X25519 ephemeral public key (32 bytes)
    es = DH(client_ephemeral, server_static)  
    ENCRYPT(client_static_pubkey, key=es)     // Encrypted with forward secrecy
    ss = DH(client_static, server_static)     

  Server → Client:
    e = X25519 ephemeral public key (32 bytes)
    ee = DH(server_ephemeral, client_ephemeral)
    se = DH(server_ephemeral, client_static)
    // Both sides now derive identical transport keys from chaining hash

  Result: Two directional CipherState objects
    - client_to_server_key, client_to_server_nonce
    - server_to_client_key, server_to_client_nonce
```

### Implementation with `snow` crate

```rust
// Server (responder)
let params: NoiseParams = "Noise_IK_25519_ChaChaPoly_BLAKE2s".parse().unwrap();
let builder = snow::Builder::new(params)
    .local_private_key(&server_static_private)
    .build_responder()?;

// Client (initiator) — knows server's public key from QR
let builder = snow::Builder::new(params)
    .local_private_key(&client_static_private)
    .remote_public_key(&server_static_public)  // From QR code
    .build_initiator()?;

// Handshake message flow:
// Client:
let mut msg = [0u8; 65535];
let len = initiator.write_message(&[], &mut msg)?;  // → e, es, s, ss
send(&msg[..len]);

// Server:
let mut payload = [0u8; 65535];
let len = responder.read_message(&received, &mut payload)?;
let len = responder.write_message(&[], &mut msg)?;  // ← e, ee, se
send(&msg[..len]);

// Client:
initiator.read_message(&received, &mut payload)?;

// Both transition to transport mode:
let mut transport = initiator.into_transport_mode()?;
// Now: transport.write_message() / transport.read_message() for all data
```

### Session Key Rotation

```
Rotation trigger: every 2^32 messages OR every 1 hour (whichever first)

Mechanism: Noise Protocol's rekey() function
  new_key = ENCRYPT(key=current_key, nonce=MAX, plaintext=ZEROES)
  Nonce counter resets to 0

Implementation:
  transport.rekey_outgoing();
  transport.rekey_incoming();
  // No additional round-trip needed — both sides rekey deterministically
```

### Replay Protection

```
Each CipherState has a monotonic nonce counter
  - Sender increments nonce with every message
  - Receiver tracks highest seen nonce + sliding window (128 bits)
  - Out-of-order packets: accept if nonce is within window and not seen
  - Duplicate nonce → reject (AEAD decryption fails anyway due to nonce reuse detection)

QUIC provides additional replay protection at transport layer:
  - Packet numbers are monotonically increasing
  - Duplicate packet numbers rejected by QUIC stack
```

---

## 2. Windows Client Architecture

### GPU Decode Pipeline (Zero CPU Copy)

```
QUIC recv → NALU buffer (system RAM)
    │
    ▼
D3D11 Video Decoder
    │ ID3D11VideoDevice::CreateVideoDecoder(
    │   DXGI_FORMAT_NV12,
    │   D3D11_VIDEO_DECODER_DESC{...})
    │
    │ ID3D11VideoContext::DecoderBeginFrame()
    │ ID3D11VideoContext::SubmitDecoderBuffers(
    │   compressed_bitstream, picture_params, iq_matrix, slice_control)
    │ ID3D11VideoContext::DecoderEndFrame()
    │
    ▼
Output: ID3D11Texture2D (NV12, in GPU VRAM)
    │
    ▼
Video Processor (NV12 → BGRA conversion, in GPU)
    │ ID3D11VideoDevice::CreateVideoProcessor()
    │ ID3D11VideoContext::VideoProcessorBlt(
    │   output_view,    // Points to swap chain back buffer
    │   0,              // Output frame index
    │   1,              // Number of input streams
    │   &stream)        // Input stream (our decoded NV12 texture)
    │
    ▼
Swap Chain Back Buffer (BGRA, GPU VRAM)
    │
    ▼
IDXGISwapChain1::Present(0, 0)  // 0 sync interval = IMMEDIATE
```

**Key: The NALU bitstream is the ONLY data crossing CPU→GPU boundary**. Compressed H.264 at 15 Mbps = ~30KB per frame at 60fps. The decoded NV12 texture (3MB for 1080p) and final BGRA output (8MB) stay entirely in VRAM.

### Swap Chain Configuration

```cpp
DXGI_SWAP_CHAIN_DESC1 desc = {};
desc.Width = 1920;
desc.Height = 1080;
desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;  // Or R10G10B10A2 for HDR
desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
desc.BufferCount = 3;                        // Triple buffering
desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
desc.Flags = DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;  // For IMMEDIATE present

// Present:
swap_chain->Present(0, DXGI_PRESENT_ALLOW_TEARING);  // Immediate, allows tearing
// Or for VSync'd:
swap_chain->Present(1, 0);  // Wait for VBlank
```

### Vulkan Alternative (Linux Client & Cross-Platform)

```
VkVideoDecodeH264SessionCreateInfoKHR → VkVideoSessionKHR
vkCmdDecodeVideoKHR(command_buffer, &decode_info)
  → Output: VkImage (NV12)
  → Blit/composite to swapchain image
  → vkQueuePresentKHR()

Status: Vulkan Video decode is spec-stable (VK_KHR_video_decode_h264)
  Driver support: NVIDIA 525+, AMD Mesa 24.0+, Intel ANV 24.0+
  Benefit: Single API for Windows + Linux client
  Risk: Less mature than D3D11VA, fewer debugging tools
```

### Frame Presentation Timing

```
For IMMEDIATE mode (minimum latency):
  1. Decode finishes → immediately blit to back buffer → Present(0)
  2. GPU schedules scanout from this buffer at next scanline
  3. Tearing possible if scanout is mid-frame

For composed desktop (DWM on Windows):
  DWM adds 1 frame latency (composites all windows)
  Mitigation: Use fullscreen exclusive mode:
    swap_chain->SetFullscreenState(TRUE, output)
  This bypasses DWM composition → direct scanout

Measuring presentation time:
  IDXGISwapChain::GetFrameStatistics() → DXGI_FRAME_STATISTICS
  .PresentCount, .SyncQPCTime → exact VBlank timestamp
  Use to calculate actual glass-to-glass latency
```

---

## 3. Rust FFI for Windows APIs

```rust
// Using windows-rs crate
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;

// Safety: D3D11 objects are COM reference-counted
// windows-rs handles AddRef/Release via Drop trait on wrapper types
// No manual Release() needed

unsafe {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    D3D11CreateDevice(
        None,                              // Default adapter
        D3D_DRIVER_TYPE_HARDWARE,
        None,                              // No software rasterizer
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, // Enable video decode
        Some(&[D3D_FEATURE_LEVEL_11_1]),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )?;

    let device = device.unwrap();
    let video_device: ID3D11VideoDevice = device.cast()?;  // QI for video
    // COM ref counting handled by windows-rs Drop impl
}
```
