//! Main process: ties hotkey, microphone, provider, injector and overlay together.

use crate::animations::{Phase, Preset};
use crate::audio_capture::{has_speech, set_mic_mute, AudioMuteGuard, Level, Notice, Recorder};
use crate::hotkey_manager::{HotkeyEvent, HotkeyManager};
use crate::overlay_ui::Overlay;
use crate::settings_store::{Mode, Settings};
use crate::text_injector::{InjectResult, TextInjector};
use crate::transcription_providers::{create, CancelToken, TranscribeError, TranscriptionProvider};
use crate::tray;
use std::cell::RefCell;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = w!("BlitztextMain");
const WM_EVENT: u32 = WM_APP + 1;
// Sent by the settings process.
pub const WM_RELOAD: u32 = WM_APP + 20;
pub const WM_PREVIEW: u32 = WM_APP + 21;
pub const WM_CAPTURE: u32 = WM_APP + 22;
pub const WM_SHOW_SETTINGS: u32 = WM_APP + 23;

/// A shorter hold is an accidental tap.
const MIN_HOLD: Duration = Duration::from_millis(250);
/// Second press within this window locks hands-free recording in Hold mode.
const DOUBLE_TAP: Duration = Duration::from_millis(450);

enum Event {
    Hotkey(HotkeyEvent),
    Mic(u64, Notice),
    Text(u64, Outcome),
    Injected(u64, InjectResult),
}

enum Outcome {
    Text(String),
    Silence,
    Error(TranscribeError),
}

/// Posts events from any thread into the main window's queue.
#[derive(Clone)]
struct Mailbox {
    tx: Sender<Event>,
    hwnd: usize,
}

impl Mailbox {
    fn post(&self, e: Event) {
        let _ = self.tx.send(e);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_EVENT, WPARAM(0), LPARAM(0));
        }
    }
}

struct Session {
    id: u64,
    /// Sending finishes the recording; dropping it unsent discards the recording.
    finish: Option<Sender<()>>,
    cancel: CancelToken,
    started: Instant,
    /// Double-tap hands-free lock (stays recording on key release until next press).
    locked: bool,
}

struct App {
    settings: Settings,
    overlay: Overlay,
    injector: TextInjector,
    hotkeys: HotkeyManager,
    level: Level,
    session: Option<Session>,
    last_tap: Option<Instant>,
    /// The session the overlay currently reports on.
    last_id: u64,
    mailbox: Mailbox,
    rx: Receiver<Event>,
    icon: HICON,
    capture_reply: Option<HWND>,
}

thread_local!(static APP: RefCell<Option<App>> = const { RefCell::new(None) });

fn with_app(f: impl FnOnce(&mut App)) {
    APP.with_borrow_mut(|a| {
        if let Some(a) = a {
            f(a)
        }
    })
}

/// Records, then transcribes. The model loads (or the connection opens) meanwhile.
fn run_session(
    mut provider: Box<dyn TranscriptionProvider>,
    device: String,
    mute_output: bool,
    auto_mute_mic: bool,
    level: Level,
    cancel: CancelToken,
    finish: Receiver<()>,
    id: u64,
    mailbox: Mailbox,
) {
    let mute_guard = AudioMuteGuard::enter(mute_output, auto_mute_mic, &device);
    let notices = mailbox.clone();
    let Ok(recorder) = Recorder::start(device, level, move |n| notices.post(Event::Mic(id, n))) else {
        return mailbox.post(Event::Mic(id, Notice::Failed));
    };
    let c = cancel.clone();
    let warm = std::thread::spawn(move || {
        let _ = provider.on_recording_start(&c); // `transcribe` retries and reports
        provider
    });
    if finish.recv().is_err() {
        return; // dropping mute_guard, recorder and provider restores audio & closes sidecar
    }
    let pcm = recorder.finish();
    drop(mute_guard); // restore Windows output and re-mute mic immediately after speech ends
    let outcome = if !has_speech(&pcm) {
        cancel.cancel();
        Outcome::Silence
    } else {
        let Ok(mut provider) = warm.join() else { return };
        match provider.transcribe(&pcm, &cancel) {
            Ok(t) if t.trim().is_empty() => Outcome::Silence,
            Ok(t) => Outcome::Text(t.trim().to_string()),
            Err(TranscribeError::Cancelled) => return,
            Err(e) => Outcome::Error(e),
        }
    };
    if !cancel.is_cancelled() || matches!(outcome, Outcome::Silence) {
        mailbox.post(Event::Text(id, outcome));
    }
}

impl App {
    fn preset(&self) -> Preset {
        self.settings.preset
    }

    fn dark(&self) -> bool {
        self.settings.theme.is_dark()
    }

