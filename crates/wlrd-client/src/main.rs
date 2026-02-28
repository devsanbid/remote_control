//! # wlrd-client
//!
//! Cross-platform remote display client.
//! Connects to a wlrd server, receives video frames, decodes them,
//! and presents them via wgpu. Captures local input and sends to server.

mod decode;
mod input;
mod render;
mod soft_decode;
mod wgpu_render;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::Parser;
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};
use wlrd_common::transport::{MultiplexedConnection, QuicTransport};
use wlrd_protocol::{ControlMessage, InputEvent, VideoFrameHeader};

use crate::soft_decode::SoftDecoder;
use decode::{DecodedFrameData, Decoder, StubDecoder};
use input::{InputCapture, winit_button_to_linux};
use render::Renderer;
use wgpu_render::WgpuRenderer;

/// wlrd remote display client
#[derive(Parser, Debug)]
#[command(name = "wlrd-client", version, about)]
struct Cli {
    /// Server address (host:port)
    server: SocketAddr,

    /// Config file path
    #[arg(short, long, default_value = "~/.config/wlrd/client.toml")]
    config: PathBuf,

    /// Start in fullscreen mode
    #[arg(short, long)]
    fullscreen: bool,

    /// Log level
    #[arg(long, default_value = "info")]
    log_level: String,
}

/// Custom event to wake winit when a new frame is decoded.
#[derive(Debug)]
enum UserEvent {
    FrameReady,
}

/// Shared frame buffer: latest decoded frame ready for rendering.
type SharedFrame = Arc<Mutex<Option<FrameForRender>>>;

