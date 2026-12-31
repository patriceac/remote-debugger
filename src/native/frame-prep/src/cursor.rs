//! The shared pointer thread owns both its overlay and DirectComposition tree.
use windows::{
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HWND},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            DirectComposition::*,
            Dxgi::{Common::*, *},
        },
    },
    core::{Interface, Result},
};

pub struct Cursor {
    chain: Option<IDXGISwapChain1>,
    visual: IDCompositionVisual,
    _target: IDCompositionTarget,
    composition: IDCompositionDevice,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    size: (u32, u32),
}

pub(crate) fn create(window: HWND) -> Result<Cursor> {
    if window.is_invalid() {
        return Err(E_INVALIDARG.into());
    }
    unsafe {
        let open = |driver| -> Result<_> {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                driver,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            Ok((device.ok_or(E_FAIL)?, context.ok_or(E_FAIL)?))
        };
        let (device, context) =
            open(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| open(D3D_DRIVER_TYPE_WARP))?;
        let composition: IDCompositionDevice =
            DCompositionCreateDevice(&device.cast::<IDXGIDevice>()?)?;
        let target = composition.CreateTargetForHwnd(window, true)?;
        let visual = composition.CreateVisual()?;
        target.SetRoot(&visual)?;
        Ok(Cursor {
            chain: None,
            visual,
            _target: target,
            composition,
            context,
            device,
            size: (0, 0),
        })
    }
}

fn description(width: u32, height: u32) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        ..Default::default()
    }
}

impl Cursor {
    fn buffers(&mut self, w: u32, h: u32) -> Result<()> {
        unsafe {
            if let Some(chain) = &self.chain {
                if self.size != (w, h) {
                    chain.ResizeBuffers(
                        2,
                        w,
                        h,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )?;
                }
            } else {
                let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
                let chain = factory.CreateSwapChainForComposition(
                    &self.device,
                    &description(w, h),
                    None,
                )?;
                self.visual.SetContent(&chain)?;
                self.composition.Commit()?;
                self.chain = Some(chain);
            }
        }
        self.size = (w, h);
        Ok(())
    }
}

impl Cursor {
    pub(crate) fn present(&mut self, pixels: &[u8], width: u32, height: u32) -> Result<()> {
        if width == 0
            || height == 0
            || width > 16384
            || height > 16384
            || pixels.len() != (width * height * 4) as usize
        {
            return Err(E_INVALIDARG.into());
        }
        self.buffers(width, height)?;
        let chain = self.chain.as_ref().ok_or(E_FAIL)?;
        // UpdateSubresource copies all rows before the supplied slice expires.
        unsafe {
            let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
            self.context
                .UpdateSubresource(&buffer, 0, None, pixels.as_ptr().cast(), width * 4, 0);
            chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_keeps_pixel_alpha_and_rejects_missing_overlay() {
        let d = description(310, 135);
        assert_eq!((d.Width, d.Height, d.BufferCount), (310, 135, 2));
        assert_eq!(d.Format, DXGI_FORMAT_B8G8R8A8_UNORM);
        assert_eq!(d.AlphaMode, DXGI_ALPHA_MODE_PREMULTIPLIED);
        assert_eq!(d.SwapEffect, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL);
        assert_eq!(create(HWND::default()).err().unwrap().code(), E_INVALIDARG);
    }
}
