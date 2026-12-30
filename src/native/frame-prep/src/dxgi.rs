//! Per-stream Windows GPU resources. The host lends the writable bitmap only
//! when a new frame is ready. No COM pointer or mapped surface leaves Rust.
use crate::{
    gpu::{self, Op, Plane},
    wgc::Wgc,
};
use std::{ptr, slice, thread, time::Duration};
use windows::{
    Win32::{
        Foundation::E_FAIL,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::{Interface, Result},
};

enum Source {
    Duplication(IDXGIOutputDuplication),
    Graphics(Wgc),
}

pub struct Capture {
    source: Source,
    staging: ID3D11Texture2D,
    context: ID3D11DeviceContext,
    width: i32,
    height: i32,
    version: i64,
}

fn matches_output(output: &DXGI_OUTPUT_DESC, name: &[u16]) -> bool {
    let len = output
        .DeviceName
        .iter()
        .position(|&v| v == 0)
        .unwrap_or(output.DeviceName.len());
    &output.DeviceName[..len] == name
}

fn open(name: &[u16], width: u32, height: u32, allow_wgc: bool) -> Result<Option<Capture>> {
    // Both selectors are exact. A missing or rotated output falls back to GDI,
    // never to another monitor.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for a in 0.. {
            let adapter = match factory.EnumAdapters1(a) {
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                other => other?,
            };
            for o in 0.. {
                let output = match adapter.EnumOutputs(o) {
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    other => other?,
                };
                let desc = output.GetDesc()?;
                if !matches_output(&desc, name) {
                    continue;
                }
                if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                    return Ok(None);
                }
                let output: IDXGIOutput1 = output.cast()?;
                let (mut device, mut context) = (None, None);
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
                let device = device.ok_or(E_FAIL)?;
                let source = match output.DuplicateOutput(&device) {
                    Ok(dup) => Source::Duplication(dup),
                    Err(_) if allow_wgc => {
                        Source::Graphics(Wgc::new(&device, desc.Monitor, width, height)?)
                    }
                    Err(e) => return Err(e),
                };
                let mut staging = None;
                device.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: width,
                        Height: height,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        MipLevels: 1,
                        ArraySize: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Usage: D3D11_USAGE_STAGING,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut staging),
                )?;
                return Ok(Some(Capture {
                    source,
                    staging: staging.ok_or(E_FAIL)?,
                    context: context.ok_or(E_FAIL)?,
                    width: width as i32,
                    height: height as i32,
                    version: 0,
                }));
            }
        }
    }
    Ok(None)
}

/// Returns 1 for DXGI, 2 for WGC, 0 for an unsuitable output, -1 on failure.
/// # Safety
/// The caller lends a UTF-16 device name of `len` units and a writable handle
/// slot. Only the screen-sharing host can request WGC on an active user desktop.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_dxgi_open(
    name: *const u16,
    len: i32,
    width: i32,
    height: i32,
    allow_wgc: i32,
    handle: *mut *mut Capture,
) -> i32 {
    let Some(handle) = (unsafe { handle.as_mut() }) else {
        return -1;
    };
    *handle = ptr::null_mut();
    if name.is_null()
        || !(1..=32).contains(&len)
        || width <= 0
        || height <= 0
        || width.checked_mul(4).is_none()
        || !matches!(allow_wgc, 0 | 1)
    {
        return -1;
    }
    let name = unsafe { slice::from_raw_parts(name, len as usize) };
    match open(name, width as u32, height as u32, allow_wgc == 1) {
        Ok(Some(capture)) => {
            let method = if matches!(capture.source, Source::Graphics(_)) {
                2
            } else {
                1
            };
            *handle = Box::into_raw(Box::new(capture));
            method
        }
        Ok(None) => 0,
        Err(_) => -1,
    }
}

type BitmapStep = unsafe extern "system" fn(i32, u32, *mut *mut u8, *mut i32) -> i32;

impl Capture {
    fn acquire(&self, wait: u32, resource: &mut Option<IDXGIResource>) -> Result<i32> {
        match &self.source {
            Source::Graphics(wgc) => Ok(wgc.try_copy(&self.context, &self.staging, wait)? as i32),
            Source::Duplication(dup) => {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                match unsafe { dup.AcquireNextFrame(wait, &mut info, resource) } {
                    Ok(()) => Ok(if info.LastPresentTime == 0 { 2 } else { 1 }),
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(0),
                    Err(e) => Err(e),
                }
            }
        }
    }

