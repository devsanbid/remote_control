//! GPU-accelerated frame rendering using wgpu.
//!
//! Renders decoded video frames to a window surface using a full-screen
//! textured quad. This provides GPU-accelerated presentation with
//! configurable present modes for latency vs. tearing tradeoffs.
//!
//! ## Pipeline
//!
//! ```text
//! RGBA pixels → wgpu::Texture → Bind Group → Full-screen Quad → Surface
//! ```
//!
//! ## Present Modes
//!
//! | Mode | Latency | Tearing | Use Case |
//! |------|---------|---------|----------|
//! | Immediate | Lowest (~0.5ms) | Possible | LAN gaming |
//! | Mailbox | Low (~1 frame) | None | General use |
//! | Fifo | High (VSync) | None | Not recommended |

use std::sync::Arc;
use tracing::{info, warn};
use winit::window::Window;

use crate::decode::DecodedFrame;
use crate::render::{PresentStats, RenderError, Renderer};

/// WGSL shader for full-screen textured quad.
const SHADER_SOURCE: &str = r#"
// Vertex shader — generates a full-screen triangle (no vertex buffer needed)
struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) tex_coord: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOutput {
    // Full-screen triangle trick: 3 vertices cover the entire screen
    var out: VertexOutput;
    let x = f32(i32(vertex_index) / 2) * 4.0 - 1.0;
    let y = f32(i32(vertex_index) % 2) * 4.0 - 1.0;
    out.position = vec4<f32>(x, y, 0.0, 1.0);
    // Flip Y for correct orientation (top-left origin)
    out.tex_coord = vec2<f32>((x + 1.0) / 2.0, 1.0 - (y + 1.0) / 2.0);
    return out;
}

// Fragment shader — sample the video texture
@group(0) @binding(0) var video_texture: texture_2d<f32>;
@group(0) @binding(1) var video_sampler: sampler;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(video_texture, video_sampler, in.tex_coord);
}
"#;

/// wgpu-based frame renderer.
pub struct WgpuRenderer {
    /// wgpu device
    device: wgpu::Device,
    /// wgpu command queue
    queue: wgpu::Queue,
    /// Window surface
    surface: wgpu::Surface<'static>,
    /// Surface configuration
    surface_config: wgpu::SurfaceConfiguration,
    /// Render pipeline
    pipeline: wgpu::RenderPipeline,
    /// Texture bind group layout
    bind_group_layout: wgpu::BindGroupLayout,
    /// Current video texture (recreated on resolution change)
    video_texture: Option<wgpu::Texture>,
    /// Current bind group (recreated with texture)
    bind_group: Option<wgpu::BindGroup>,
    /// Sampler for the video texture
    sampler: wgpu::Sampler,
    /// Presentation statistics
    stats: PresentStats,
    /// Video dimensions
    video_width: u32,
    video_height: u32,
}