/// A frame ready for GPU rendering.
struct FrameForRender {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Application state for winit event loop.
struct WlrdApp {
    window: Option<Arc<Window>>,
    server_addr: SocketAddr,
    runtime: tokio::runtime::Handle,
    proxy: EventLoopProxy<UserEvent>,
    // Rendering
    renderer: Option<WgpuRenderer>,
    frame_buffer: SharedFrame,
    // Input
    input_capture: InputCapture,
    input_tx: mpsc::UnboundedSender<InputEvent>,
    input_rx: Option<mpsc::UnboundedReceiver<InputEvent>>,
}

impl ApplicationHandler<UserEvent> for WlrdApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            let attrs = Window::default_attributes()
                .with_title("wlrd — Remote Display")
                .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 720.0));

            match event_loop.create_window(attrs) {
                Ok(window) => {
                    let window = Arc::new(window);
                    info!("Window created: {:?}", window.inner_size());
                    self.window = Some(window.clone());

                    // Initialize wgpu renderer
                    let renderer = {
                        let window_clone = window.clone();
                        self.runtime
                            .block_on(async { WgpuRenderer::new(window_clone).await })
                    };
                    match renderer {
                        Ok(r) => {
                            info!("wgpu renderer initialized");
                            self.renderer = Some(r);
                        }
                        Err(e) => {
                            error!("Failed to initialize wgpu renderer: {e}");
                        }
                    }

                    // Spawn async connection task
                    let server_addr = self.server_addr;
                    let frame_buffer = self.frame_buffer.clone();
                    let proxy = self.proxy.clone();
                    let input_rx = self.input_rx.take();
                    self.runtime.spawn(async move {
                        if let Err(e) =
                            connect_and_stream(server_addr, frame_buffer, proxy, input_rx).await
                        {
                            error!("Connection error: {e}");
                        }
                    });
                }
                Err(e) => {
                    error!("Failed to create window: {e}");
                    event_loop.exit();
                }
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: UserEvent) {
        // New frame available — request redraw
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let ts = current_timestamp_us();

        match event {
            WindowEvent::CloseRequested => {
                info!("Window close requested");
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                info!(width = size.width, height = size.height, "Window resized");
                self.input_capture
                    .set_window_size(size.width as u16, size.height as u16);
                if let Some(renderer) = &mut self.renderer {
                    let _ = renderer.resize(size.width, size.height);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let winit::keyboard::PhysicalKey::Code(key) = event.physical_key {
                    let scancode = key as u32;
                    let input_event = match event.state {
                        ElementState::Pressed => self.input_capture.key_down(scancode, ts),
                        ElementState::Released => self.input_capture.key_up(scancode, ts),
                    };
                    let _ = self.input_tx.send(input_event);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let ev = self
                    .input_capture
                    .mouse_move_abs(position.x, position.y, ts);
                let _ = self.input_tx.send(ev);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let linux_button = winit_button_to_linux(button);
                let pressed = state == ElementState::Pressed;
                let ev = self.input_capture.mouse_button(linux_button, pressed, ts);
                let _ = self.input_tx.send(ev);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (axis, value) = match delta {
                    winit::event::MouseScrollDelta::LineDelta(h, v) => {
                        if v.abs() > h.abs() {
                            (0u8, (v * 120.0) as f64)
                        } else {
                            (1u8, (h * 120.0) as f64)
                        }
                    }
                    winit::event::MouseScrollDelta::PixelDelta(p) => {
                        if p.y.abs() > p.x.abs() {
                            (0u8, p.y)
                        } else {
                            (1u8, p.x)
                        }
                    }
                };
                let ev = self.input_capture.scroll(axis, value, ts);
                let _ = self.input_tx.send(ev);
            }
            WindowEvent::RedrawRequested => {
                // Take latest frame and render it
                let frame = {
                    let mut lock = self.frame_buffer.lock().unwrap();
                    lock.take()
                };

                if let Some(frame) = frame {
                    if let Some(renderer) = &mut self.renderer {
                        renderer.upload_frame(&frame.rgba, frame.width, frame.height);
                        if let Err(e) = renderer.render_frame() {
                            warn!("Render error: {e}");
                        }
                    }
                } else if let Some(renderer) = &mut self.renderer {
                    // Re-present last frame if no new one
                    if let Err(e) = renderer.render_frame() {
                        debug!("Render (no new frame): {e}");
                    }
                }
            }
            _ => {}
        }
    }
}

/// Connect to server and start streaming.
async fn connect_and_stream(
    server_addr: SocketAddr,
    frame_buffer: SharedFrame,
    proxy: EventLoopProxy<UserEvent>,
    input_rx: Option<mpsc::UnboundedReceiver<InputEvent>>,
) -> anyhow::Result<()> {
    info!(%server_addr, "Connecting to server...");

    // Create QUIC client
    let client_ep = QuicTransport::client_endpoint("0.0.0.0:0".parse()?)?;
    let connection = client_ep.connect(server_addr, "wlrd-server")?.await?;

    info!("Connected to server");
    let mux = Arc::new(MultiplexedConnection::new(connection));

    // Open control stream
    let mux_ctrl = mux.clone();
    let control_task = tokio::spawn(async move {
        let (mut send, mut recv) = mux_ctrl.open_control().await?;
        info!("Control channel opened");

        // Send initial ping
        let ping = ControlMessage::ping(current_timestamp_us());
        let mut buf = bytes::BytesMut::new();
        ping.encode(&mut buf);
        send.write_all(&buf).await?;

        // Read control responses
        let mut read_buf = vec![0u8; 1024];
        loop {
            match recv.read(&mut read_buf).await? {
                Some(n) => {
                    let mut data = bytes::Bytes::copy_from_slice(&read_buf[..n]);
                    if let Ok(msg) = ControlMessage::decode(&mut data) {
                        debug!(?msg.ctrl_type, "Control message received");
                    }
                }
                None => break,
            }
        }
        Ok::<(), anyhow::Error>(())
    });

    // Accept video stream — decode and push to shared frame buffer
    let mux_video = mux.clone();
    let video_task = tokio::spawn(async move {
        let mut recv = mux_video.accept_video_recv().await?;
        info!("Video stream accepted");

        // Create both decoders: H.264 for real streams, Stub for RGBA passthrough
        let mut h264_decoder = SoftDecoder::new().ok();
        let mut stub_decoder = StubDecoder::new();
        if h264_decoder.is_some() {
            info!("H.264 decoder ready (OpenH264), with RGBA stub fallback");
        } else {
            info!("H.264 decoder unavailable, using RGBA stub only");
        }
        let mut frames_rendered = 0u64;

        loop {
            // Read frame header
            let mut header_buf = vec![0u8; VideoFrameHeader::WIRE_SIZE];
            if recv.read_exact(&mut header_buf).await.is_err() {
                info!("Video stream closed");
                break;
            }

            let header = VideoFrameHeader::decode(&mut bytes::Bytes::from(header_buf))?;

            // Read payload
            let mut payload = vec![0u8; header.payload_len as usize];
            if recv.read_exact(&mut payload).await.is_err() {
                break;
            }

            // Decode frame — auto-detect H.264 vs RGBA passthrough
            let is_stub = payload.len() > 8 && &payload[..8] == b"WLRDRGBA";
            let decode_result = if is_stub {
                stub_decoder.decode_packet(
                    &payload,
                    header.frame_seq,
                    header.capture_ts,
                    header.is_keyframe(),
                )
            } else if let Some(ref mut h264) = h264_decoder {
                h264.decode_packet(
                    &payload,
                    header.frame_seq,
                    header.capture_ts,
                    header.is_keyframe(),
                )
            } else {
                // No H.264 decoder, try stub anyway
                stub_decoder.decode_packet(
                    &payload,
                    header.frame_seq,
                    header.capture_ts,
                    header.is_keyframe(),
                )
            };

            match decode_result {
                Ok(Some(mut frame)) => {
                    // Use dimensions from header
                    if frame.width == 0 {
                        frame.width = header.width as u32;
                    }
                    if frame.height == 0 {
                        frame.height = header.height as u32;
                    }

                    if let DecodedFrameData::Rgba(rgba) = frame.data {
                        // Store in shared buffer for renderer
                        {
                            let mut lock = frame_buffer.lock().unwrap();
                            *lock = Some(FrameForRender {
                                rgba,
                                width: frame.width,
                                height: frame.height,
                            });
                        }
                        // Wake winit to render
                        let _ = proxy.send_event(UserEvent::FrameReady);

                        frames_rendered += 1;
                        if frames_rendered % 60 == 0 {
                            info!(frames = frames_rendered, "Frames decoded and queued");
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    warn!("Decode error: {e}");
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    });

    // Open input stream
    let mux_input = mux.clone();
    let input_task = tokio::spawn(async move {
        let mut send = mux_input.open_input_send().await?;
        info!("Input stream opened");

        if let Some(mut rx) = input_rx {
            while let Some(event) = rx.recv().await {
                let mut buf = bytes::BytesMut::with_capacity(InputEvent::WIRE_SIZE);
                event.encode(&mut buf);
                if send.write_all(&buf).await.is_err() {
                    info!("Input stream closed");
                    break;
                }
            }
        } else {
            // Keep stream alive
            tokio::time::sleep(tokio::time::Duration::from_secs(3600)).await;
        }
        Ok::<(), anyhow::Error>(())
    });

    // Wait for any task to complete
    tokio::select! {
        r = control_task => { info!("Control task ended: {r:?}"); }
        r = video_task => { info!("Video task ended: {r:?}"); }
        r = input_task => { info!("Input task ended: {r:?}"); }
    }

    mux.close("client shutdown");
    Ok(())
}

fn current_timestamp_us() -> u64 {
    use std::time::Instant;
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_micros() as u64
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| cli.log_level.parse().unwrap_or_default()),
        )
        .init();

    info!("wlrd-client starting");

    // Build tokio runtime
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let handle = runtime.handle().clone();

    // Create shared state
    let frame_buffer: SharedFrame = Arc::new(Mutex::new(None));

    // Input channel: winit → network task
    let (input_tx, input_rx) = mpsc::unbounded_channel::<InputEvent>();

    // Create winit event loop with custom UserEvent
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();

    let mut app = WlrdApp {
        window: None,
        server_addr: cli.server,
        runtime: handle,
        proxy,
        renderer: None,
        frame_buffer,
        input_capture: InputCapture::new(1280, 720),
        input_tx,
        input_rx: Some(input_rx),
    };

    event_loop.run_app(&mut app)?;

    info!("wlrd-client shut down");
    Ok(())
}