    fn map(&self, resource: Option<&IDXGIResource>, plane: &mut Plane) -> Result<()> {
        unsafe {
            if matches!(self.source, Source::Duplication(_)) {
                let texture: ID3D11Texture2D = resource.ok_or(E_FAIL)?.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                if desc.Width != self.width as u32
                    || desc.Height != self.height as u32
                    || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                {
                    return Err(E_FAIL.into());
                }
                self.context.CopyResource(&self.staging, &texture);
            }
            let mut rows = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut rows))?;
            plane.data = rows.pData.cast();
            plane.pitch = rows.RowPitch as i32;
        }
        Ok(())
    }

    unsafe fn read(&mut self, step: BitmapStep, half: bool, wait_ms: u32) -> i32 {
        let mut resource = None;
        // gpu::read balances every successful Acquire and Map, including on
        // blank, mouse-only, invalid geometry and failed bitmap lock paths.
        unsafe {
            gpu::read(
                |op, wait, plane| {
                    match op {
                        Op::Acquire => return self.acquire(wait, &mut resource).unwrap_or(-1),
                        Op::Map => {
                            if step(op as i32, 0, &mut plane.data, &mut plane.pitch) != 1
                                || self.map(resource.as_ref(), plane).is_err()
                            {
                                return -1;
                            }
                        }
                        Op::Lock | Op::Unlock => {
                            return step(op as i32, 0, &mut plane.data, &mut plane.pitch);
                        }
                        Op::Unmap => self.context.Unmap(&self.staging, 0),
                        Op::Release => {
                            drop(resource.take());
                            if let Source::Duplication(dup) = &self.source
                                && dup.ReleaseFrame().is_err()
                            {
                                return -1;
                            }
                        }
                    }
                    1
                },
                self.width,
                self.height,
                matches!(self.source, Source::Graphics(_)),
                self.version != 0,
                half,
                wait_ms,
            )
        }
    }
}

/// # Safety
/// The caller serializes access to its live handle. The synchronous callback
/// does not unwind or re-enter. Lock lends a distinct bitmap of the negotiated
/// dimensions (halved if requested) until Unlock.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_dxgi_read(
    handle: *mut Capture,
    step: Option<BitmapStep>,
    half: i32,
    wait_ms: u32,
) -> i64 {
    let (Some(capture), Some(step)) = (unsafe { handle.as_mut() }, step) else {
        return -1;
    };
    if !matches!(half, 0 | 1)
        || (half == 1 && (capture.width | capture.height) & 1 != 0)
        || wait_ms > i32::MAX as u32
    {
        return -1;
    }
    let mut result = unsafe { capture.read(step, half == 1, wait_ms) };
    if result == 0 && capture.version == 0 {
        // A driver can initially supply a transparent surface. Release it and
        // wait one compositor interval before making one fresh acquisition.
        thread::sleep(Duration::from_millis(20));
        result = unsafe { capture.read(step, half == 1, wait_ms) };
    }
    match result {
        1 => capture.version += 1,
        0 => (),
        _ => return -1,
    }
    capture.version
}

/// # Safety
/// Close the owned handle once, with no reads still active.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn rd_dxgi_close(handle: *mut Capture) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "opt-in local GPU test on an unlocked desktop, no pixel export"]
    fn live_wgc_surface() -> Result<()> {
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { RoUninitialize() }
            }
        }
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            let _apartment = Apartment;
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let adapter = factory.EnumAdapters1(0)?;
            let desc = adapter.EnumOutputs(0)?.GetDesc()?;
            // The test runner doesn't carry the viewer's per-monitor DPI manifest.
            use windows_sys::Win32::Graphics::Gdi::{
                DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
            };
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            assert_ne!(
                EnumDisplaySettingsW(desc.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode),
                0
            );
            let (width, height) = (mode.dmPelsWidth, mode.dmPelsHeight);
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.ok_or(E_FAIL)?;
            let mut staging = None;
            device.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    MipLevels: 1,
                    ArraySize: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut staging),
            )?;
            let session = Wgc::new(&device, desc.Monitor, width, height)?;
            assert!(session.try_copy(&context.ok_or(E_FAIL)?, &staging.ok_or(E_FAIL)?, 1500)?);
            Ok(())
        }
    }

    #[test]
    fn exact_output_name_and_invalid_open_never_select_another_display() {
        let name: Vec<_> = r"\\.\DISPLAY12".encode_utf16().collect();
        let mut desc = DXGI_OUTPUT_DESC::default();
        desc.DeviceName[..name.len()].copy_from_slice(&name);
        assert!(matches_output(&desc, &name));
        assert!(!matches_output(&desc, &name[..name.len() - 1]));
        let mut handle = ptr::dangling_mut();
        assert_eq!(
            unsafe { rd_dxgi_open(name.as_ptr(), name.len() as i32, 0, 100, 1, &mut handle) },
            -1
        );
        assert!(handle.is_null());
    }
}
