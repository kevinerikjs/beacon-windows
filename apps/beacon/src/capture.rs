//! Screen capture with Windows.Graphics.Capture: the primary monitor or one window. The cursor
//! is included unless every signed-in session is a Beacon viewer, which draws its own (see
//! `Capture::set_cursor`).
//! Frames arrive on a capture thread whenever the screen changes; each is copied out of the
//! GPU into a BGRA buffer and kept as the latest frame. The encoder thread takes it from there.
//! Needs the signed-in desktop session (not session 0).
//!
//! Each capture keeps a `Health` record (frame times, errors, the item closing) and its
//! Direct3D device, which `capture_watchdog` reads to restart a dead capture (BEAM-151).

use crate::capture_watchdog::{self, Snapshot};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::core::{factory, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::core::BOOL;
use windows::Win32::Foundation::{HMODULE, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW,
    MonitorFromPoint, ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HALFTONE, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// Tightly packed BGRA, `width * 4` bytes per row.
    pub bgra: Arc<Vec<u8>>,
    /// Increases with every new frame.
    pub sequence: u64,
}

#[derive(Default)]
pub struct Latest {
    pub frame: Mutex<Option<Frame>>,
}

/// The WinRT Direct3D device is agile (usable from any thread); the crate just can't say so.
struct AgileDevice(IDirect3DDevice);
unsafe impl Send for AgileDevice {}
unsafe impl Sync for AgileDevice {}
impl AgileDevice {
    // A method, so closures capture the whole wrapper rather than the field inside it.
    fn device(&self) -> &IDirect3DDevice {
        &self.0
    }
}

/// Frame sequence numbers run on across captures, so a restarted capture's first frame is
/// never mistaken for one the encoder already sent.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// Each capture's number, so a late event from a replaced capture changes nothing.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// What the capture thread reports for the watchdog.
pub struct Health {
    started: Instant,
    last_frame: Mutex<Option<Instant>>,
    last_seq: AtomicU64,
    /// The first error that ended capture (device lost, or `ERRORS_IN_ROW` frame errors).
    failed: Mutex<Option<String>>,
    errors_in_row: AtomicU32,
    /// The capture item closed (its window or display went away).
    closed: AtomicBool,
    /// Test builds: frames arrive but are dropped, as if capture had stalled.
    stall: AtomicBool,
    /// Test builds: report the device as lost.
    lose_device: AtomicBool,
}

impl Health {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last_frame: Mutex::new(None),
            last_seq: AtomicU64::new(0),
            failed: Mutex::new(None),
            errors_in_row: AtomicU32::new(0),
            closed: AtomicBool::new(false),
            stall: AtomicBool::new(false),
            lose_device: AtomicBool::new(false),
        }
    }

    fn frame_error(&self, e: &windows::core::Error) {
        let lost = capture_watchdog::is_device_lost(e.code().0);
        let n = self.errors_in_row.fetch_add(1, Ordering::Relaxed) + 1;
        if lost || n >= capture_watchdog::ERRORS_IN_ROW {
            let mut f = self.failed.lock().unwrap();
            if f.is_none() {
                log::error!("capture: frame error {e} ({}){}", e.code(), if lost { ", the device is lost" } else { "" });
                *f = Some(e.to_string());
            }
        } else if n == 1 {
            log::warn!("capture: frame error {e} ({})", e.code());
        }
    }
}

pub struct Capture {
    _pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: ID3D11Device,
    health: Arc<Health>,
    generation: u64,
    window: Option<u32>,
    /// The captured display's device name in display mode.
    monitor: Option<String>,
}

impl Capture {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The window being captured, None for a display.
    pub fn window(&self) -> Option<u32> {
        self.window
    }

    /// How this capture is doing, for the watchdog.
    pub fn snapshot(&self, sessions: usize) -> Snapshot {
        let h = &self.health;
        let device_lost = h.lose_device.load(Ordering::Relaxed) || unsafe { self.device.GetDeviceRemovedReason() }.is_err();
        let target_gone = match (self.window, &self.monitor) {
            (Some(id), _) => !crate::windows_list::is_window(id),
            (None, Some(name)) => !monitors().iter().any(|m| &m.name == name),
            (None, None) => false,
        };
        let since = h.last_frame.lock().unwrap().unwrap_or(h.started);
        Snapshot {
            sessions,
            running: true,
            frame_seq: h.last_seq.load(Ordering::Relaxed),
            frame_age: since.elapsed(),
            device_lost,
            failed: h.failed.lock().unwrap().is_some() || h.closed.load(Ordering::Relaxed),
            target_gone,
        }
    }