impl WgpuRenderer {
    /// Create a new wgpu renderer for the given window.
    pub async fn new(window: Arc<Window>) -> Result<Self, RenderError> {
        let size = window.inner_size();

        // Create wgpu instance
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });

        // Create surface
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| RenderError::Init(format!("surface creation failed: {e}")))?;

        // Request adapter
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .ok_or_else(|| RenderError::Init("no suitable GPU adapter found".into()))?;

        info!(
            adapter = adapter.get_info().name,
            backend = ?adapter.get_info().backend,
            "GPU adapter selected"
        );

        // Request device
        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("wlrd-renderer"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    memory_hints: wgpu::MemoryHints::Performance,
                },
                None,
            )
            .await
            .map_err(|e| RenderError::Init(format!("device request failed: {e}")))?;

        // Configure surface
        let surface_caps = surface.get_capabilities(&adapter);
        let format = surface_caps
            .formats
            .iter()
            .find(|f| f.is_srgb())
            .copied()
            .unwrap_or(surface_caps.formats[0]);

        // Prefer Immediate present mode for lowest latency
        let present_mode = if surface_caps
            .present_modes
            .contains(&wgpu::PresentMode::Immediate)
        {
            info!("Using Immediate present mode (lowest latency, possible tearing)");
            wgpu::PresentMode::Immediate
        } else if surface_caps
            .present_modes
            .contains(&wgpu::PresentMode::Mailbox)
        {
            info!("Using Mailbox present mode (low latency, no tearing)");
            wgpu::PresentMode::Mailbox
        } else {
            info!("Using Fifo present mode (VSync)");
            wgpu::PresentMode::Fifo
        };

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 1, // Minimize present queue depth
        };
        surface.configure(&device, &surface_config);

        // Create shader module
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
        });

        // Create bind group layout (texture + sampler)
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video_bind_group_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        // Create pipeline layout
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video_pipeline_layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        // Create render pipeline
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[], // No vertex buffer — full-screen triangle trick
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        // Create sampler (bilinear filtering for scaling)
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        info!(
            "{}x{} wgpu renderer ready (format: {format:?}, present: {present_mode:?})",
            size.width, size.height
        );

        Ok(Self {
            device,
            queue,
            surface,
            surface_config,
            pipeline,
            bind_group_layout,
            video_texture: None,
            bind_group: None,
            sampler,
            stats: PresentStats::default(),
            video_width: 0,
            video_height: 0,
        })
    }

    /// Upload RGBA pixel data to the GPU texture.
    pub fn upload_frame(&mut self, rgba: &[u8], width: u32, height: u32) {
        // Recreate texture if dimensions changed
        if self.video_width != width || self.video_height != height {
            self.create_video_texture(width, height);
        }

        if let Some(ref texture) = self.video_texture {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    /// Create (or recreate) the video texture and bind group.
    fn create_video_texture(&mut self, width: u32, height: u32) {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("video_texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("video_bind_group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        self.video_texture = Some(texture);
        self.bind_group = Some(bind_group);
        self.video_width = width;
        self.video_height = height;

        info!(width, height, "Video texture created/resized");
    }

    /// Render the current video texture to the surface.
    pub fn render_frame(&mut self) -> Result<(), RenderError> {
        let bind_group = match &self.bind_group {
            Some(bg) => bg,
            None => return Ok(()), // No frame uploaded yet
        };

        let output = self.surface.get_current_texture().map_err(|e| match e {
            wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated => {
                self.surface.configure(&self.device, &self.surface_config);
                RenderError::SwapchainLost
            }
            wgpu::SurfaceError::OutOfMemory => RenderError::DeviceLost,
            e => RenderError::Present(format!("{e}")),
        })?;

        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("video_render_encoder"),
            });

        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video_render_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });

            render_pass.set_pipeline(&self.pipeline);
            render_pass.set_bind_group(0, bind_group, &[]);
            render_pass.draw(0..3, 0..1); // Full-screen triangle (3 vertices)
        }

        self.queue.submit(std::iter::once(encoder.finish()));
        output.present();

        self.stats.frames_presented += 1;
        Ok(())
    }
}

impl Renderer for WgpuRenderer {
    fn present_frame(&mut self, frame: &DecodedFrame) -> Result<(), RenderError> {
        match &frame.data {
            crate::decode::DecodedFrameData::Rgba(rgba) => {
                self.upload_frame(rgba, frame.width, frame.height);
                self.render_frame()?;
            }
            crate::decode::DecodedFrameData::GpuTexture { .. } => {
                // Future: zero-copy GPU texture import
                warn!("GPU texture import not yet implemented, skipping frame");
            }
            crate::decode::DecodedFrameData::Stub => {
                // Nothing to render
            }
        }
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        if width > 0 && height > 0 {
            self.surface_config.width = width;
            self.surface_config.height = height;
            self.surface.configure(&self.device, &self.surface_config);
            info!(width, height, "Surface resized");
        }
        Ok(())
    }

    fn stats(&self) -> PresentStats {
        self.stats.clone()
    }
}
