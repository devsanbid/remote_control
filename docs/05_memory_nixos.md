# Memory Management, NixOS Packaging & Rust Ownership

---

## 1. Rust Memory Management for FFI

### Unsafe Block Inventory

| FFI Boundary | Why Unsafe | Safety Invariant |
|---|---|---|
| `pipewire-rs` stream callback | C callback invoked from PipeWire thread | Callback must not panic; buffer ref valid only during callback |
| `ffmpeg-sys` `avcodec_send_frame` | Passes raw `*mut AVFrame` to C | Frame must be valid, refcounted; we hold ref until `avcodec_receive_packet` consumes |
| `vaCreateSurfaces` DMA-BUF import | `ioctl` with raw fd | fd must be valid DMA-BUF; surface freed before fd closed |
| `snow` transport mode | Safe API, but raw bytes passed to QUIC | Encrypted buffer lifetime managed by caller |
| `windows-rs` COM calls | COM vtable dispatch | Device context must be single-threaded (immediate context); deferred contexts are thread-safe |

### DMA-BUF File Descriptor Ownership

```rust
/// Wrapper ensuring DMA-BUF fd is not double-closed
pub struct DmaBufHandle {
    fd: OwnedFd,             // Rust std::os::unix::io::OwnedFd
    width: u32,
    height: u32,
    stride: u32,
    offset: u32,
    modifier: u64,
    format: DrmFormat,
}

impl DmaBufHandle {
    /// Import from PipeWire buffer. Takes ownership of fd.
    /// SAFETY: fd must be a valid DMA-BUF file descriptor
    /// that is not owned by any other OwnedFd.
    pub unsafe fn from_pipewire_buffer(buf: &spa::Buffer) -> Result<Self> {
        let data = &buf.datas()[0];
        match data.type_() {
            SPA_DATA_DmaBuf => {
                // PipeWire gives us a borrowed fd — we must dup() to own it
                let borrowed_fd = data.fd();
                let owned_fd = OwnedFd::from_raw_fd(libc::dup(borrowed_fd));
                Ok(Self {
                    fd: owned_fd,
                    width: /* from format */,
                    height: /* from format */,
                    stride: data.chunk().stride as u32,
                    offset: data.chunk().offset as u32,
                    modifier: /* from SPA_META */,
                    format: /* from negotiated format */,
                })
            }
            _ => Err(Error::NotDmaBuf),
        }
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

// OwnedFd's Drop calls close(fd) — no double-free possible
// The VASurface that imports this fd holds its own reference via
// the kernel's DMA-BUF refcount — closing our fd doesn't invalidate
// the GPU's mapping until VASurface is also destroyed
```

### Pinning Buffers for Async

```rust
/// Encoded packet buffer that must remain at stable address
/// while QUIC stack references it for zero-copy send
pub struct EncodedPacket {
    data: Pin<Box<[u8]>>,
    len: usize,
    frame_seq: u32,
    capture_timestamp: u64,
}

impl EncodedPacket {
    pub fn from_av_packet(pkt: &AVPacket) -> Self {
        // Copy from FFmpeg's internal buffer to our owned buffer
        // This is the ONE necessary copy: FFmpeg may reuse its buffer
        let mut buf = vec![0u8; pkt.size as usize].into_boxed_slice();
        unsafe {
            std::ptr::copy_nonoverlapping(pkt.data, buf.as_mut_ptr(), pkt.size as usize);
        }
        Self {
            data: Pin::new(buf),
            len: pkt.size as usize,
            frame_seq: 0,
            capture_timestamp: 0,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.data[..self.len]
    }
}
```

### PipeWire Stream Lifetime Modeling

```rust
/// PipeWire stream with proper lifetime constraints
/// The stream borrows the Core, which borrows the MainLoop
pub struct CaptureStream<'core> {
    stream: pw::Stream<'core>,
    // The stream callback holds a reference to our shared state
    state: Arc<Mutex<CaptureState>>,
}

struct CaptureState {
    format: Option<NegotiatedFormat>,
    frame_tx: crossbeam::Sender<DmaBufHandle>,
    stats: CaptureStats,
}

impl<'core> CaptureStream<'core> {
    pub fn new(core: &'core pw::Core, node_id: u32, frame_tx: crossbeam::Sender<DmaBufHandle>) -> Result<Self> {
        let state = Arc::new(Mutex::new(CaptureState {
            format: None,
            frame_tx,
            stats: CaptureStats::default(),
        }));

        let state_clone = state.clone();
        let stream = pw::Stream::new(core, "wlrd-capture", /* props */);

        // Register callbacks — these closures capture Arc<Mutex<CaptureState>>
        // The closure outlives this function but is bounded by stream's lifetime
        // which is bounded by 'core
        stream.add_listener_local()
            .process(move || {
                let state = state_clone.lock().unwrap();
                // Dequeue buffer, create DmaBufHandle, send via channel
            })
            .param_changed(move |id, param| {
                // Update negotiated format
            })
            .register();

        Ok(Self { stream, state })
    }
}
```