    /// A fingerprint of a small GDI copy of what this capture shows on screen, for the
    /// watchdog's stall check (see `screen_fingerprint`).
    pub fn screen_fingerprint(&self) -> Option<u64> {
        let rect = match self.window {
            Some(id) => crate::windows_list::unobstructed_bounds(id)?,
            None => monitors().into_iter().find(|m| Some(&m.name) == self.monitor.as_ref())?.rect,
        };
        screen_fingerprint(rect)
    }

    /// Test builds: what `dev-capture.txt` asks for. `stall` drops every frame, `close` ends
    /// the capture session (Windows.Graphics.Capture stops delivering), `lost` reports the
    /// Direct3D device as lost.
    #[cfg_attr(not(feature = "dev-harness"), allow(dead_code))]
    pub fn simulate(&self, what: &str) {
        match what {
            "stall" => self.health.stall.store(true, Ordering::SeqCst),
            "close" => {
                let _ = self.session.Close();
            }
            "lost" => self.health.lose_device.store(true, Ordering::SeqCst),
            _ => {}
        }
        log::warn!("TEST BUILD: simulating a capture failure: {what}");
    }

    /// Includes the cursor in the captured picture or leaves it out. Takes effect on the live
    /// session from the next frame.
    pub fn set_cursor(&self, on: bool) {
        if let Err(e) = self.session.SetIsCursorCaptureEnabled(on) {
            log::warn!("cursor capture could not be turned {}: {e}", if on { "on" } else { "off" });
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
    }
}

pub struct Monitor {
    pub handle: HMONITOR,
    /// Device name, e.g. \\.\DISPLAY2: stable across restarts, used to remember the choice.
    pub name: String,
    pub rect: (i32, i32, i32, i32),
    pub primary: bool,
}

unsafe extern "system" fn collect_monitor(handle: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> BOOL {
    let out = &mut *(data.0 as *mut Vec<Monitor>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let r = info.monitorInfo.rcMonitor;
        let len = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
        out.push(Monitor {
            handle,
            name: String::from_utf16_lossy(&info.szDevice[..len]),
            rect: (r.left, r.top, r.right - r.left, r.bottom - r.top),
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    true.into()
}

/// Every display, primary first.
pub fn monitors() -> Vec<Monitor> {
    let mut out: Vec<Monitor> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut out as *mut _ as isize));
    }
    out.sort_by_key(|m| !m.primary);
    out
}

/// The display Beacon streams: the one chosen in the tray, else the primary one.
pub fn selected_monitor() -> Option<Monitor> {
    let all = monitors();
    let chosen = crate::state::display_name();
    let i = all.iter().position(|m| Some(&m.name) == chosen.as_ref()).unwrap_or(0);
    all.into_iter().nth(i)
}

/// The streamed display's rectangle in virtual-desktop pixels (left, top, width, height).
pub fn primary_monitor_rect() -> (i32, i32, i32, i32) {
    selected_monitor().map(|m| m.rect).unwrap_or_else(|| unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let r = info.rcMonitor;
        (r.left, r.top, r.right - r.left, r.bottom - r.top)
    })
}

fn create_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let try_type = |t: D3D_DRIVER_TYPE| -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(None, t, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
        }
        Ok((device.unwrap(), context.unwrap()))
    };
    try_type(D3D_DRIVER_TYPE_HARDWARE).or_else(|e| {
        log::warn!("no hardware D3D11 device ({e}), using WARP");
        try_type(D3D_DRIVER_TYPE_WARP)
    })
}

/// Probe size: small enough to read once a second, big enough that a caret or a clock digit
/// changes it (HALFTONE averages each block rather than sampling one pixel).
const PROBE_W: i32 = 160;
const PROBE_H: i32 = 90;

/// A screen rectangle (left, top, width, height) copied through GDI, shrunk to 160x90 and
/// fingerprinted. GDI reads what is on screen without Windows.Graphics.Capture, so a changed
/// fingerprint with no new captured frame means capture stalled. The cursor is not in GDI's
/// copy, so a moving pointer alone never counts. None when the screen can't be read (the
/// lock screen or another secure desktop).
pub fn screen_fingerprint((x, y, w, h): (i32, i32, i32, i32)) -> Option<u64> {
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, PROBE_W, PROBE_H);
        let old = SelectObject(mem, bmp.into());
        SetStretchBltMode(mem, HALFTONE);
        let _ = SetBrushOrgEx(mem, 0, 0, None);
        let copied = StretchBlt(mem, 0, 0, PROBE_W, PROBE_H, Some(screen), x, y, w, h, SRCCOPY).as_bool();
        SelectObject(mem, old); // GetDIBits wants the bitmap out of the DC
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: PROBE_W,
                biHeight: -PROBE_H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (PROBE_W * PROBE_H * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, PROBE_H as u32, Some(pixels.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        (copied && lines == PROBE_H).then(|| capture_watchdog::fingerprint(&pixels))
    }
}