    fn pos(&self) -> crate::settings_store::OverlayPosition {
        self.settings.position
    }

    fn recording(&self) -> Option<&Session> {
        self.session.as_ref().filter(|s| s.finish.is_some())
    }

    fn set_session(&mut self, s: Option<Session>) {
        self.hotkeys.arm_escape(s.is_some());
        self.session = s;
    }

    fn begin(&mut self, locked: bool) {
        let provider = match create(&self.settings) {
            Ok(p) => p,
            Err(e) => return self.overlay.error(e.short(), self.preset(), self.dark(), self.pos()),
        };
        self.last_id += 1;
        let (id, cancel) = (self.last_id, CancelToken::default());
        let (tx, rx) = channel();
        let (device, mute_out, auto_mute, level, c, m) = (
            self.settings.microphone.clone(),
            self.settings.mute_output,
            self.settings.auto_mute_mic,
            self.level.clone(),
            cancel.clone(),
            self.mailbox.clone(),
        );
        std::thread::spawn(move || run_session(provider, device, mute_out, auto_mute, level, c, rx, id, m));
        self.set_session(Some(Session { id, finish: Some(tx), cancel, started: Instant::now(), locked }));
        self.overlay.show(Phase::Recording, self.preset(), self.dark(), self.pos());
    }

    fn finish(&mut self) {
        if let Some(tx) = self.session.as_mut().and_then(|s| s.finish.take()) {
            let _ = tx.send(());
            self.overlay.show(Phase::Transcribing, self.preset(), self.dark(), self.pos());
        }
    }

    fn discard(&mut self) {
        if let Some(s) = &self.session {
            s.cancel.cancel();
            self.set_session(None);
            self.overlay.hide();
        }
    }

    fn on_hotkey(&mut self, e: HotkeyEvent) {
        match (e, self.settings.mode) {
            (HotkeyEvent::Press, Mode::Toggle) if self.recording().is_some() => self.finish(),
            (HotkeyEvent::Press, Mode::Hold) if self.recording().is_some_and(|s| s.locked) => {
                self.last_tap = None;
                self.finish();
            }
            (HotkeyEvent::Press, Mode::Hold) if self.recording().is_none() => {
                let locked = self.last_tap.take().is_some_and(|t| t.elapsed() <= DOUBLE_TAP);
                self.begin(locked);
            }
            (HotkeyEvent::Press, _) if self.recording().is_none() => self.begin(false),
            (HotkeyEvent::Release, Mode::Hold) => match self.recording().map(|s| (s.locked, s.started.elapsed())) {
                Some((true, _)) => {} // hands-free locked: keep recording until next press
                Some((false, held)) if held < MIN_HOLD => {
                    self.last_tap = Some(Instant::now());
                    self.discard();
                }
                Some((false, _)) => {
                    self.last_tap = None;
                    self.finish();
                }
                None => {}
            },
            (HotkeyEvent::Cancel, _) => {
                self.last_tap = None;
                self.discard();
            }
            (HotkeyEvent::Abort, _) if self.recording().is_some() => {
                self.last_tap = None;
                self.discard();
            }
            (HotkeyEvent::Captured(hk), _) => {
                if let Some(to) = self.capture_reply.take() {
                    let packed = hk.map_or(0, |h| 1 << 31 | (h.mods as usize) << 16 | h.key as usize);
                    unsafe {
                        let _ = PostMessageW(Some(to), WM_CAPTURE, WPARAM(packed), LPARAM(0));
                    }
                }
            }
            _ => {}
        }
    }

    fn handle(&mut self, e: Event) {
        let current = |app: &Self, id| app.session.as_ref().is_some_and(|s| s.id == id);
        match e {
            Event::Hotkey(h) => self.on_hotkey(h),
            Event::Mic(id, Notice::Failed) if current(self, id) => {
                if let Some(s) = &self.session {
                    s.cancel.cancel();
                }
                self.set_session(None);
                self.overlay.error("No microphone", self.preset(), self.dark(), self.pos());
            }
            Event::Mic(id, Notice::LimitReached) if current(self, id) => self.finish(),
            Event::Mic(..) => {}
            Event::Text(id, outcome) => {
                let mine = current(self, id);
                if mine {
                    self.set_session(None);
                }
                match outcome {
                    // An older dictation still lands even if a new one is running.
                    Outcome::Text(t) => {
                        let m = self.mailbox.clone();
                        self.injector.insert(t, move |r| m.post(Event::Injected(id, r)));
                    }
                    Outcome::Silence if mine => self.overlay.error("No speech", self.preset(), self.dark(), self.pos()),
                    Outcome::Error(e) if mine => self.overlay.error(e.short(), self.preset(), self.dark(), self.pos()),
                    _ => {}
                }
            }
            Event::Injected(id, r) if id == self.last_id => match r {
                InjectResult::Inserted => self.overlay.show(Phase::Inserted, self.preset(), self.dark(), self.pos()),
                InjectResult::OnClipboard => {
                    self.overlay.error("Copied to clipboard", self.preset(), self.dark(), self.pos())
                }
            },
            Event::Injected(..) => {}
        }
    }
}

