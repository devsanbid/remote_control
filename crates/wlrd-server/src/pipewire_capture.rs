//! Real PipeWire screen capture via xdg-desktop-portal.
//!
//! This module connects a PipeWire stream to the portal's `node_id`
//! to receive real screen frames as SHM buffers.

use crossbeam_channel::Sender;
use pipewire as pw;
use pw::spa;
use std::cell::RefCell;
use std::rc::Rc;
use tracing::{debug, info, warn};

use crate::capture::{CapturedFrame, FrameData};

/// SPA video format IDs we care about.
mod spa_format {
    pub const BGRA: u32 = 8; // SPA_VIDEO_FORMAT_BGRA
    pub const BGRX: u32 = 6; // SPA_VIDEO_FORMAT_BGRx
    pub const RGBA: u32 = 4; // SPA_VIDEO_FORMAT_RGBA
    pub const RGBX: u32 = 2; // SPA_VIDEO_FORMAT_RGBx
    pub const RGB: u32 = 1; // SPA_VIDEO_FORMAT_RGB
}

/// Negotiated video format info.
#[derive(Debug, Clone, Default)]
struct VideoFormat {
    width: u32,
    height: u32,
    format: u32,
}

/// Run the PipeWire capture loop.
///
/// Blocks the calling thread and runs the PipeWire main loop.
/// Frames are sent through the crossbeam channel.
pub fn run_pipewire_capture(
    node_id: u32,
    tx: Sender<CapturedFrame>,
) -> Result<(), Box<dyn std::error::Error>> {
    info!(node_id, "Starting PipeWire capture stream");

    // Initialize PipeWire
    pw::init();

    // Create main loop (runs on this thread)
    let mainloop = pw::main_loop::MainLoop::new(None)?;
    let context = pw::context::Context::new(&mainloop)?;
    let core = context.connect(None)?;

    // Shared state
    let format_info: Rc<RefCell<VideoFormat>> = Rc::new(RefCell::new(VideoFormat::default()));
    let frame_seq: Rc<RefCell<u32>> = Rc::new(RefCell::new(0));

    // Create stream
    let stream = pw::stream::Stream::new(
        &core,
        "wlrd-capture",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    // Set up stream listeners
    let format_for_param = format_info.clone();
    let format_for_process = format_info.clone();
    let tx_clone = tx.clone();
    let seq_clone = frame_seq.clone();
    let loop_clone = mainloop.clone();

    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(|_, _, old, new| {
            info!("PipeWire stream state: {:?} -> {:?}", old, new);
        })
        .param_changed(move |_, _, id, pod| {
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            if let Some(pod) = pod {
                if let Some((width, height, format)) = parse_video_format(pod) {
                    let mut fmt = format_for_param.borrow_mut();
                    fmt.width = width;
                    fmt.height = height;
                    fmt.format = format;
                    info!(width, height, format, "PipeWire format negotiated");
                }
            }
        })
        .process(move |stream, _| {
            // Dequeue buffer
            if let Some(mut buffer) = stream.dequeue_buffer() {
                let datas = buffer.datas_mut();
                if datas.is_empty() {
                    return;
                }

                let data = &mut datas[0];
                let format = format_for_process.borrow().clone();

                // Skip if format not yet negotiated
                if format.width == 0 || format.height == 0 {
                    return;
                }

                // Get the chunk info first
                let chunk_size = data.chunk().size() as usize;
                let chunk_offset = data.chunk().offset() as usize;

                // Get the frame data
                if let Some(slice) = data.data() {
                    if chunk_size == 0 || chunk_offset + chunk_size > slice.len() {
                        return;
                    }

                    let pixel_data = &slice[chunk_offset..chunk_offset + chunk_size];

                    // Convert to RGBA if needed
                    let rgba =
                        convert_to_rgba(pixel_data, format.width, format.height, format.format);

                    let mut seq = seq_clone.borrow_mut();
                    let frame = CapturedFrame {
                        seq: *seq,
                        timestamp: current_timestamp_us(),
                        width: format.width,
                        height: format.height,
                        format: drm_format_from_spa(format.format),
                        modifier: 0,
                        data: FrameData::SharedMemory(rgba),
                    };

                    match tx_clone.try_send(frame) {
                        Ok(()) => {
                            if *seq % 300 == 0 {
                                debug!(seq = *seq, "PipeWire frame captured");
                            }
                        }
                        Err(crossbeam_channel::TrySendError::Full(_)) => {
                            debug!(seq = *seq, "Frame dropped (backpressure)");
                        }
                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                            info!("Channel closed, stopping PipeWire capture");
                            loop_clone.quit();
                            return;
                        }
                    }

                    *seq = seq.wrapping_add(1);
                }
            }
        })
        .register()?;

    // Connect stream to the portal's node_id
    // Empty params = accept any format the source provides
    stream.connect(
        spa::utils::Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut [],
    )?;

    info!("PipeWire main loop starting");
    mainloop.run();
    info!("PipeWire main loop exited");

    unsafe { pw::deinit() };
    Ok(())
}