### Zero-Copy Safe Wrapper Design Pattern

```rust
/// Generic zero-copy buffer abstraction over different backends
pub enum GpuBuffer {
    DmaBuf(DmaBufHandle),
    VaSurface {
        surface_id: VASurfaceID,
        _dmabuf: DmaBufHandle,   // Prevent fd close while surface alive
    },
    CudaPtr {
        ptr: CUdeviceptr,
        _ext_mem: CudaExternalMemory, // Prevent free while ptr alive
    },
}

// The nested ownership ensures correct destruction order:
// 1. VaSurface dropped → vaDestroySurfaces()
// 2. _dmabuf dropped → close(fd)
// Kernel DMA-BUF refcount ensures GPU can finish using memory
// before physical pages are reclaimed
```

---

## 2. NixOS Packaging

### Flake Structure

```nix
# flake.nix
{
  description = "wlrd - Wayland Remote Display";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, rust-overlay, crane, ... }:
  let
    system = "x86_64-linux";
    pkgs = import nixpkgs {
      inherit system;
      overlays = [ rust-overlay.overlays.default ];
    };

    rustToolchain = pkgs.rust-bin.stable.latest.default.override {
      extensions = [ "rust-src" "rust-analyzer" ];
    };

    craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;

    wlrd = craneLib.buildPackage {
      src = craneLib.cleanCargoSource ./.;

      nativeBuildInputs = with pkgs; [
        pkg-config
        clang           # For ffmpeg-sys bindgen
      ];

      buildInputs = with pkgs; [
        pipewire
        libva
        ffmpeg_7
        wayland
        wayland-protocols
        libdrm
        mesa             # For gbm
        openssl          # For rustls/quinn
      ];

      # Tell ffmpeg-sys where to find FFmpeg
      FFMPEG_DIR = "${pkgs.ffmpeg_7.dev}";
      LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
    };
  in {
    packages.${system}.default = wlrd;

    # NixOS module for systemd service
    nixosModules.default = { config, lib, pkgs, ... }: {
      options.services.wlrd = {
        enable = lib.mkEnableOption "wlrd remote display server";
        port = lib.mkOption {
          type = lib.types.port;
          default = 9867;
        };
      };

      config = lib.mkIf config.services.wlrd.enable {
        # Systemd user service (must run as user, not root)
        systemd.user.services.wlrd-server = {
          description = "WLRD Remote Display Server";
          wantedBy = [ "graphical-session.target" ];
          after = [ "pipewire.service" "graphical-session.target" ];
          environment = {
            WAYLAND_DISPLAY = "wayland-1";
            XDG_RUNTIME_DIR = "/run/user/%U";
          };
          serviceConfig = {
            ExecStart = "${self.packages.${system}.default}/bin/wlrd-server --port ${toString config.services.wlrd.port}";
            Restart = "on-failure";
            RestartSec = 3;
          };
        };

        # Polkit rule: allow wlrd to access PipeWire without password
        security.polkit.extraConfig = ''
          polkit.addRule(function(action, subject) {
            if (action.id == "org.freedesktop.impl.portal.ScreenCast" &&
                subject.isInGroup("users")) {
              return polkit.Result.YES;
            }
          });
        '';

        # Ensure PipeWire is enabled
        services.pipewire.enable = true;
        services.pipewire.wireplumber.enable = true;
      };
    };
  };
}
```

### Wayland Session Detection

```rust
fn detect_wayland_session() -> Result<WaylandSession> {
    // Check XDG_SESSION_TYPE
    let session_type = std::env::var("XDG_SESSION_TYPE")?;
    if session_type != "wayland" {
        return Err(Error::NotWayland);
    }

    // Check WAYLAND_DISPLAY
    let display = std::env::var("WAYLAND_DISPLAY")?;
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")?;
    let socket_path = Path::new(&runtime_dir).join(&display);
    if !socket_path.exists() {
        return Err(Error::NoWaylandSocket);
    }

    // Detect compositor
    let compositor = if std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok() {
        Compositor::Hyprland
    } else if std::env::var("KDE_FULL_SESSION").is_ok() {
        Compositor::KWin
    } else {
        // Fallback: check wl_registry for compositor-specific globals
        Compositor::Unknown
    };

    Ok(WaylandSession { display, compositor, socket_path })
}
```
