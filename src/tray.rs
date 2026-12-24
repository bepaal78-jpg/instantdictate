//! Notification-area icon with "Einstellungen" and "Beenden".

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY: u32 = WM_APP + 2;

pub enum Choice {
    Settings,
    Quit,
}

pub fn app_icon() -> HICON {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON);
        let module = GetModuleHandleW(None).unwrap_or_default();
        LoadImageW(Some(module.into()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

pub fn add(hwnd: HWND, icon: HICON) {
    let mut d = data(hwnd);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = icon;
    for (to, c) in d.szTip.iter_mut().zip("InstantDictate".encode_utf16()) {
        *to = c;
    }
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }
}

pub fn remove(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
    }
}

/// Handles `WM_TRAY`; runs the menu's own message loop, so hold no state across it.
pub fn on_message(hwnd: HWND, l: LPARAM) -> Option<Choice> {
    match l.0 as u32 {
        WM_LBUTTONUP => Some(Choice::Settings),
        WM_RBUTTONUP => unsafe {
            let menu = CreatePopupMenu().ok()?;
            let _ = AppendMenuW(menu, MF_STRING, 1, w!("Einstellungen"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, 2, w!("Beenden"));
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            // Without foreground the menu would not close on an outside click.
            let _ = SetForegroundWindow(hwnd);
            let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, p.x, p.y, None, hwnd, None);
            let _ = DestroyMenu(menu);
            match id.0 {
                1 => Some(Choice::Settings),
                2 => Some(Choice::Quit),
                _ => None,
            }
        },
        _ => None,
    }
}
