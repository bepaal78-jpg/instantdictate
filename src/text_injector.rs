//! Inserts text into the active window: back up clipboard, Ctrl+V, restore.

use crate::hotkey_manager::INJECTED;
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};
use windows::core::{w, Interface, Owned, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CF_UNICODETEXT: u32 = 13;
/// Apps read the clipboard asynchronously after Ctrl+V.
const RESTORE_DELAY: Duration = Duration::from_millis(400);
const MAX_BACKUP: usize = 64 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InjectResult {
    Inserted,
    /// The target rejects simulated input (elevated); the text stays on the clipboard.
    OnClipboard,
}

type Done = Box<dyn FnOnce(InjectResult) + Send>;

/// One worker keeps dictations in order and owns the clipboard.
pub struct TextInjector(Sender<(String, Done)>);

impl TextInjector {
    pub fn start() -> Self {
        let (tx, rx) = channel::<(String, Done)>();
        std::thread::Builder::new()
            .name("injector".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                let Some(owner) = owner_window() else { return };
                while let Ok((text, done)) = rx.recv() {
                    inject(owner, &text, done);
                }
                unsafe {
                    CoUninitialize();
                }
            })
            .expect("injector thread");
        Self(tx)
    }

    pub fn insert(&self, text: String, done: impl FnOnce(InjectResult) + Send + 'static) {
        let _ = self.0.send((text, Box::new(done)));
    }
}

fn owner_window() -> Option<HWND> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .ok()
    }
}

fn pump() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
}

fn wait(d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        pump();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn inject(owner: HWND, text: &str, done: Done) {
    pump();
    wait_for_modifiers();
    let backup = Clipboard::open(owner).map(|c| c.backup()).unwrap_or_default();
    let set = Clipboard::open(owner).is_some_and(|c| c.set_text(text));

    let target = if target_is_elevated() { Target::None } else { target() };
    if target == Target::None {
        return done(InjectResult::OnClipboard);
    }
    if !set {
        // Another program is blocking the clipboard: type the characters instead.
        type_text(text);
        return done(InjectResult::Inserted);
    }
    let ours = unsafe { GetClipboardSequenceNumber() };
    send_keys(&[(VK_LCONTROL.0, true), (0x56, true), (0x56, false), (VK_LCONTROL.0, false)]);
    done(InjectResult::Inserted);
    // No proven text field: the paste may have gone nowhere, so keep the text on the clipboard.
    if target == Target::Unsure {
        return;
    }

    wait(RESTORE_DELAY);
    // Never overwrite something the user copied in the meantime.
    if unsafe { GetClipboardSequenceNumber() } == ours {
        if let Some(c) = Clipboard::open(owner) {
            c.restore(backup);
        }
    }
}

/// Ctrl+V with a physically held Win or Alt would trigger another shortcut.
fn wait_for_modifiers() {
    const MODS: [VIRTUAL_KEY; 8] =
        [VK_LWIN, VK_RWIN, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT, VK_LCONTROL, VK_RCONTROL];
    let held = || MODS.iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
    let end = Instant::now() + Duration::from_secs(20);
    while held() && Instant::now() < end {
        pump();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn key(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: INJECTED },
        },
    }
}

pub fn send_keys(keys: &[(u16, bool)]) {
    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|&(vk, down)| {
            let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
            key(vk, scan, if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP })
        })
        .collect();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn type_text(text: &str) {
    let inputs: Vec<INPUT> = text
        .encode_utf16()
        .flat_map(|u| [key(0, u, KEYEVENTF_UNICODE), key(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])
        .collect();
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn elevated(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let token = Owned::new(token);
        let mut e = TOKEN_ELEVATION::default();
        let mut n = 0;
        GetTokenInformation(
            *token,
            TokenElevation,
            Some(&mut e as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut n,
        )
        .ok()?;
        Some(e.TokenIsElevated != 0)
    }
}

/// Windows silently drops simulated input aimed at a higher-privileged window.
fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 { String::new() } else { String::from_utf16_lossy(&buf[..len as usize]) }
}

fn is_editable_class(cls: &str) -> bool {
    let c = cls.to_ascii_lowercase();
    c == "edit"
        || c.starts_with("richedit")
        || c == "scintilla"
        || c == "consolewindowclass"
        || c == "cascadia_hosting_window_class"
        || c == "mintty"
        || c == "putty"
        || c == "alacritty"
        || c.contains("wezterm")
}

fn is_shell_desktop(cls: &str) -> bool {
    matches!(
        cls,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow"
    )
}

fn uia_focused_is_editable() -> Option<bool> {
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let el = uia.GetFocusedElement().ok()?;
        // Never auto-paste dictated text into password fields.
        if el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
            return Some(false);
        }
        let ctrl = el.CurrentControlType().ok()?;

        // Check ValuePattern (read-write text inputs, combo boxes, web inputs).
        if let Ok(vp_unk) = el.GetCurrentPattern(UIA_ValuePatternId) {
            if let Ok(vp) = vp_unk.cast::<IUIAutomationValuePattern>() {
                if let Ok(ro) = vp.CurrentIsReadOnly() {
                    if !ro.as_bool() {
                        return Some(true);
                    }
                    // Explicitly read-only input/value control.
                    if ctrl == UIA_EditControlTypeId || ctrl == UIA_ComboBoxControlTypeId {
                        return Some(false);
                    }
                }
            }
        }

        // TextEditPattern is exposed by Chromium/Electron/WinUI rich editors & contenteditable.
        if el.GetCurrentPattern(UIA_TextEditPatternId).is_ok() {
            return Some(true);
        }

        if ctrl == UIA_EditControlTypeId {
            return Some(true);
        }

        // ARIA roles in browsers / Electron apps (Chrome, Edge, Discord, T3 Code, VS Code).
        if let Ok(role) = el.CurrentAriaRole() {
            let r = role.to_string().to_ascii_lowercase();
            if matches!(r.as_str(), "textbox" | "searchbox" | "combobox" | "spinbutton") {
                return Some(true);
            }
        }

        // Terminal / console controls exposed as Document/Text with keyboard focus.
        if ctrl == UIA_DocumentControlTypeId {
            if let Ok(cls) = el.CurrentClassName() {
                let c = cls.to_string().to_ascii_lowercase();
                if c.contains("term") || c.contains("console") || c.contains("editor") || c.contains("monaco") {
                    return Some(true);
                }
            }
        }

        Some(false)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Target {
    /// A text field for certain: paste and restore the clipboard.
    Field,
    /// Many apps do not report their fields: paste anyway and keep the text.
    Unsure,
    /// Certainly nothing to type into: clipboard only.
    None,
}

fn target() -> Target {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return Target::None;
        }
        let fg_cls = class_name(fg);
        if is_editable_class(&fg_cls) {
            return Target::Field;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(tid, &mut gui).is_ok() {
            if !gui.hwndCaret.is_invalid() {
                return Target::Field;
            }
            if !gui.hwndFocus.is_invalid() && is_editable_class(&class_name(gui.hwndFocus)) {
                return Target::Field;
            }
        }
        if uia_focused_is_editable() == Some(true) {
            return Target::Field;
        }
        // Explorer and the desktop report their search and rename boxes above.
        // Password fields also return Some(false) — do not auto-paste into them.
        let target = if is_shell_desktop(&fg_cls) || fg_cls == "CabinetWClass" {
            Target::None
        } else if uia_focused_is_password() {
            Target::None
        } else {
            Target::Unsure
        };
        log_target(target, &fg_cls);
        target
    }
}

