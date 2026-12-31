//! Per-stream Windows GPU resources. The host lends the writable bitmap only
//! when a new frame is ready. No COM pointer or mapped surface leaves Rust.
use crate::{
    gpu::{self, Op, Plane},
    wgc::Wgc,
};
use std::{thread, time::Duration};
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

    pub(crate) fn for_monitor(name: &[u16], width: i32, height: i32) -> Option<Self> {
        if name.is_empty() || width <= 0 || height <= 0 {
            return None;
        }
        open(name, width as u32, height as u32, true).ok().flatten()
    }

    pub(crate) fn sample(&mut self, pixels: &mut [u8]) -> Option<bool> {
        let stride = self.width.checked_mul(4)?;
        let size = stride.checked_mul(self.height)? as usize;
        if pixels.len() != size {
            return None;
        }
        // The output vector is private to the capture thread. Never lend its
        // address past this transaction or while a view is being encoded.
        let mut result = self.read_into(pixels, stride);
        if result == 0 && self.version == 0 {
            // Some drivers report an empty first compositor surface.
            thread::sleep(Duration::from_millis(20));
            result = self.read_into(pixels, stride);
        }
        match result {
            1 => {
                self.version += 1;
                Some(true)
            }
            0 if self.version > 0 => Some(false),
            _ => None,
        }
    }

    fn read_into(&mut self, pixels: &mut [u8], stride: i32) -> i32 {
        let mut resource = None;
        // gpu::read balances every successful Acquire and Map, including on
        // blank, mouse-only, invalid geometry and failed bitmap lock paths.
        unsafe {
            gpu::read(
                |op, wait, plane| {
                    match op {
                        Op::Acquire => return self.acquire(wait, &mut resource).unwrap_or(-1),
                        Op::Map => {
                            if self.map(resource.as_ref(), plane).is_err() {
                                return -1;
                            }
                        }
                        Op::Lock => {
                            plane.data = pixels.as_mut_ptr();
                            plane.pitch = stride;
                        }
                        Op::Unlock => {}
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
                false,
                0,
            )
        }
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
        assert!(Capture::for_monitor(&name, 0, 100).is_none());
    }
}
