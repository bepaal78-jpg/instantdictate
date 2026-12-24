//! Settings window. Runs as its own process, so WebView2 costs nothing once closed.

use crate::app;
use crate::audio_capture::microphones;
use crate::hotkey_manager::Hotkey;
use crate::settings_store::{
    add_api_key, api_keys, autostart, local_dir, mask_key, remove_api_key, set_autostart, system_is_dark, Settings,
};
use crate::transcription_providers::{verify_key, TranscribeError};
use crate::updater;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::{EventLoopBuilderExtWindows, IconExtWindows, WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Icon, Theme, WindowBuilder};
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use wry::{WebContext, WebViewBuilder};

const WIDTH: f64 = 480.0;
/// Fits the taller engine card; smaller screens scroll.
const HEIGHT: f64 = 800.0;
const TITLE: &str = "InstantDictate";
const BG_LIGHT: (u8, u8, u8, u8) = (0xF4, 0xF4, 0xF6, 255);
const BG_DARK: (u8, u8, u8, u8) = (0x16, 0x16, 0x18, 255);

enum Msg {
    Ipc(String),
    ToPage(Value),
}
type Proxy = EventLoopProxy<Msg>;

fn page() -> String {
    include_str!("settings.html")
        .replace("{{INTER}}", &base64(include_bytes!("../../assets/Inter.woff2")))
        .replace("{{SCRIPT}}", include_str!("settings.js"))
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

fn tell_main(msg: u32, w: usize) -> bool {
    unsafe { FindWindowW(app::CLASS, None).is_ok_and(|h| PostMessageW(Some(h), msg, WPARAM(w), LPARAM(0)).is_ok()) }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn masked_keys() -> Vec<String> {
    api_keys().iter().map(|k| mask_key(k)).collect()
}

fn apply_caption_theme(hwnd: isize, dark: bool) {
    unsafe {
        let on: i32 = i32::from(dark);
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &on as *const _ as *const _,
            4,
        );
        let caption: u32 = if dark { 0x00181616 } else { 0x00F6F4F4 }; // COLORREF is BGR
        let _ = DwmSetWindowAttribute(HWND(hwnd as _), DWMWA_CAPTION_COLOR, &caption as *const _ as *const _, 4);
    }
}

fn pending_release() -> &'static Mutex<Option<updater::Release>> {
    static REL: OnceLock<Mutex<Option<updater::Release>>> = OnceLock::new();
    REL.get_or_init(|| Mutex::new(None))
}

fn init() -> Value {
    let s = Settings::load();
    json!({
        "kind": "init",
        "hotkey": s.hotkey.labels(),
        "model": s.model_path().map(|p| file_name(&p)).unwrap_or_default(),
        "settings": s,
        "system_dark": system_is_dark(),
        "microphones": microphones(),
        "autostart": autostart(),
        "keys": masked_keys(),
        "version": updater::VERSION,
    })
}

fn check_updates(proxy: Proxy) {
    std::thread::spawn(move || match updater::check_latest() {
        Ok(Some(rel)) => {
            let ver = rel.version.clone();
            if let Ok(mut guard) = pending_release().lock() {
                *guard = Some(rel);
            }
            let _ = proxy.send_event(Msg::ToPage(json!({
                "kind": "update",
                "available": true,
                "version": ver,
                "text": format!("v{ver} available"),
            })));
        }
        Ok(None) => {
            let _ = proxy.send_event(Msg::ToPage(json!({
                "kind": "update",
                "available": false,
                "text": "Up to date",
            })));
        }
        Err(e) => {
            let _ = proxy.send_event(Msg::ToPage(json!({
                "kind": "update",
                "available": false,
                "error": true,
                "text": e,
            })));
        }
    });
}

fn install_update(proxy: Proxy) {
    let rel = pending_release().lock().ok().and_then(|g| g.clone());
    let Some(rel) = rel else { return };
    std::thread::spawn(move || match updater::download_and_install(&rel, true) {
        Ok(()) => {
            let _ = proxy.send_event(Msg::ToPage(json!({
                "kind": "update",
                "available": false,
                "text": "Installing…",
            })));
            std::thread::sleep(std::time::Duration::from_millis(250));
            std::process::exit(0);
        }
        Err(e) => {
            let _ = proxy.send_event(Msg::ToPage(json!({
                "kind": "update",
                "available": true,
                "error": true,
                "text": e,
            })));
        }
    });
}

