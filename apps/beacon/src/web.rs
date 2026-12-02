//! Beacon's windows (Settings, pairing, welcome, window picker) are HTML pages in a WebView2
//! control, styled after Beacon for Mac's SwiftUI windows. The pages are built into the exe
//! and served from https://beacon.ui/; nothing is loaded from the network.
//!
//! Everything here runs on the UI thread (WebView2 is single-threaded). A page talks to the
//! app with `chrome.webview.postMessage({cmd, ...})`; the app answers with `post()`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler, WebMessageReceivedEventHandler,
    WebResourceRequestedEventHandler,
};
use windows::core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_POINTER, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The windows Beacon has. One of each at most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Settings,
    Pairing,
    Welcome,
    Picker,
    /// "Connect to Another Computer": Beacon as the viewer (BEAM-155).
    Viewer,
}

impl Page {
    fn file(self) -> &'static str {
        match self {
            Page::Settings => "settings.html",
            Page::Pairing => "pairing.html",
            Page::Welcome => "welcome.html",
            Page::Picker => "picker.html",
            Page::Viewer => "viewer.html",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Page::Settings => "Beacon Settings",
            Page::Pairing => "Pair a New Device",
            Page::Welcome => "Welcome to Beacon",
            Page::Picker => "Beam a Specific Window",
            Page::Viewer => "Connect to Another Computer",
        }
    }

    /// Client size in DIPs (the Mac windows' sizes, plus room for Windows' title font).
    fn size(self) -> (i32, i32) {
        match self {
            Page::Settings => (520, 800),
            Page::Pairing => (380, 500),
            Page::Welcome => (540, 650),
            Page::Picker => (980, 660),
            Page::Viewer => (460, 640),
        }
    }

    fn resizable(self) -> bool {
        matches!(self, Page::Picker | Page::Settings | Page::Viewer)
    }

    fn from_hwnd(hwnd: HWND) -> Option<Page> {
        WINDOWS.with(|w| w.borrow().iter().find(|(_, v)| v.hwnd == hwnd).map(|(k, _)| *k))
    }
}

struct WebWindow {
    hwnd: HWND,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    /// Messages posted before the page loaded.
    queued: Vec<String>,
    loaded: bool,
}

thread_local! {
    static WINDOWS: RefCell<HashMap<Page, WebWindow>> = RefCell::new(HashMap::new());
    static ENV: RefCell<Option<ICoreWebView2Environment>> = const { RefCell::new(None) };
    static HANDLER: RefCell<Option<Box<dyn Fn(Page, serde_json::Value)>>> = const { RefCell::new(None) };
    static CLOSED: RefCell<Option<Box<dyn Fn(Page)>>> = const { RefCell::new(None) };
    /// Page messages wait here for the message loop: WebView2 must not be re-entered from
    /// its own event handlers (opening or closing a window there hangs it).
    static INBOX: RefCell<std::collections::VecDeque<(Page, serde_json::Value)>> = RefCell::new(std::collections::VecDeque::new());
    static DISPATCH: RefCell<HWND> = RefCell::new(HWND::default());
}

const WM_DISPATCH: u32 = WM_APP + 50;
const DISPATCH_CLASS: PCWSTR = windows::core::w!("BeaconWebDispatch");

unsafe extern "system" fn dispatch_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_DISPATCH {
        while let Some((page, value)) = INBOX.with(|q| q.borrow_mut().pop_front()) {
            if value.get("cmd").and_then(|c| c.as_str()) == Some("loaded") {
                flush(page);
            }
            HANDLER.with(|h| {
                if let Some(h) = h.borrow().as_ref() {
                    h(page, value);
                }
            });
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Sets what happens with a page's messages, and when a window closes.
pub fn set_handlers(on_message: impl Fn(Page, serde_json::Value) + 'static, on_closed: impl Fn(Page) + 'static) {
    HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(on_message)));
    CLOSED.with(|h| *h.borrow_mut() = Some(Box::new(on_closed)));
}

const CLASS: PCWSTR = windows::core::w!("BeaconWebWindow");