/// Starts capturing the chosen monitor (`window` None) or one window. `on_closed` runs with
/// the capture's generation when the captured window or display goes away, so the app can
/// return to the full screen or recover.
pub fn start(latest: Arc<Latest>, window: Option<u32>, on_closed: Box<dyn Fn(u64) + Send + Sync>) -> windows::core::Result<Capture> {
    // A new Direct3D device every time: after a GPU reset the old one is gone for good.
    let (device, context) = create_device()?;
    let dxgi: IDXGIDevice = device.cast()?;
    let d3d: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let mut monitor_name = None;
    let item: GraphicsCaptureItem = match window {
        Some(id) => unsafe { interop.CreateForWindow(crate::windows_list::hwnd_from_id(id))? },
        None => {
            let chosen = selected_monitor();
            monitor_name = chosen.as_ref().map(|m| m.name.clone());
            let monitor = chosen.map(|m| m.handle).unwrap_or_else(|| unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) });
            unsafe { interop.CreateForMonitor(monitor)? }
        }
    };
    let size = item.Size()?;
    match window {
        Some(id) => log::info!("capturing window {id:#x} \"{}\", {}x{}", crate::windows_list::title_of(crate::windows_list::hwnd_from_id(id)), size.Width, size.Height),
        None => log::info!("capturing display {}, {}x{}", monitor_name.as_deref().unwrap_or("(primary)"), size.Width, size.Height),
    }
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let health = Arc::new(Health::new());
    let health_closed = health.clone();
    item.Closed(&TypedEventHandler::new(move |_, _| {
        health_closed.closed.store(true, Ordering::SeqCst);
        on_closed(generation);
        Ok(())
    }))?;

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
    let pool_size = Mutex::new(size);
    let d3d_for_recreate = AgileDevice(d3d.clone());
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(true);
    // Windows 11: no yellow border around the captured screen. Older builds lack it.
    let _ = session.SetIsBorderRequired(false);

    let staging: Mutex<Option<(ID3D11Texture2D, u32, u32)>> = Mutex::new(None);
    let health_frames = health.clone();
    let device_frames = device.clone();
    let on_frame = move |pool: &Direct3D11CaptureFramePool| -> windows::core::Result<()> {
        let device = &device_frames;
        let frame = pool.TryGetNextFrame()?;
        if health_frames.stall.load(Ordering::Relaxed) {
            return Ok(()); // test builds: a stalled capture
        }
        // A window that changed size: the pool follows from the next frame on.
        let content = frame.ContentSize()?;
        {
            let mut current = pool_size.lock().unwrap();
            if content.Width != current.Width || content.Height != current.Height {
                *current = content;
                pool.Recreate(d3d_for_recreate.device(), DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, content)?;
            }
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };

        let mut slot = staging.lock().unwrap();
        if slot.as_ref().map_or(true, |(_, w, h)| *w != desc.Width || *h != desc.Height) {
            let mut sdesc = desc;
            sdesc.Usage = D3D11_USAGE_STAGING;
            sdesc.BindFlags = 0;
            sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            sdesc.MiscFlags = 0;
            sdesc.MipLevels = 1;
            sdesc.ArraySize = 1;
            let mut tex = None;
            unsafe { device.CreateTexture2D(&sdesc, None, Some(&mut tex))? };
            *slot = Some((tex.unwrap(), desc.Width, desc.Height));
        }
        let (stage, w, h) = slot.as_ref().unwrap();
        let (w, h) = ((*w as usize).min(content.Width.max(1) as usize), (*h as usize).min(content.Height.max(1) as usize));
        unsafe { context.CopyResource(stage, &texture) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(stage, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let mut bgra = vec![0u8; w * h * 4];
        let pitch = mapped.RowPitch as usize;
        for y in 0..h {
            let src = unsafe { std::slice::from_raw_parts((mapped.pData as *const u8).add(y * pitch), w * 4) };
            bgra[y * w * 4..(y + 1) * w * 4].copy_from_slice(src);
        }
        unsafe { context.Unmap(stage, 0) };
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
        *latest.frame.lock().unwrap() = Some(Frame { width: w, height: h, bgra: Arc::new(bgra), sequence: seq });
        health_frames.last_seq.store(seq, Ordering::Relaxed);
        *health_frames.last_frame.lock().unwrap() = Some(Instant::now());
        health_frames.errors_in_row.store(0, Ordering::Relaxed);
        Ok(())
    };
    let health_events = health.clone();
    pool.FrameArrived(&TypedEventHandler::new(move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
        let Some(pool) = pool.as_ref() else { return Ok(()) };
        if let Err(e) = on_frame(pool) {
            health_events.frame_error(&e);
        }
        Ok(())
    }))?;
    session.StartCapture()?;
    Ok(Capture { _pool: pool, session, device, health, generation, window, monitor: monitor_name })
}
