//! Desktop capture through Windows.Graphics.Capture (works on hybrid-GPU laptops,
//! includes the mouse cursor).

use windows::core::{factory, Interface, Result};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{E_INVALIDARG, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIDevice, IDXGIFactory1, IDXGIOutput,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
}

fn outputs() -> Result<Vec<(IDXGIAdapter, IDXGIOutput)>> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut v = Vec::new();
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let adapter: IDXGIAdapter = adapter.cast()?;
            let mut o = 0;
            while let Ok(out) = adapter.EnumOutputs(o) {
                v.push((adapter.clone(), out));
                o += 1;
            }
            a += 1;
        }
        Ok(v)
    }
}

pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    let mut res = Vec::new();
    for (index, (adapter, out)) in outputs()?.into_iter().enumerate() {
        let desc = unsafe { out.GetDesc()? };
        let gpu = unsafe { adapter.GetDesc() }
            .map(|d| {
                let n = d.Description.iter().position(|&c| c == 0).unwrap_or(0);
                String::from_utf16_lossy(&d.Description[..n])
            })
            .unwrap_or_default();
        let n = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(0);
        let RECT { left, top, right, bottom } = desc.DesktopCoordinates;
        res.push(MonitorInfo {
            index,
            name: format!("{} on {}", String::from_utf16_lossy(&desc.DeviceName[..n]), gpu),
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        });
    }
    Ok(res)
}

/// Index of the monitor whose top-left corner is (0,0): the primary one.
pub fn primary_index() -> usize {
    outputs()
        .ok()
        .and_then(|o| {
            o.iter().position(|(_, out)| {
                unsafe { out.GetDesc() }
                    .map(|d| d.DesktopCoordinates.left == 0 && d.DesktopCoordinates.top == 0)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(0)
}

pub struct Capturer {
    monitor: usize,
    ctx: ID3D11DeviceContext,
    device: ID3D11Device,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    pub width: u32,
    pub height: u32,
}

pub enum Grab {
    /// Screen content copied into the caller's buffer.
    Frame,
    /// Nothing changed within the timeout.
    Timeout,
}

impl Capturer {
    pub fn new(monitor: usize) -> Result<Self> {
        let (_, output) = outputs()?.into_iter().nth(monitor).ok_or_else(|| {
            windows::core::Error::new(E_INVALIDARG, "monitor index out of range")
        })?;
        unsafe {
            let hmon = output.GetDesc()?.Monitor;
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForMonitor(hmon)?;
            let size = item.Size()?;

            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let (device, ctx) = (device.unwrap(), ctx.unwrap());
            let dxgi: IDXGIDevice = device.cast()?;
            let winrt_dev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_dev,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                3,
                size,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(true);
            let _ = session.SetIsBorderRequired(false); // not allowed everywhere; ignore
            session.StartCapture()?;
            Ok(Self {
                monitor,
                ctx,
                device,
                pool,
                session,
                staging: None,
                width: size.Width as u32,
                height: size.Height as u32,
            })
        }
    }

    pub fn monitor(&self) -> usize {
        self.monitor
    }

    fn staging_for(&mut self, w: u32, h: u32) -> Result<ID3D11Texture2D> {
        if let Some((t, sw, sh)) = &self.staging {
            if *sw == w && *sh == h {
                return Ok(t.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t))? };
        let t = t.unwrap();
        self.staging = Some((t.clone(), w, h));
        Ok(t)
    }

    /// Waits up to `timeout_ms` for a new frame; copies it as tightly packed BGRA
    /// (`width * height * 4` bytes) into `buf`. The frame size never changes after
    /// creation: if the screen mode changes the caller must create a new `Capturer`.
    pub fn grab(&mut self, timeout_ms: u32, buf: &mut Vec<u8>) -> Result<Grab> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
        let frame = loop {
            if let Ok(f) = self.pool.TryGetNextFrame() {
                break f;
            }
            if std::time::Instant::now() >= deadline {
                return Ok(Grab::Timeout);
            }
            std::thread::sleep(std::time::Duration::from_millis(4));
        };
        let size = frame.ContentSize()?;
        if size.Width as u32 != self.width || size.Height as u32 != self.height {
            return Err(windows::core::Error::new(E_INVALIDARG, "screen mode changed"));
        }
        unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let tex: ID3D11Texture2D = access.GetInterface()?;
            let mut td = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut td);
            if td.Width < self.width || td.Height < self.height {
                return Err(windows::core::Error::new(E_INVALIDARG, "unexpected frame size"));
            }
            let staging = self.staging_for(td.Width, td.Height)?;
            self.ctx.CopyResource(&staging, &tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let row = self.width as usize * 4;
            buf.resize(row * self.height as usize, 0);
            for y in 0..self.height as usize {
                let src = (m.pData as *const u8).add(y * m.RowPitch as usize);
                std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr().add(y * row), row);
            }
            self.ctx.Unmap(&staging, 0);
        }
        Ok(Grab::Frame)
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

// Created in the MTA and handed to exactly one capture thread.
unsafe impl Send for Capturer {}