/// Parse video format from a SPA pod.
///
/// Returns (width, height, format) if parseable.
fn parse_video_format(pod: &spa::pod::Pod) -> Option<(u32, u32, u32)> {
    let data = pod.as_bytes();

    if data.len() < 32 {
        return None;
    }

    let mut format: u32 = spa_format::BGRA;
    let mut width: u32 = 0;
    let mut height: u32 = 0;

    // Walk the Object pod body looking for known property keys
    let mut pos = 0;
    while pos + 16 <= data.len() {
        let key = u32::from_ne_bytes(data[pos..pos + 4].try_into().ok()?);
        let _flags = u32::from_ne_bytes(data[pos + 4..pos + 8].try_into().ok()?);
        let value_size = u32::from_ne_bytes(data[pos + 8..pos + 12].try_into().ok()?);
        let _value_type = u32::from_ne_bytes(data[pos + 12..pos + 16].try_into().ok()?);

        let value_start = pos + 16;
        let value_end = value_start + value_size as usize;

        if value_end > data.len() {
            break;
        }

        // SPA_FORMAT_VIDEO_format = 0x20001
        // SPA_FORMAT_VIDEO_size   = 0x20003
        if key == 0x20001 && value_size >= 4 {
            format = u32::from_ne_bytes(data[value_start..value_start + 4].try_into().ok()?);
        } else if key == 0x20003 && value_size >= 8 {
            width = u32::from_ne_bytes(data[value_start..value_start + 4].try_into().ok()?);
            height = u32::from_ne_bytes(data[value_start + 4..value_start + 8].try_into().ok()?);
        }

        // Advance: align to 8 bytes
        let aligned_size = (value_size as usize + 7) & !7;
        pos = value_start + aligned_size;
    }

    if width > 0 && height > 0 {
        Some((width, height, format))
    } else {
        warn!(
            "Could not parse video format from pod ({} bytes)",
            data.len()
        );
        None
    }
}

/// Convert pixel data to RGBA based on the SPA video format.
fn convert_to_rgba(data: &[u8], width: u32, height: u32, format: u32) -> Vec<u8> {
    let num_pixels = (width * height) as usize;
    let expected_rgba_size = num_pixels * 4;

    match format {
        spa_format::RGBA => {
            if data.len() >= expected_rgba_size {
                data[..expected_rgba_size].to_vec()
            } else {
                data.to_vec()
            }
        }
        spa_format::BGRA | spa_format::BGRX => {
            // BGRA/BGRx → RGBA: swap R and B channels
            let mut rgba = Vec::with_capacity(expected_rgba_size);
            for chunk in data.chunks_exact(4).take(num_pixels) {
                rgba.push(chunk[2]); // R
                rgba.push(chunk[1]); // G
                rgba.push(chunk[0]); // B
                rgba.push(255); // A
            }
            rgba
        }
        spa_format::RGBX => {
            let mut rgba = Vec::with_capacity(expected_rgba_size);
            for chunk in data.chunks_exact(4).take(num_pixels) {
                rgba.push(chunk[0]);
                rgba.push(chunk[1]);
                rgba.push(chunk[2]);
                rgba.push(255);
            }
            rgba
        }
        spa_format::RGB => {
            let mut rgba = Vec::with_capacity(expected_rgba_size);
            for chunk in data.chunks_exact(3).take(num_pixels) {
                rgba.push(chunk[0]);
                rgba.push(chunk[1]);
                rgba.push(chunk[2]);
                rgba.push(255);
            }
            rgba
        }
        _ => {
            warn!(format, "Unknown SPA video format, treating as RGBA");
            if data.len() >= expected_rgba_size {
                data[..expected_rgba_size].to_vec()
            } else {
                data.to_vec()
            }
        }
    }
}

/// Convert SPA video format to DRM format fourcc.
fn drm_format_from_spa(spa_fmt: u32) -> u32 {
    match spa_fmt {
        spa_format::RGBA => 0x34324241, // DRM_FORMAT_ABGR8888
        spa_format::BGRA => 0x34324152, // DRM_FORMAT_ARGB8888
        spa_format::RGBX => 0x34325842, // DRM_FORMAT_XBGR8888
        spa_format::BGRX => 0x34325258, // DRM_FORMAT_XRGB8888
        _ => 0x34324241,
    }
}

/// Get current timestamp in microseconds.
fn current_timestamp_us() -> u64 {
    use std::time::Instant;
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_micros() as u64
}