fn uia_focused_is_password() -> bool {
    unsafe {
        CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .and_then(|uia| uia.GetFocusedElement())
            .and_then(|el| el.CurrentIsPassword())
            .map(|b| b.as_bool())
            .unwrap_or(false)
    }
}

/// Window and control classes only, never titles or text: shows why detection missed a field.
fn log_target(target: Target, window: &str) {
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else { return };
    let path = std::path::Path::new(&dir).join("InstantDictate").join("target.log");
    let focus = unsafe {
        CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .and_then(|uia| uia.GetFocusedElement())
            .map(|el| {
                let ctrl = el.CurrentControlType().map(|c| c.0).unwrap_or_default();
                let class = el.CurrentClassName().map(|c| c.to_string()).unwrap_or_default();
                format!("type={ctrl} class={class}")
            })
            .unwrap_or_else(|_| "unavailable".into())
    };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = std::io::Write::write_fmt(&mut f, format_args!("{target:?} window={window} {focus}\n"));
    }
}

fn target_is_elevated() -> bool {
    unsafe {
        if elevated(GetCurrentProcess()) == Some(true) {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(p) => elevated(*Owned::new(p)).unwrap_or(true),
            Err(_) => true,
        }
    }
}

type Backup = Vec<(u32, Vec<u8>)>;

struct Clipboard;

impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

impl Clipboard {
    fn open(owner: HWND) -> Option<Self> {
        for _ in 0..25 {
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Some(Self);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        None
    }

    /// Copies every memory-backed format (text, HTML, RTF, images, file lists).
    fn backup(&self) -> Backup {
        let mut out = vec![];
        let mut total = 0usize;
        unsafe {
            let mut format = 0;
            loop {
                format = EnumClipboardFormats(format);
                if format == 0 {
                    break;
                }
                // Bitmap, metafile and palette handles are not memory; Windows
                // recreates CF_BITMAP from the CF_DIB we do copy.
                if matches!(format, 2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x300..=0x3FF) {
                    continue;
                }
                let Ok(h) = GetClipboardData(format) else { continue };
                let mem = HGLOBAL(h.0);
                let size = GlobalSize(mem);
                if size == 0 || total.saturating_add(size) > MAX_BACKUP {
                    continue;
                }
                total += size;
                let p = GlobalLock(mem);
                if !p.is_null() {
                    out.push((format, std::slice::from_raw_parts(p as *const u8, size).to_vec()));
                    let _ = GlobalUnlock(mem);
                }
            }
        }
        out
    }

    fn put(&self, format: u32, data: &[u8]) -> bool {
        unsafe {
            let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) else { return false };
            let p = GlobalLock(mem);
            if p.is_null() {
                let _ = GlobalFree(Some(mem));
                return false;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p as *mut u8, data.len());
            let _ = GlobalUnlock(mem);
            if SetClipboardData(format, Some(HANDLE(mem.0))).is_err() {
                let _ = GlobalFree(Some(mem));
                return false;
            }
            true
        }
    }

    /// Dictated text stays out of Win+V history and the cloud clipboard.
    fn mark_private(&self) {
        unsafe {
            for name in [
                w!("ExcludeClipboardContentFromMonitorProcessing"),
                w!("CanIncludeInClipboardHistory"),
                w!("CanUploadToCloudClipboard"),
            ] {
                self.put(RegisterClipboardFormatW(name), &0u32.to_le_bytes());
            }
        }
    }

    fn set_text(&self, text: &str) -> bool {
        if unsafe { EmptyClipboard() }.is_err() {
            return false;
        }
        let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let ok = self.put(CF_UNICODETEXT, &bytes);
        self.mark_private();
        ok
    }

    fn restore(&self, backup: Backup) {
        unsafe {
            let _ = EmptyClipboard();
        }
        for (format, data) in &backup {
            self.put(*format, data);
        }
        if !backup.is_empty() {
            self.mark_private(); // the original entry is already in the history
        }
    }
}
