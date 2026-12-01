//! Window previews for the window picker, like Beacon for Mac's live cards: the window is
//! drawn with PrintWindow (which works for windows behind others), scaled to at most 480
//! pixels wide and encoded as JPEG with the Windows Imaging Component.

use windows::core::GUID;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

const PW_RENDERFULLCONTENT: u32 = 2;
const MAX_WIDTH: i32 = 480;

/// A JPEG of the window with this id (see windows_list), or None if it can't be drawn.
pub fn jpeg(id: u32) -> Option<Vec<u8>> {
    let hwnd = crate::windows_list::hwnd_from_id(id);
    unsafe {
        let mut rc = RECT::default();
        GetWindowRect(hwnd, &mut rc).ok()?;
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w < 8 || h < 8 {
            return None;
        }
        let screen = GetDC(None);
        let full_dc = CreateCompatibleDC(Some(screen));
        let full = CreateCompatibleBitmap(screen, w, h);
        let old_full = SelectObject(full_dc, full.into());
        let drawn = PrintWindow(hwnd, full_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();

        let scale = (MAX_WIDTH as f64 / w as f64).min(1.0);
        let (tw, th) = (((w as f64) * scale).max(1.0) as i32, ((h as f64) * scale).max(1.0) as i32);
        let small_dc = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw,
                biHeight: -th,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let small = CreateDIBSection(Some(small_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let old_small = SelectObject(small_dc, small.into());
        SetStretchBltMode(small_dc, HALFTONE);
        let _ = StretchBlt(small_dc, 0, 0, tw, th, Some(full_dc), 0, 0, w, h, SRCCOPY);
        let _ = GdiFlush();
        let pixels = std::slice::from_raw_parts(bits as *const u8, (tw * th * 4) as usize).to_vec();

        SelectObject(small_dc, old_small);
        SelectObject(full_dc, old_full);
        let _ = DeleteObject(small.into());
        let _ = DeleteObject(full.into());
        let _ = DeleteDC(small_dc);
        let _ = DeleteDC(full_dc);
        ReleaseDC(None, screen);
        if !drawn {
            return None;
        }
        encode(&pixels, tw as u32, th as u32).ok()
    }
}

fn encode(bgra: &[u8], w: u32, h: u32) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream: IStream = SHCreateMemStream(None).ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        let mut format: GUID = GUID_WICPixelFormat32bppBGR;
        frame.SetPixelFormat(&mut format)?;
        if format == GUID_WICPixelFormat32bppBGR {
            frame.WritePixels(h, w * 4, bgra)?;
        } else {
            // The JPEG encoder wants 24-bit BGR.
            let mut bgr = Vec::with_capacity((w * h * 3) as usize);
            for px in bgra.chunks_exact(4) {
                bgr.extend_from_slice(&px[..3]);
            }
            frame.WritePixels(h, w * 3, &bgr)?;
        }
        frame.Commit()?;
        encoder.Commit()?;
        let mut stat = Default::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        let len = stat.cbSize as usize;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut out = vec![0u8; len];
        let mut read = 0u32;
        stream.Read(out.as_mut_ptr() as *mut _, len as u32, Some(&mut read)).ok()?;
        out.truncate(read as usize);
        Ok(out)
    }
}