/// Validates and adds a new Groq key, or checks all stored keys when `new` is `None`.
fn check_keys(new: Option<String>, proxy: Proxy) {
    std::thread::spawn(move || {
        if let Some(key) = new {
            let result = verify_key(&key);
            let rejected = matches!(result, Err(TranscribeError::InvalidApiKey));
            let stored = if !rejected { add_api_key(&key).is_ok() } else { true };
            let text = match result {
                _ if !stored => "Failed to save".to_string(),
                Ok(()) => "Key added".to_string(),
                Err(TranscribeError::InvalidApiKey) => "Invalid key".to_string(),
                Err(TranscribeError::RateLimited) => "Saved (rate limited)".to_string(),
                Err(TranscribeError::Offline | TranscribeError::TimedOut) => "Saved (offline)".to_string(),
                Err(_) => "Error".to_string(),
            };
            let ok = stored && !rejected;
            let _ = proxy.send_event(Msg::ToPage(json!({
                "kind": "status",
                "ok": ok,
                "text": text,
                "keys": masked_keys(),
            })));
            return;
        }
        let keys = api_keys();
        if keys.is_empty() {
            let _ = proxy.send_event(Msg::ToPage(json!({
                "kind": "status",
                "ok": false,
                "text": "No API key",
                "keys": Vec::<String>::new(),
            })));
            return;
        }
        let (mut ok_count, mut limited, mut invalid, mut offline) = (0usize, 0usize, 0usize, 0usize);
        for k in &keys {
            match verify_key(k) {
                Ok(()) => ok_count += 1,
                Err(TranscribeError::RateLimited) => limited += 1,
                Err(TranscribeError::InvalidApiKey) => invalid += 1,
                Err(TranscribeError::Offline | TranscribeError::TimedOut) => {
                    offline += 1;
                    break;
                }
                Err(_) => {}
            }
        }
        let total = keys.len();
        let text = if offline > 0 {
            "No connection".to_string()
        } else if total == 1 {
            if ok_count == 1 {
                "Connected".to_string()
            } else if limited == 1 {
                "Rate limited".to_string()
            } else if invalid == 1 {
                "Invalid key".to_string()
            } else {
                "Error".to_string()
            }
        } else if ok_count == total {
            format!("{ok_count} / {total} connected")
        } else if ok_count > 0 {
            format!("{ok_count} / {total} active")
        } else if limited > 0 {
            format!("All {total} rate limited")
        } else {
            "Invalid key".to_string()
        };
        let _ = proxy.send_event(Msg::ToPage(json!({
            "kind": "status",
            "ok": ok_count > 0,
            "text": text,
            "keys": masked_keys(),
        })));
    });
}

fn pick_model(owner: isize, proxy: Proxy) {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = || -> windows::core::Result<String> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetTitle(w!("Choose Whisper model"))?;
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("whisper.cpp model (*.bin)"), pszSpec: w!("*.bin") }])?;
            let models = windows::core::HSTRING::from(local_dir().join("models").as_os_str());
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(&models, None) {
                dialog.SetDefaultFolder(&folder)?;
            }
            dialog.Show(Some(HWND(owner as _)))?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as _));
            Ok(path)
        }();
        if let Ok(path) = picked {
            let _ = proxy.send_event(Msg::ToPage(json!({ "kind": "model", "name": file_name(Path::new(&path)), "path": path })));
        }
        CoUninitialize();
    });
}

fn read_clipboard_text(hwnd: isize) -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(Some(HWND(hwnd as _))).is_err() {
            return None;
        }
        let text = GetClipboardData(CF_UNICODETEXT).ok().and_then(|h| {
            let ptr = GlobalLock(HGLOBAL(h.0)) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let max_units = (GlobalSize(HGLOBAL(h.0)) / 2).min(4096);
            let mut len = 0usize;
            while len < max_units && *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(HGLOBAL(h.0));
            Some(s)
        });
        let _ = CloseClipboard();
        text
    }
}

fn on_ipc(body: &str, hwnd: isize, proxy: &Proxy) {
    let Ok(m) = serde_json::from_str::<Value>(body) else { return };
    let value = &m["value"];
    let reply = |v: Value| {
        let _ = proxy.send_event(Msg::ToPage(v));
    };
    match m["cmd"].as_str().unwrap_or_default() {
        "ready" => reply(init()),
        "save" => {
            if let Ok(s) = serde_json::from_value::<Settings>(value.clone()) {
                apply_caption_theme(hwnd, s.theme.is_dark());
                if s.save().is_ok() {
                    tell_main(app::WM_RELOAD, 0);
                }
            }
        }
        "key" => check_keys(value.as_str().map(Into::into), proxy.clone()),
        "remove_key" => {
            if let Some(idx) = value.as_u64() {
                let _ = remove_api_key(idx as usize);
                reply(json!({ "kind": "keys", "keys": masked_keys() }));
            }
        }
        "test" => check_keys(None, proxy.clone()),
        "pick_model" => pick_model(hwnd, proxy.clone()),
        "preview" => {
            let preset = serde_json::from_value::<crate::animations::Preset>(value.clone()).unwrap_or_default();
            tell_main(app::WM_PREVIEW, preset as usize);
        }
        "capture" => {
            if !tell_main(app::WM_CAPTURE, hwnd as usize) {
                reply(json!({ "kind": "hotkey" }));
            }
        }
        "paste" => {
            if let Some(text) = read_clipboard_text(hwnd) {
                reply(json!({ "kind": "paste", "text": text }));
            }
        }
        "check_update" => check_updates(proxy.clone()),
        "install_update" => install_update(proxy.clone()),
        "autostart" => set_autostart(value.as_bool().unwrap_or(false)),
        _ => {}
    }
}