fn open_settings() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--settings").spawn();
    }
}

fn quit(hwnd: HWND) {
    with_app(|a| {
        a.discard();
        if a.settings.auto_mute_mic {
            set_mic_mute(&a.settings.microphone, false);
        }
    });
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    thread_local!(static TASKBAR: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    match msg {
        WM_EVENT => with_app(|a| {
            while let Ok(e) = a.rx.try_recv() {
                a.handle(e);
            }
        }),
        tray::WM_TRAY => match tray::on_message(hwnd, l) {
            Some(tray::Choice::Settings) => open_settings(),
            Some(tray::Choice::Quit) => quit(hwnd),
            None => {}
        },
        WM_RELOAD => with_app(|a| {
            let old_mute = a.settings.auto_mute_mic;
            let old_mic = a.settings.microphone.clone();
            a.settings = Settings::load();
            a.hotkeys.set_hotkey(a.settings.hotkey);
            if a.recording().is_none() {
                if old_mute && (!a.settings.auto_mute_mic || old_mic != a.settings.microphone) {
                    set_mic_mute(&old_mic, false);
                }
                if a.settings.auto_mute_mic {
                    set_mic_mute(&a.settings.microphone, true);
                }
            }
        }),
        WM_PREVIEW => with_app(|a| {
            if a.session.is_none() {
                a.overlay.preview(Preset::from_index(w.0), a.dark(), a.pos());
            }
        }),
        WM_CAPTURE => with_app(|a| {
            a.capture_reply = Some(HWND(w.0 as _));
            a.hotkeys.capture();
        }),
        WM_SHOW_SETTINGS => open_settings(),
        WM_POWERBROADCAST if w.0 as u32 == PBT_APMRESUMEAUTOMATIC => with_app(|a| a.hotkeys.rehook()),
        WM_WTSSESSION_CHANGE => with_app(|a| match w.0 as u32 {
            WTS_SESSION_LOCK => a.discard(),
            WTS_SESSION_UNLOCK => a.hotkeys.rehook(),
            _ => {}
        }),
        WM_CLOSE => quit(hwnd),
        WM_DESTROY => {
            tray::remove(hwnd);
            unsafe { PostQuitMessage(0) };
        }
        m if m == TASKBAR.with(|t| *t) => with_app(|a| tray::add(hwnd, a.icon)),
        _ => return unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
    LRESULT(0)
}

pub fn run(autostart: bool) {
    unsafe {
        let _single = CreateMutexW(None, false, w!("Local\\BlitztextMain"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let (false, Ok(main)) = (autostart, FindWindowW(CLASS, None)) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(main), WM_SHOW_SETTINGS, WPARAM(0), LPARAM(0));
            }
            return;
        }
        let Ok(module) = GetModuleHandleW(None) else { return };
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        // Top-level (not message-only) so taskbar and power broadcasts arrive.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("Blitztext"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);

        let settings = Settings::load();
        if settings.auto_mute_mic {
            set_mic_mute(&settings.microphone, true);
        }
        let (tx, rx) = channel();
        let mailbox = Mailbox { tx, hwnd: hwnd.0 as usize };
        let (level, m, icon) = (Level::default(), mailbox.clone(), tray::app_icon());
        APP.set(Some(App {
            overlay: Overlay::start(level.clone()),
            injector: TextInjector::start(),
            hotkeys: HotkeyManager::start(settings.hotkey, move |e| m.post(Event::Hotkey(e))),
            settings,
            level,
            session: None,
            last_tap: None,
            last_id: 0,
            mailbox,
            rx,
            icon,
            capture_reply: None,
        }));
        tray::add(hwnd, icon);
        if !autostart {
            open_settings();
        }
        // Background auto-update check (20s after start, then every 6h). Zero idle RAM.
        std::thread::Builder::new()
            .name("updater".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                std::thread::sleep(Duration::from_secs(20));
                loop {
                    if Settings::load().auto_update {
                        if let Ok(Some(rel)) = crate::updater::check_latest() {
                            if crate::updater::download_and_install(&rel, false).is_ok() {
                                return;
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_secs(6 * 3600));
                }
            })
            .ok();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
}
