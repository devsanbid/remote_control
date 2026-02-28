//! DXGI Desktop Duplication capture backend for Windows.
//!
//! Uses IDXGIOutputDuplication to capture the primary display at up to
//! 60fps with minimal CPU overhead. Frames are delivered as BGRA and
//! converted to RGBA for the encode pipeline.
//!
//! ## API Flow
//!
//! ```text
//! D3D11CreateDevice → IDXGIDevice → IDXGIAdapter → IDXGIOutput1
//! → DuplicateOutput → AcquireNextFrame → MapSubresource → BGRA pixels
//! ```

#![cfg(target_os = "windows")]

use crossbeam_channel::Sender;
use std::mem;
use std::ptr;
use tracing::{debug, error, info, warn};

use windows::{
    Win32::Graphics::{
        Direct3D::D3D_DRIVER_TYPE_HARDWARE,
        Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
            ID3D11DeviceContext, ID3D11Texture2D,
        },
        Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        Dxgi::{
            DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter,
            IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication,
        },
    },
    core::Interface,
};

use crate::capture::{CapturedFrame, FrameData};

/// Run the DXGI Desktop Duplication capture loop.
///
/// This function blocks the calling thread and continuously captures
/// screen frames using the Windows Desktop Duplication API.
pub fn run_dxgi_capture(tx: Sender<CapturedFrame>) {
    info!("Starting DXGI Desktop Duplication capture");

    match run_dxgi_capture_inner(&tx) {
        Ok(()) => info!("DXGI capture ended normally"),
        Err(e) => error!("DXGI capture failed: {e}"),
    }
}

fn run_dxgi_capture_inner(tx: &Sender<CapturedFrame>) -> anyhow::Result<()> {
    // Create D3D11 device
    let (device, context) = create_d3d11_device()?;
    info!("D3D11 device created");

    // Get DXGI output duplication for primary monitor
    let (duplication, width, height) = create_output_duplication(&device)?;
    info!(width, height, "DXGI output duplication ready");

    // Create staging texture for CPU readback
    let staging_texture = create_staging_texture(&device, width, height)?;

    let mut seq: u32 = 0;

    loop {
        // Acquire next frame (100ms timeout)
        let frame_result = unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            duplication.AcquireNextFrame(100, &mut frame_info, &mut resource)
        };

        match frame_result {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                // No new frame, try again
                continue;
            }
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                warn!("DXGI access lost (desktop switch?), exiting");
                break;
            }
            Err(e) => {
                error!("AcquireNextFrame failed: {e}");
                std::thread::sleep(std::time::Duration::from_millis(16));
                continue;
            }
        }

        // Get the acquired frame as a texture
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        if let Err(e) = unsafe { duplication.AcquireNextFrame(0, &mut frame_info, &mut resource) } {
            // We already acquired above, this path handles re-acquire
            let _ = unsafe { duplication.ReleaseFrame() };
            continue;
        }

        if let Some(resource) = resource {
            // Cast to ID3D11Texture2D
            if let Ok(texture) = resource.cast::<ID3D11Texture2D>() {
                // Copy to staging texture
                unsafe {
                    context.CopyResource(&staging_texture, &texture);
                }

                // Map staging texture to read pixels
                if let Ok(rgba) = read_staging_texture(&context, &staging_texture, width, height) {
                    let frame = CapturedFrame {
                        seq,
                        timestamp: current_timestamp_us(),
                        width,
                        height,
                        format: 0x34324241, // DRM_FORMAT_ABGR8888
                        modifier: 0,
                        data: FrameData::SharedMemory(rgba),
                    };

                    match tx.try_send(frame) {
                        Ok(()) => {
                            if seq % 300 == 0 {
                                debug!(seq, "DXGI frame captured");
                            }
                        }
                        Err(crossbeam_channel::TrySendError::Full(_)) => {
                            debug!(seq, "Frame dropped (backpressure)");
                        }
                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                            info!("Channel closed, stopping DXGI capture");
                            let _ = unsafe { duplication.ReleaseFrame() };
                            break;
                        }
                    }
                    seq = seq.wrapping_add(1);
                }
            }
        }

        // Release the frame back to DXGI
        let _ = unsafe { duplication.ReleaseFrame() };
    }

    Ok(())
}

/// Create a D3D11 device with BGRA support.
fn create_d3d11_device() -> anyhow::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;

    unsafe {
        D3D11CreateDevice(
            None, // Default adapter
            D3D_DRIVER_TYPE_HARDWARE,
            None, // No software rasterizer
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None, // Default feature levels
            7,    // D3D11 SDK version
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }

    Ok((
        device.ok_or_else(|| anyhow::anyhow!("D3D11 device creation returned None"))?,
        context.ok_or_else(|| anyhow::anyhow!("D3D11 context creation returned None"))?,
    ))
}

/// Create an IDXGIOutputDuplication for the primary monitor.
///
/// Returns (duplication, width, height).
fn create_output_duplication(
    device: &ID3D11Device,
) -> anyhow::Result<(IDXGIOutputDuplication, u32, u32)> {
    // Get DXGI device → adapter → output
    let dxgi_device: IDXGIDevice = device.cast()?;
    let adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter()? };

    // Get primary output (index 0)
    let output = unsafe { adapter.EnumOutputs(0)? };
    let output1: IDXGIOutput1 = output.cast()?;

    // Get output description for dimensions
    let desc = unsafe { output1.GetDesc()? };
    let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32;
    let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32;

    // Create duplication
    let duplication = unsafe { output1.DuplicateOutput(device)? };

    Ok((duplication, width, height))
}

/// Create a staging texture for CPU readback.
fn create_staging_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> anyhow::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: Default::default(),
        CPUAccessFlags: D3D11_CPU_ACCESS_READ,
        MiscFlags: Default::default(),
    };

    let mut texture = None;
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
    }

    texture.ok_or_else(|| anyhow::anyhow!("CreateTexture2D returned None"))
}

/// Read pixels from a mapped staging texture and convert BGRA → RGBA.
fn read_staging_texture(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> anyhow::Result<Vec<u8>> {
    let mapped = unsafe { context.Map(texture, 0, D3D11_MAP_READ, 0)? };

    let num_pixels = (width * height) as usize;
    let mut rgba = Vec::with_capacity(num_pixels * 4);

    let row_pitch = mapped.RowPitch as usize;
    let data_ptr = mapped.pData as *const u8;

    for y in 0..height as usize {
        let row_start = unsafe { data_ptr.add(y * row_pitch) };
        for x in 0..width as usize {
            let pixel = unsafe { row_start.add(x * 4) };
            // BGRA → RGBA
            rgba.push(unsafe { *pixel.add(2) }); // R
            rgba.push(unsafe { *pixel.add(1) }); // G
            rgba.push(unsafe { *pixel.add(0) }); // B
            rgba.push(255); // A (force opaque)
        }
    }

    unsafe { context.Unmap(texture, 0) };

    Ok(rgba)
}

/// Get current timestamp in microseconds.
fn current_timestamp_us() -> u64 {
    use std::time::Instant;
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(Instant::now);
    start.elapsed().as_micros() as u64
}