/// The main process answers `WM_CAPTURE` with the pressed combination, or 0 for none.
fn captured(packed: usize) -> Value {
    if packed == 0 {
        return json!({ "kind": "hotkey" });
    }
    let hk = Hotkey { mods: (packed >> 16) as u8, key: packed as u16 };
    json!({ "kind": "hotkey", "hotkey": hk, "labels": hk.labels() })
}

pub fn run() {
    unsafe {
        let _single = windows::Win32::System::Threading::CreateMutexW(None, false, w!("Local\\InstantDictateSettings"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(open) = FindWindowW(w!("InstantDictateSettings"), None) {
                let _ = ShowWindow(open, SW_RESTORE);
                let _ = SetForegroundWindow(open);
            }
            return;
        }
        std::mem::forget(_single);
    }
    if let Err(e) = show() {
        let text = windows::core::HSTRING::from(format!("Could not open settings.\n\n{e}"));
        unsafe {
            MessageBoxW(None, &text, w!("InstantDictate"), MB_ICONERROR);
        }
    }
}

fn show() -> Result<(), Box<dyn std::error::Error>> {
    let hook_proxy = Arc::new(OnceLock::<Proxy>::new());
    let in_hook = hook_proxy.clone();
    let event_loop = EventLoopBuilder::<Msg>::with_user_event()
        .with_msg_hook(move |msg| {
            let m = unsafe { &*(msg as *const MSG) };
            if m.message == app::WM_CAPTURE {
                if let Some(p) = in_hook.get() {
                    let _ = p.send_event(Msg::ToPage(captured(m.wParam.0)));
                }
                return true;
            }
            false
        })
        .build();
    let proxy = event_loop.create_proxy();
    let _ = hook_proxy.set(proxy.clone());

    let initial_dark = Settings::load().theme.is_dark();
    let bg = if initial_dark { BG_DARK } else { BG_LIGHT };
    let window = WindowBuilder::new()
        .with_title(TITLE)
        .with_window_classname("InstantDictateSettings")
        .with_theme(Some(if initial_dark { Theme::Dark } else { Theme::Light }))
        .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
        .with_resizable(false)
        .with_maximizable(false)
        .with_visible(false)
        .with_background_color(bg)
        .with_window_icon(Icon::from_resource(1, None).ok())
        .build(&event_loop)?;
    let hwnd = window.hwnd();
    apply_caption_theme(hwnd, initial_dark);
    if let Some(m) = window.current_monitor() {
        let (screen, scale) = (m.size(), m.scale_factor());
        let room = screen.height as f64 / scale - 100.0; // title bar and taskbar
        if room < HEIGHT {
            window.set_inner_size(LogicalSize::new(WIDTH, room));
        }
        let size = window.outer_size();
        window.set_outer_position(tao::dpi::PhysicalPosition::new(
            m.position().x + (screen.width as i32 - size.width as i32) / 2,
            m.position().y + ((screen.height as i32 - size.height as i32) / 2 - (24.0 * scale) as i32).max(0),
        ));
    }

    let mut context = WebContext::new(Some(local_dir().join("webview")));
    let ipc = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_background_color(bg)
        .with_html(page())
        .with_clipboard(true)
        .with_devtools(false)
        .with_navigation_handler(|uri| uri == "about:blank" || uri.starts_with("data:"))
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_ipc_handler(move |r| {
            let _ = ipc.send_event(Msg::Ipc(r.into_body()));
        })
        .build(&window)?;

    let mut shown = false;
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(Msg::Ipc(body)) => on_ipc(&body, hwnd, &proxy),
            Event::UserEvent(Msg::ToPage(v)) => {
                let _ = webview.evaluate_script(&format!("receive({v})"));
                if !shown {
                    shown = true;
                    window.set_visible(true);
                    window.set_focus();
                    let _ = webview.focus();
                }
            }
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
            _ => {}
        }
    });
}
