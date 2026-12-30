//! Windows Graphics Capture fallback for the approved, active user desktop.
//! Keep the system capture indicator. The viewer already renders the cursor.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, sync_channel},
    },
    time::Duration,
};
use windows::{
    Foundation::{IClosable, TypedEventHandler},
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{E_FAIL, S_OK},
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{Interface, Result, factory},
};

const BUFFERS: i32 = 3;

// WinRT frame leases and sessions must be closed even on a failed setup,
// display switch or texture query. Dropping the COM reference alone can defer it.
struct Close<T: Interface>(T);
impl<T: Interface> Drop for Close<T> {
    fn drop(&mut self) {
        if let Ok(resource) = self.0.cast::<IClosable>() {
            let _ = resource.Close();
        }
    }
}

pub(crate) struct Wgc {
    session: Close<GraphicsCaptureSession>,
    pool: Close<Direct3D11CaptureFramePool>,
    item: GraphicsCaptureItem,
    _device: Close<IDirect3DDevice>,
    arrived_token: Option<i64>,
    closed_token: Option<i64>,
    ready: Receiver<()>,
    closed: Arc<AtomicBool>,
}

impl Drop for Wgc {
    fn drop(&mut self) {
        if let Some(token) = self.closed_token {
            let _ = self.item.RemoveClosed(token);
        }
        if let Some(token) = self.arrived_token {
            let _ = self.pool.0.RemoveFrameArrived(token);
        }
        // Fields then close in declaration order, starting with the session.
    }
}

impl Wgc {
    pub(crate) fn new(
        device: &ID3D11Device,
        monitor: HMONITOR,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        if !GraphicsCaptureSession::IsSupported()? {
            return Err(E_FAIL.into());
        }
        let dxgi = device.cast::<IDXGIDevice>()?;
        let device = Close(unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?);
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor)? };
        let size = item.Size()?;
        if size.Width <= 0
            || size.Height <= 0
            || size.Width as u32 != width
            || size.Height as u32 != height
        {
            return Err(E_FAIL.into());
        }
        let pool = Close(Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device.0,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            BUFFERS,
            size,
        )?);
        let session = Close(pool.0.CreateCaptureSession(&item)?);
        let (wake, ready) = sync_channel(1);
        let closed = Arc::new(AtomicBool::new(false));
        let mut capture = Self {
            session,
            pool,
            item,
            _device: device,
            ready,
            closed: closed.clone(),
            arrived_token: None,
            closed_token: None,
        };
        // In-flight callbacks own only the signal, never a pointer to the session.
        let stop = wake.clone();
        capture.closed_token =
            Some(capture.item.Closed(&TypedEventHandler::new(move |_, _| {
                closed.store(true, Ordering::Release);
                let _ = stop.try_send(());
                Ok(())
            }))?);
        capture.arrived_token = Some(capture.pool.0.FrameArrived(&TypedEventHandler::new(
            move |_, _| {
                let _ = wake.try_send(());
                Ok(())
            },
        ))?);
        capture.session.0.SetIsCursorCaptureEnabled(false)?;
        capture.session.0.StartCapture()?;
        Ok(capture)
    }

    pub(crate) fn try_copy(
        &self,
        context: &ID3D11DeviceContext,
        staging: &ID3D11Texture2D,
        wait_ms: u32,
    ) -> Result<bool> {
        let _ = self.ready.try_recv();
        let frame = latest(
            || {
                if self.closed.load(Ordering::Acquire) {
                    return Err(E_FAIL.into());
                }
                self.pool.0.TryGetNextFrame().map(Close)
            },
            || {
                wait_ms > 0
                    && self
                        .ready
                        .recv_timeout(Duration::from_millis(wait_ms.into()))
                        .is_ok()
            },
        )?;
        let Some(frame) = frame else { return Ok(false) };
        let surface = frame.0.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?;
        let size = frame.0.ContentSize()?;
        // Both textures belong to this session's D3D device. The frame lease
        // remains alive until the copy is submitted to the immediate context.
        unsafe {
            let texture: ID3D11Texture2D = surface.GetInterface()?;
            let mut source = Default::default();
            let mut dest = Default::default();
            texture.GetDesc(&mut source);
            staging.GetDesc(&mut dest);
            if size.Width != dest.Width as i32
                || size.Height != dest.Height as i32
                || source.Width != dest.Width
                || source.Height != dest.Height
                || source.Format != dest.Format
                || self.closed.load(Ordering::Acquire)
            {
                return Err(E_FAIL.into());
            }
            context.CopyResource(staging, &texture);
        }
        Ok(true)
    }
}

// The projection returns Error::empty() for S_OK with a null COM object.
// Only that case means "no frame". Never swallow a closed pool or device loss.
fn latest<T>(
    mut read: impl FnMut() -> Result<T>,
    wait: impl FnOnce() -> bool,
) -> Result<Option<T>> {
    let mut next = || match read() {
        Err(e) if e.code() == S_OK => Ok(None),
        result => result.map(Some),
    };
    let mut frame = next()?;
    if frame.is_none() && wait() {
        frame = next()?;
    }
    if frame.is_some() {
        for _ in 1..BUFFERS {
            let Some(newer) = next()? else { break };
            frame = Some(newer);
        }
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Error;

    #[test]
    fn wait_once_then_drain_only_one_pool_and_propagate_device_loss() {
        let mut frames = [Err(Error::empty()), Ok(1), Ok(2), Ok(3), Ok(4)].into_iter();
        assert_eq!(latest(|| frames.next().unwrap(), || true).unwrap(), Some(3));
        assert_eq!(frames.next().unwrap().unwrap(), 4);
        let mut frames = [Ok(1), Err(E_FAIL.into())].into_iter();
        assert_eq!(
            latest(|| frames.next().unwrap(), || unreachable!())
                .unwrap_err()
                .code(),
            E_FAIL
        );
        assert_eq!(
            latest::<i32>(|| Err(Error::empty()), || false).unwrap(),
            None
        );
    }
}