// The pages and what they use, compiled in.
const ASSETS: &[(&str, &[u8], &str)] = &[
    ("settings.html", include_bytes!("../ui/settings.html"), "text/html"),
    ("pairing.html", include_bytes!("../ui/pairing.html"), "text/html"),
    ("welcome.html", include_bytes!("../ui/welcome.html"), "text/html"),
    ("picker.html", include_bytes!("../ui/picker.html"), "text/html"),
    ("viewer.html", include_bytes!("../ui/viewer.html"), "text/html"),
    ("beacon.css", include_bytes!("../ui/beacon.css"), "text/css"),
    ("beacon.js", include_bytes!("../ui/beacon.js"), "text/javascript"),
    ("icons.js", include_bytes!("../ui/icons.js"), "text/javascript"),
    ("app-icon.png", include_bytes!("../ui/app-icon.png"), "image/png"),
];

pub fn register_class() {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let icon = LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hIcon: icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let dc = WNDCLASSW { lpfnWndProc: Some(dispatch_proc), hInstance: instance.into(), lpszClassName: DISPATCH_CLASS, ..Default::default() };
        RegisterClassW(&dc);
        if let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), DISPATCH_CLASS, PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(instance.into()), None) {
            DISPATCH.with(|d| *d.borrow_mut() = h);
        }
    }
}

pub fn is_open(page: Page) -> bool {
    WINDOWS.with(|w| w.borrow().contains_key(&page))
}

/// Opens the page's window, or brings it to the front.
pub fn open(page: Page) {
    if let Some(hwnd) = WINDOWS.with(|w| w.borrow().get(&page).map(|v| v.hwnd)) {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    if let Err(e) = create(page) {
        log::error!("could not open {:?}: {e}", page);
    }
}

pub fn close(page: Page) {
    if let Some(hwnd) = WINDOWS.with(|w| w.borrow().get(&page).map(|v| v.hwnd)) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Sends a JSON message to the page (queued until it has loaded).
pub fn post(page: Page, json: &serde_json::Value) {
    let text = json.to_string();
    WINDOWS.with(|w| {
        let mut w = w.borrow_mut();
        let Some(win) = w.get_mut(&page) else { return };
        match (&win.webview, win.loaded) {
            (Some(wv), true) => unsafe {
                let _ = wv.PostWebMessageAsJson(&HSTRING::from(text));
            },
            _ => win.queued.push(text),
        }
    });
}

/// Test builds only: runs JavaScript in an open page (the lab drives Settings with it).
#[cfg(feature = "dev-harness")]
pub fn eval(page: Page, js: &str) {
    WINDOWS.with(|w| {
        if let Some(Some(wv)) = w.borrow().get(&page).map(|win| win.webview.clone()) {
            unsafe {
                let _ = wv.ExecuteScript(&HSTRING::from(js), None);
            }
        }
    });
}

fn dark_mode() -> bool {
    crate::ui::dark_mode()
}

fn apply_title_bar(hwnd: HWND) {
    // Every window follows Windows' light or dark app mode (Kevin, 2026-12-01).
    let dark: BOOL = dark_mode().into();
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, std::mem::size_of::<BOOL>() as u32);
    }
}

fn environment() -> windows::core::Result<ICoreWebView2Environment> {
    if let Some(env) = ENV.with(|e| e.borrow().clone()) {
        return Ok(env);
    }
    // Program Files isn't writable: WebView2's profile goes to %LOCALAPPDATA%\Beacon, or to
    // the package's own folder in the Store build.
    let data = if crate::package::is_packaged() {
        crate::logging::data_dir().join("WebView2")
    } else {
        std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from).unwrap_or_else(crate::logging::data_dir).join("Beacon").join("WebView2")
    };
    let _ = std::fs::create_dir_all(&data);
    let data = HSTRING::from(data.as_os_str());
    let (tx, rx) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &data, None, &handler).map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |code, env| {
            code?;
            let _ = tx.send(env.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    )
    .map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, format!("{e:?}")))?;
    let env = rx.recv().map_err(|_| windows::core::Error::from(E_POINTER))??;
    log::info!("WebView2 environment ready");
    ENV.with(|e| *e.borrow_mut() = Some(env.clone()));
    Ok(env)
}

