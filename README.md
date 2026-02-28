# wlrd — Wayland Remote Display

A cross-platform, low-latency remote desktop system written in Rust.

## Features

- **H.264 video encoding** — OpenH264 software encoder (~5 Mbps at 1080p60)
- **Cross-platform capture** — PipeWire (Linux), DXGI Desktop Duplication (Windows)
- **Input injection** — enigo-based keyboard/mouse injection (Linux + Windows)
- **Secure transport** — QUIC (quinn) with self-signed TLS
- **GPU rendering** — wgpu-based client (Vulkan/D3D12/Metal)

## Project Structure

```
crates/
├── wlrd-protocol/    # Wire-format message types
├── wlrd-common/      # Crypto, QUIC transport, config
├── wlrd-server/      # Capture → Encode → Stream
└── wlrd-client/      # Decode → Render, Input capture
```

## Quick Start

### Linux (NixOS)

```bash
nix develop
cargo build --workspace

# Terminal 1: Start server
cargo run -p wlrd-server -- --port 9867

# Terminal 2: Connect client
cargo run -p wlrd-client -- 127.0.0.1:9867
```

### Windows

```powershell
cargo build --workspace

# Terminal 1: Start server
cargo run -p wlrd-server -- --port 9867

# Terminal 2: Connect client  
cargo run -p wlrd-client -- 127.0.0.1:9867
```

### Cross-machine (LAN)

```bash
# Machine A (server):
cargo run -p wlrd-server -- --port 9867

# Machine B (client):
cargo run -p wlrd-client -- 192.168.1.100:9867
```

## Dependencies

### Linux
- Rust 1.80+
- PipeWire development headers (for real screen capture)
- xdotool / libxdo (for input injection)

### Windows
- Rust 1.80+
- No additional system dependencies

### Nix (recommended)
```bash
nix develop   # All deps provided automatically
```

## Platform Matrix

| Server → Client | Linux | Windows |
|:---:|:---:|:---:|
| **Linux** | ✅ PipeWire + H.264 | ✅ PipeWire + H.264 |
| **Windows** | ✅ DXGI + H.264 | ✅ DXGI + H.264 |

## Architecture

```
Server                              Client
┌─────────────┐                    ┌──────────────┐
│ Screen      │  RGBA frames       │ QUIC recv    │
│ Capture     │──────────────┐     │              │
│ (PipeWire/  │              │     └──────┬───────┘
│  DXGI)      │              ▼            │
└─────────────┘     ┌────────────┐   H.264│NALs
                    │ H.264      │        ▼
                    │ Encoder    │  ┌──────────────┐
                    │ (OpenH264) │  │ H.264        │
                    └──────┬─────┘  │ Decoder      │
                      NALs │        │ (OpenH264)   │
                           ▼        └──────┬───────┘
                    ┌────────────┐     RGBA│
                    │ QUIC send  │         ▼
                    │            │  ┌──────────────┐
                    └────────────┘  │ wgpu Render  │
                                   │ (GPU texture) │
Client input ────► QUIC ────►      └──────────────┘
                    enigo inject
```

## Testing

```bash
cargo test --workspace
```

## Status

- [x] Protocol wire format with framing
- [x] QUIC transport (quinn + rustls)
- [x] Server/client pipeline architecture
- [x] PipeWire screen capture (Linux)
- [x] DXGI Desktop Duplication capture (Windows)
- [x] H.264 encoding/decoding (OpenH264)
- [x] Cross-platform input injection (enigo)
- [x] wgpu GPU rendering
- [ ] Hardware encoding (NVENC/VAAPI)
- [ ] Audio forwarding
- [ ] Clipboard sharing

## License

MIT
