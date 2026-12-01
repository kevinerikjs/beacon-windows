//! HTTPS through WinHTTP (built into Windows): Send Feedback and Check for Updates. Both
//! talk to beamscreen.app only.

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

pub struct Response {
    pub status: u32,
    pub body: Vec<u8>,
}

/// A request to https://beamscreen.app`path`. Blocking: call it off the UI thread.
pub fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<Response, String> {
    unsafe {
        let agent = HSTRING::from(format!("Beacon-Windows/{}", env!("CARGO_PKG_VERSION")));
        let session = WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let _ = WinHttpSetTimeouts(session, 5000, 5000, 10000, 15000);
        let _guard_session = Handle(session);
        let connect = WinHttpConnect(session, &HSTRING::from("beamscreen.app"), INTERNET_DEFAULT_HTTPS_PORT, 0);
        if connect.is_null() {
            return Err("could not reach beamscreen.app".into());
        }
        let _guard_connect = Handle(connect);
        let req = WinHttpOpenRequest(connect, &HSTRING::from(method), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE);
        if req.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        let _guard_req = Handle(req);
        let header_text: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let header_w: Vec<u16> = header_text.encode_utf16().collect();
        let data = body.unwrap_or(&[]);
        WinHttpSendRequest(
            req,
            if header_w.is_empty() { None } else { Some(&header_w) },
            if data.is_empty() { None } else { Some(data.as_ptr() as *const _) },
            data.len() as u32,
            data.len() as u32,
            0,
        )
        .map_err(|e| format!("send: {e}"))?;
        WinHttpReceiveResponse(req, std::ptr::null_mut()).map_err(|e| format!("receive: {e}"))?;
        let mut status = 0u32;
        let mut size = 4u32;
        WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("status: {e}"))?;
        let mut out = vec![];
        loop {
            let mut buf = [0u8; 8192];
            let mut read = 0u32;
            if WinHttpReadData(req, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read).is_err() || read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
            if out.len() > 1 << 20 {
                break;
            }
        }
        Ok(Response { status, body: out })
    }
}

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}