fn create(page: Page) -> windows::core::Result<()> {
    let env = environment()?;
    let (w, h) = page.size();
    let style = if page.resizable() { WS_OVERLAPPEDWINDOW } else { WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX };
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            &HSTRING::from(page.title()),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )?
    };
    WINDOWS.with(|map| map.borrow_mut().insert(page, WebWindow { hwnd, controller: None, webview: None, queued: vec![], loaded: false }));
    apply_title_bar(hwnd);
    // Size the client area in DIPs for this monitor, centred.
    unsafe {
        let scale = GetDpiForWindow(hwnd) as f64 / 96.0;
        let mut rc = RECT { left: 0, top: 0, right: (w as f64 * scale) as i32, bottom: (h as f64 * scale) as i32 };
        let _ = windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), GetDpiForWindow(hwnd));
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let x = work.left + ((work.right - work.left) - ww).max(0) / 2;
        let y = work.top + ((work.bottom - work.top) - wh).max(0) / 2;
        let _ = SetWindowPos(hwnd, None, x, y, ww, wh.min(work.bottom - work.top), SWP_NOZORDER);
    }
    let (tx, rx) = mpsc::channel();
    let env2 = env.clone();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe { env2.CreateCoreWebView2Controller(hwnd, &handler).map_err(webview2_com::Error::WindowsError) }),
        Box::new(move |code, c| {
            code?;
            let _ = tx.send(c.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    )
    .map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, format!("{e:?}")))?;
    let controller = rx.recv().map_err(|_| windows::core::Error::from(E_POINTER))??;
    log::info!("{:?} window: WebView2 ready", page);
    let webview = unsafe { controller.CoreWebView2()? };

    unsafe {
        // No white flash before the page paints.
        if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
            let bg = if dark_mode() { COREWEBVIEW2_COLOR { A: 255, R: 30, G: 30, B: 30 } } else { COREWEBVIEW2_COLOR { A: 255, R: 242, G: 242, B: 247 } };
            let _ = c2.SetDefaultBackgroundColor(bg);
        }
        let settings = webview.Settings()?;
        let _ = settings.SetAreDefaultContextMenusEnabled(false);
        let _ = settings.SetIsStatusBarEnabled(false);
        let _ = settings.SetIsZoomControlEnabled(false);
        let _ = settings.SetAreDevToolsEnabled(cfg!(debug_assertions));
        if let Ok(s3) = settings.cast::<ICoreWebView2Settings3>() {
            let _ = s3.SetAreBrowserAcceleratorKeysEnabled(false);
        }
        if let Ok(s5) = settings.cast::<ICoreWebView2Settings5>() {
            let _ = s5.SetIsPinchZoomEnabled(false);
        }

        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        controller.SetBounds(rc)?;

        // Serve the built-in files, and live window thumbnails for the picker.
        webview.AddWebResourceRequestedFilter(&HSTRING::from("https://beacon.ui/*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        let env3 = env.clone();
        let mut token = Default::default();
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_wv, args| {
                let Some(args) = args else { return Ok(()) };
                let request = args.Request()?;
                let mut uri = PWSTR::null();
                request.Uri(&mut uri)?;
                let url = uri.to_string().unwrap_or_default();
                CoTaskMemFree(Some(uri.0 as *const _));
                let path = url.trim_start_matches("https://beacon.ui/");
                let path = path.split(['?', '#']).next().unwrap_or("");
                let path = if path == "favicon.ico" { "app-icon.png" } else { path };
                let (bytes, mime): (Vec<u8>, &str) = if let Some(id) = path.strip_prefix("thumb/") {
                    match id.parse::<u32>().ok().and_then(crate::thumbs::jpeg) {
                        Some(b) => (b, "image/jpeg"),
                        None => (vec![], ""),
                    }
                } else {
                    match ASSETS.iter().find(|(name, _, _)| *name == path) {
                        Some((_, b, m)) => (b.to_vec(), *m),
                        None => (vec![], ""),
                    }
                };
                let (status, reason) = if mime.is_empty() { (404, "Not Found") } else { (200, "OK") };
                if status == 404 {
                    log::warn!("page asked for {url}, which doesn't exist");
                }
                let stream = SHCreateMemStream(Some(&bytes));
                let headers = format!("Content-Type: {mime}\r\nCache-Control: no-store");
                let response = env3.CreateWebResourceResponse(stream.as_ref(), status, &HSTRING::from(reason), &HSTRING::from(headers))?;
                args.SetResponse(&response)?;
                Ok(())
            })),
            &mut token,
        )?;

        let mut token = Default::default();
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_wv, args| {
                let Some(args) = args else { return Ok(()) };
                let mut json = PWSTR::null();
                args.WebMessageAsJson(&mut json)?;
                let text = json.to_string().unwrap_or_default();
                CoTaskMemFree(Some(json.0 as *const _));
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    INBOX.with(|q| q.borrow_mut().push_back((page, value)));
                    let d = DISPATCH.with(|d| *d.borrow());
                    let _ = PostMessageW(Some(d), WM_DISPATCH, WPARAM(0), LPARAM(0));
                }
                Ok(())
            })),
            &mut token,
        )?;

        webview.Navigate(&HSTRING::from(format!("https://beacon.ui/{}", page.file())))?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        // Created under a hidden window, the WebView stays hidden until told otherwise.
        let _ = controller.SetIsVisible(true);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let _ = controller.SetBounds(rc);
        let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
    }
    WINDOWS.with(|map| {
        if let Some(win) = map.borrow_mut().get_mut(&page) {
            win.controller = Some(controller);
            win.webview = Some(webview);
        }
    });
    Ok(())
}

