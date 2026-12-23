//! Global hotkey through a low-level keyboard hook. `RegisterHotKey` cannot
//! report key-up (needed for push-to-talk) nor modifier-only combinations.

use serde::{Deserialize, Serialize};

pub const CTRL: u8 = 1;
pub const ALT: u8 = 2;
pub const SHIFT: u8 = 4;
pub const WIN: u8 = 8;

const VK_ESCAPE: u16 = 0x1B;

/// `key == 0` means a modifier-only combination such as Ctrl+Win.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Hotkey {
    pub mods: u8,
    pub key: u16,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self { mods: CTRL | WIN, key: 0 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotkeyEvent {
    Press,
    Release,
    /// Escape while a session is running.
    Cancel,
    /// A modifier-only hotkey turned out to be the start of another shortcut.
    Abort,
    Captured(Option<Hotkey>),
}

fn modifier(vk: u16) -> u8 {
    match vk {
        0x11 | 0xA2 | 0xA3 => CTRL,
        0x12 | 0xA4 | 0xA5 => ALT,
        0x10 | 0xA0 | 0xA1 => SHIFT,
        0x5B | 0x5C => WIN,
        _ => 0,
    }
}

#[derive(Default, Debug, PartialEq)]
pub struct Outcome {
    pub swallow: bool,
    pub event: Option<HotkeyEvent>,
    /// Inject a no-op key so releasing Win/Alt does not open a menu.
    pub mask_menu: bool,
}

#[derive(Default)]
struct Capture {
    held: Vec<u16>,
    peak: Vec<u16>,
}

/// Pure key-state machine; the hook only feeds it.
#[derive(Default)]
pub struct Machine {
    hotkey: Hotkey,
    held_mods: Vec<u16>,
    active: bool,
    swallowed_esc: bool,
    capture: Option<Capture>,
}

impl Machine {
    pub fn set_hotkey(&mut self, hotkey: Hotkey) {
        self.hotkey = hotkey;
        self.active = false;
    }

    pub fn begin_capture(&mut self) {
        self.capture = Some(Capture::default());
        self.active = false;
    }

    pub fn end_capture(&mut self) {
        self.capture = None;
    }

    pub fn on_key(&mut self, vk: u16, down: bool, esc_armed: bool, is_down: impl Fn(u16) -> bool) -> Outcome {
        if self.capture.is_some() {
            return self.on_capture(vk, down);
        }
        let mut out = Outcome::default();
        let hk = self.hotkey;
        let is_mod = modifier(vk) != 0;

        // Key-ups can get lost on the lock screen; resynchronise before each decision.
        self.held_mods.retain(|&m| m == vk || is_down(m));
        if is_mod && vk != hk.key {
            self.held_mods.retain(|&m| m != vk);
            if down {
                self.held_mods.push(vk);
            }
        }
        let mods = self.held_mods.iter().fold(0, |a, &m| a | modifier(m));

        if vk == VK_ESCAPE && hk.key != VK_ESCAPE {
            if down && (esc_armed || self.swallowed_esc) {
                out.swallow = true;
                if !self.swallowed_esc {
                    self.swallowed_esc = true;
                    self.active = false;
                    out.event = Some(HotkeyEvent::Cancel);
                }
                return out;
            }
            if !down && std::mem::take(&mut self.swallowed_esc) {
                out.swallow = true;
                return out;
            }
        }

        if hk.key != 0 {
            if vk == hk.key {
                if down && (self.active || mods == hk.mods) {
                    out.swallow = true;
                    if !self.active {
                        self.active = true;
                        out.event = Some(HotkeyEvent::Press);
                        out.mask_menu = mods & (WIN | ALT) != 0;
                    }
                } else if !down && self.active {
                    self.active = false;
                    out.swallow = true;
                    out.event = Some(HotkeyEvent::Release);
                }
            }
            return out;
        }

        if hk.mods == 0 {
            return out;
        }
        if is_mod {
            if down && !self.active && mods == hk.mods {
                self.active = true;
                out.event = Some(HotkeyEvent::Press);
                out.mask_menu = mods & (WIN | ALT) != 0;
            } else if self.active && mods & hk.mods != hk.mods {
                self.active = false;
                out.event = Some(HotkeyEvent::Release);
            } else if self.active && mods != hk.mods {
                self.active = false;
                out.event = Some(HotkeyEvent::Abort);
            }
        } else if down && self.active {
            self.active = false;
            out.event = Some(HotkeyEvent::Abort);
        }
        out
    }

    fn on_capture(&mut self, vk: u16, down: bool) -> Outcome {
        let mut out = Outcome { swallow: true, ..Default::default() };
        let cap = self.capture.as_mut().unwrap();
        if down {
            if vk == VK_ESCAPE {
                self.capture = None;
                self.swallowed_esc = true;
                out.event = Some(HotkeyEvent::Captured(None));
                return out;
            }
            if !cap.held.contains(&vk) {
                cap.held.push(vk);
                cap.peak = cap.held.clone();
            }
        } else if cap.held.contains(&vk) {
            // First release finishes the combination.
            if let Some(hotkey) = combination(&cap.peak) {
                self.capture = None;
                out.event = Some(HotkeyEvent::Captured(Some(hotkey)));
            } else {
                cap.held.retain(|&k| k != vk);
            }
        } else {
            out.swallow = false; // released a key that was pressed before capturing began
        }
        out
    }
}

fn combination(keys: &[u16]) -> Option<Hotkey> {
    let mods = keys.iter().fold(0, |a, &k| a | modifier(k));
    if let Some(&key) = keys.iter().find(|&&k| modifier(k) == 0) {
        let harmless = matches!(key, 0x70..=0x87 | 0x5D | 0x13 | 0x14 | 0x91 | 0x2D | 0xAD..=0xB7);
        return (mods & !SHIFT != 0 || harmless).then_some(Hotkey { mods, key });
    }
    match keys {
        [one @ (0xA3 | 0xA5)] => Some(Hotkey { mods: 0, key: *one }), // right Ctrl / right Alt alone
        _ if mods.count_ones() >= 2 => Some(Hotkey { mods, key: 0 }),
        _ => None,
    }
}

#[cfg(windows)]
pub use hook::*;

#[cfg(windows)]
mod hook {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    /// Marks our own injected input so the hook leaves it alone.
    pub const INJECTED: usize = 0x424C_4954;
    const SET_HOTKEY: u32 = WM_APP + 1;
    const CAPTURE: u32 = WM_APP + 2;
    const REHOOK: u32 = WM_APP + 3;
    const CAPTURE_TIMEOUT_MS: u32 = 10_000;

    static ESC_ARMED: AtomicBool = AtomicBool::new(false);

    struct Ctx {
        machine: Machine,
        sink: Box<dyn Fn(HotkeyEvent)>,
    }
    thread_local!(static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) });

    #[derive(Clone, Copy)]
    pub struct HotkeyManager {
        thread: u32,
    }

    impl HotkeyManager {
        /// `sink` runs on the hook thread and must return immediately.
        pub fn start(hotkey: Hotkey, sink: impl Fn(HotkeyEvent) + Send + 'static) -> Self {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("hotkey".into())
                .stack_size(128 * 1024)
                .spawn(move || unsafe {
                    let mut machine = Machine::default();
                    machine.set_hotkey(hotkey);
                    CTX.set(Some(Ctx { machine, sink: Box::new(sink) }));
                    let mut msg = MSG::default();
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE); // creates the queue
                    let _ = tx.send(GetCurrentThreadId());
                    run();
                })
                .expect("hotkey thread");
            Self { thread: rx.recv().unwrap_or(0) }
        }

        pub fn set_hotkey(&self, hk: Hotkey) {
            self.post(SET_HOTKEY, hk.mods as usize, hk.key as isize);
        }

        pub fn capture(&self) {
            self.post(CAPTURE, 0, 0);
        }

        /// Windows can drop low-level hooks across sleep; call after resume/unlock.
        pub fn rehook(&self) {
            self.post(REHOOK, 0, 0);
        }

        /// While armed, Escape cancels the session instead of reaching the app.
        pub fn arm_escape(&self, on: bool) {
            ESC_ARMED.store(on, Ordering::Relaxed);
        }

        fn post(&self, msg: u32, w: usize, l: isize) {
            unsafe {
                let _ = PostThreadMessageW(self.thread, msg, WPARAM(w), LPARAM(l));
            }
        }
    }

    unsafe fn install() -> Option<HHOOK> {
        let module = GetModuleHandleW(None).ok()?;
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), Some(module.into()), 0).ok()
    }

    unsafe fn run() {
        let mut hook = install();
        let mut timer = 0;
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            match msg.message {
                SET_HOTKEY => with_ctx(|c| {
                    c.machine.set_hotkey(Hotkey { mods: msg.wParam.0 as u8, key: msg.lParam.0 as u16 })
                }),
                CAPTURE => {
                    with_ctx(|c| c.machine.begin_capture());
                    timer = SetTimer(Some(HWND::default()), timer, CAPTURE_TIMEOUT_MS, None);
                }
                WM_TIMER => {
                    let _ = KillTimer(None, timer);
                    with_ctx(|c| {
                        if c.machine.capture.is_some() {
                            c.machine.end_capture();
                            (c.sink)(HotkeyEvent::Captured(None));
                        }
                    });
                }
                REHOOK => {
                    if let Some(h) = hook.take() {
                        let _ = UnhookWindowsHookEx(h);
                    }
                    hook = install();
                }
                _ => {}
            }
        }
    }

    fn with_ctx(f: impl FnOnce(&mut Ctx)) {
        CTX.with_borrow_mut(|c| {
            if let Some(c) = c {
                f(c)
            }
        });
    }

    unsafe extern "system" fn proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
            // AltGr arrives as a phantom left Ctrl (scan code 0x21D) plus right Alt.
            let ignored = k.dwExtraInfo == INJECTED || k.scanCode == 0x21D;
            if !ignored {
                let down = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                let mut swallow = false;
                let mut mask = false;
                with_ctx(|c| {
                    let out = c.machine.on_key(k.vkCode as u16, down, ESC_ARMED.load(Ordering::Relaxed), |vk| {
                        GetAsyncKeyState(vk as i32) < 0
                    });
                    if let Some(e) = out.event {
                        (c.sink)(e);
                    }
                    swallow = out.swallow;
                    mask = out.mask_menu;
                });
                if mask {
                    crate::text_injector::send_keys(&[(0xE8, true), (0xE8, false)]);
                }
                if swallow {
                    return LRESULT(1);
                }
            }
        }
        CallNextHookEx(None, code, w, l)
    }

    fn key_name(vk: u16) -> String {
        let fixed = match vk {
            0x5D => "Menü",
            0x20 => "Leertaste",
            0x13 => "Pause",
            0x14 => "Feststelltaste",
            0xA3 => "Strg rechts",
            0xA5 => "Alt rechts",
            _ => "",
        };
        if !fixed.is_empty() {
            return fixed.into();
        }
        if (0x70..=0x87).contains(&vk) {
            return format!("F{}", vk - 0x6F);
        }
        unsafe {
            let sc = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX);
            let ext = if sc & 0xFF00 != 0 || matches!(vk, 0x21..=0x2E) { 1 << 24 } else { 0 };
            let mut buf = [0u16; 32];
            let n = GetKeyNameTextW((((sc & 0xFF) << 16) | ext) as i32, &mut buf);
            if n > 0 { String::from_utf16_lossy(&buf[..n as usize]) } else { format!("Taste {vk}") }
        }
    }

    impl Hotkey {
        pub fn labels(&self) -> Vec<String> {
            let mut v: Vec<String> = [(CTRL, "Strg"), (ALT, "Alt"), (SHIFT, "Umschalt"), (WIN, "Win")]
                .iter()
                .filter(|(m, _)| self.mods & m != 0)
                .map(|(_, n)| n.to_string())
                .collect();
            if self.key != 0 {
                v.push(key_name(self.key));
            }
            v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HotkeyEvent::*;

    fn feed(m: &mut Machine, keys: &[(u16, bool)], esc: bool) -> Vec<(bool, Option<HotkeyEvent>)> {
        keys.iter()
            .map(|&(vk, d)| {
                let o = m.on_key(vk, d, esc, |_| true);
                (o.swallow, o.event)
            })
            .collect()
    }

    fn with(mods: u8, key: u16) -> Machine {
        let mut m = Machine::default();
        m.set_hotkey(Hotkey { mods, key });
        m
    }

    #[test]
    fn hold_single_key_ignores_repeat() {
        let r = feed(&mut with(0, 0x5D), &[(0x5D, true), (0x5D, true), (0x5D, false)], false);
        assert_eq!(r, [(true, Some(Press)), (true, None), (true, Some(Release))]);
    }

    #[test]
    fn modifiers_must_match_exactly() {
        let mut m = with(CTRL, 0x44);
        let r = feed(&mut m, &[(0xA2, true), (0xA0, true), (0x44, true), (0x44, false)], false);
        assert!(r.iter().all(|x| *x == (false, None)));
        let r = feed(&mut m, &[(0xA0, false), (0x44, true), (0xA2, false), (0x44, false)], false);
        assert_eq!(r, [(false, None), (true, Some(Press)), (false, None), (true, Some(Release))]);
    }

    #[test]
    fn modifier_only_combo() {
        let mut m = with(CTRL | WIN, 0);
        let r = feed(&mut m, &[(0xA2, true), (0x5B, true), (0x5B, true), (0x5B, false), (0xA2, false)], false);
        assert_eq!(r[1], (false, Some(Press)));
        assert_eq!(r[2], (false, None));
        assert_eq!(r[3], (false, Some(Release)));
        assert_eq!(r[4], (false, None));
        // Ctrl+Win+D (new desktop) must pass through and discard the recording.
        let r = feed(&mut m, &[(0xA2, true), (0x5B, true), (0x44, true), (0x44, false), (0x5B, false)], false);
        assert_eq!(r[2], (false, Some(Abort)));
        assert_eq!(r[4], (false, None));
    }

    #[test]
    fn win_and_alt_mask_the_menu() {
        let mut m = with(CTRL | WIN, 0);
        m.on_key(0xA2, true, false, |_| true);
        assert!(m.on_key(0x5B, true, false, |_| true).mask_menu);
        assert!(!with(0, 0x5D).on_key(0x5D, true, false, |_| true).mask_menu);
    }

    #[test]
    fn escape_only_swallowed_when_armed() {
        let mut m = with(0, 0x5D);
        assert_eq!(feed(&mut m, &[(0x1B, true), (0x1B, false)], false), [(false, None), (false, None)]);
        assert_eq!(
            feed(&mut m, &[(0x1B, true), (0x1B, true), (0x1B, false)], true),
            [(true, Some(Cancel)), (true, None), (true, None)]
        );
    }

    #[test]
    fn escape_while_holding_does_not_emit_release() {
        let mut m = with(0, 0x77);
        let r = feed(&mut m, &[(0x77, true), (0x1B, true), (0x1B, false), (0x77, false)], true);
        assert_eq!(r[1].1, Some(Cancel));
        assert_eq!(r[3].1, None);
    }

    #[test]
    fn lost_key_up_recovers() {
        let mut m = with(0, 0x77);
        m.on_key(0x5B, true, false, |_| true); // Win+L: the key-up is never seen
        assert_eq!(m.on_key(0x77, true, false, |_| false).event, Some(Press));
    }

    #[test]
    fn capture_combinations() {
        let cap = |keys: &[(u16, bool)]| {
            let mut m = with(0, 0x5D);
            m.begin_capture();
            feed(&mut m, keys, false).into_iter().find_map(|x| x.1)
        };
        assert_eq!(cap(&[(0x5D, true), (0x5D, false)]), Some(Captured(Some(Hotkey { mods: 0, key: 0x5D }))));
        assert_eq!(
            cap(&[(0xA2, true), (0x5B, true), (0x5B, false)]),
            Some(Captured(Some(Hotkey { mods: CTRL | WIN, key: 0 })))
        );
        assert_eq!(
            cap(&[(0xA2, true), (0xA4, true), (0x44, true), (0x44, false)]),
            Some(Captured(Some(Hotkey { mods: CTRL | ALT, key: 0x44 })))
        );
        assert_eq!(cap(&[(0x41, true), (0x41, false)]), None); // a bare letter would block typing
        assert_eq!(cap(&[(0xA0, true), (0x41, true), (0x41, false)]), None);
        assert_eq!(cap(&[(0x1B, true)]), Some(Captured(None)));
    }
}
