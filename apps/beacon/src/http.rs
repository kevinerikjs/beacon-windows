//! HTTPS through WinHTTP (built into Windows): Send Feedback and Check for Updates (both to
//! beamscreen.app), and the purchase endpoints of the Beam Anywhere server (purchases.rs).

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

pub struct Response {
    pub status: u32,
    pub body: Vec<u8>,
}

/// A request to https://beamscreen.app`path`. Blocking: call it off the UI thread.
pub fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<Response, String> {
    request_url(method, &format!("https://beamscreen.app{path}"), headers, body)
}

/// A request to an `https://host[:port]/path` (or `http://` for a local test server) URL.
/// Blocking: call it off the UI thread.
pub fn request_url(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> Result<Response, String> {
    let (secure, rest) = match url.split_once("://") {
        Some(("https", r)) => (true, r),
        Some(("http", r)) => (false, r),
        _ => return Err(format!("not an http(s) URL: {url}")),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| format!("bad port in {url}"))?),
        None => (authority, if secure { INTERNET_DEFAULT_HTTPS_PORT } else { INTERNET_DEFAULT_HTTP_PORT }),
    };
    unsafe {
        let agent = HSTRING::from(format!("Beacon-Windows/{}", env!("CARGO_PKG_VERSION")));
        let session = WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let _ = WinHttpSetTimeouts(session, 5000, 5000, 10000, 15000);
        let _guard_session = Handle(session);
        let connect = WinHttpConnect(session, &HSTRING::from(host), port, 0);
        if connect.is_null() {
            return Err(format!("could not reach {host}"));
        }
        let _guard_connect = Handle(connect);
        let req = WinHttpOpenRequest(connect, &HSTRING::from(method), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) });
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