/// The page said it is ready: deliver what was posted before.
fn flush(page: Page) {
    let queued = WINDOWS.with(|w| {
        let mut w = w.borrow_mut();
        let Some(win) = w.get_mut(&page) else { return vec![] };
        win.loaded = true;
        std::mem::take(&mut win.queued)
    });
    for text in queued {
        WINDOWS.with(|w| {
            if let Some(wv) = w.borrow().get(&page).and_then(|v| v.webview.clone()) {
                unsafe {
                    let _ = wv.PostWebMessageAsJson(&HSTRING::from(text));
                }
            }
        });
    }
}

/// Light or dark changed in Windows: repaint the title bars (pages follow by themselves).
pub fn theme_changed() {
    let hwnds: Vec<HWND> = WINDOWS.with(|w| w.borrow().values().map(|v| v.hwnd).collect());
    for h in hwnds {
        apply_title_bar(h);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SIZE => {
            let controller = WINDOWS.with(|w| w.borrow().values().find(|v| v.hwnd == hwnd).and_then(|v| v.controller.clone()));
            if let Some(c) = controller {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let _ = c.SetBounds(rc);
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            let controller = WINDOWS.with(|w| w.borrow().values().find(|v| v.hwnd == hwnd).and_then(|v| v.controller.clone()));
            if let Some(c) = controller {
                let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let rc = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, SWP_NOZORDER | SWP_NOACTIVATE);
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            if let Some(page) = Page::from_hwnd(hwnd) {
                let info = &mut *(lparam.0 as *mut MINMAXINFO);
                let scale = GetDpiForWindow(hwnd) as f64 / 96.0;
                let (w, h) = match page {
                    Page::Picker => (820, 520),
                    Page::Settings => (520, 480),
                    Page::Viewer => (420, 480),
                    other => other.size(),
                };
                info.ptMinTrackSize.x = (w as f64 * scale) as i32;
                info.ptMinTrackSize.y = (h as f64 * scale) as i32;
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let page = Page::from_hwnd(hwnd);
            let removed = WINDOWS.with(|w| page.and_then(|p| w.borrow_mut().remove(&p)));
            if let Some(win) = removed {
                if let Some(c) = win.controller {
                    let _ = c.Close();
                }
            }
            if let Some(p) = page {
                CLOSED.with(|h| {
                    if let Some(h) = h.borrow().as_ref() {
                        h(p);
                    }
                });
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
