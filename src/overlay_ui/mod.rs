//! The capsule: a click-through window that never takes focus, on its own thread.

mod renderer;

use crate::animations::{preview_level, Frame, Phase, Preset, Scene, CAPSULE_H};
use crate::audio_capture::Level;
use crate::settings_store::OverlayPosition;
use renderer::Renderer;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};
use windows::core::{w, Interface, Result, BOOL};
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::WinRT::Composition::*;
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;
use windows_numerics::Vector2;

const WIN_W: f32 = 420.0;
const WIN_H: f32 = 208.0;
const CENTER_X: f32 = WIN_W / 2.0;
const CENTER_Y: f32 = 96.0;
const TASKBAR_GAP: f32 = 14.0;
/// The GPU device is released after this long without a dictation (first frame then takes ~250 ms).
const KEEP_GPU: Duration = Duration::from_secs(600);
const GLASS_ALPHA: f32 = 0.91;

enum Command {
    Show(Phase, Preset, bool, OverlayPosition, String),
    Hide,
    Preview(Preset, bool, OverlayPosition),
}

pub struct Overlay {
    tx: Sender<Command>,
    hwnd: usize,
}

impl Overlay {
    pub fn start(level: Level) -> Self {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        std::thread::Builder::new()
            .name("overlay".into())
            .spawn(move || {
                if let Ok(mut t) = Thread::new(level, rx) {
                    let _ = ready_tx.send(t.hwnd.0 as usize);
                    t.run();
                }
            })
            .expect("overlay thread");
        Self { tx, hwnd: ready_rx.recv().unwrap_or(0) }
    }

    pub fn show(&self, phase: Phase, preset: Preset, dark: bool, pos: OverlayPosition) {
        self.send(Command::Show(phase, preset, dark, pos, String::new()));
    }

    pub fn error(&self, text: &str, preset: Preset, dark: bool, pos: OverlayPosition) {
        self.send(Command::Show(Phase::Error, preset, dark, pos, text.into()));
    }

    pub fn hide(&self) {
        self.send(Command::Hide);
    }

    /// Plays recording, transcribing and inserted with a synthetic voice.
    pub fn preview(&self, preset: Preset, dark: bool, pos: OverlayPosition) {
        self.send(Command::Preview(preset, dark, pos));
    }

    fn send(&self, c: Command) {
        let _ = self.tx.send(c);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

/// Frosted backdrop (blurred by the compositor) under the Direct2D layer.
struct Layers {
    compositor: Compositor,
    root: ContainerVisual,
    backdrop: SpriteVisual,
    clip: RectangleClip,
    _target: DesktopWindowTarget,
}

impl Layers {
    unsafe fn new(hwnd: HWND) -> Result<Self> {
        let compositor = Compositor::new()?;
        let target = compositor.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?;
        let root = compositor.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        target.SetRoot(&root)?;
        let backdrop = compositor.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        backdrop.SetBrush(&compositor.CreateHostBackdropBrush()?)?;
        let clip = compositor.CreateRectangleClip()?;
        backdrop.SetClip(&clip)?;
        root.Children()?.InsertAtBottom(&backdrop)?;
        Ok(Self { compositor, root, backdrop, clip, _target: target })
    }

    unsafe fn attach(&self, r: &Renderer) -> Result<SpriteVisual> {
        let surface = self.compositor.cast::<ICompositorInterop>()?.CreateCompositionSurfaceForSwapChain(&r.swapchain)?;
        let sprite = self.compositor.CreateSpriteVisual()?;
        sprite.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        sprite.SetBrush(&self.compositor.CreateSurfaceBrushWithSurface(&surface)?)?;
        self.root.Children()?.InsertAtTop(&sprite)?;
        Ok(sprite)
    }

    /// Keeps the frosted area just inside the capsule drawn on top of it.
    fn follow(&self, f: &Frame, px: f32, frosted: bool) -> Result<()> {
        let sx = f.scale * f.scale_x * px;
        let sy = f.scale * f.scale_y * px;
        let (hw, hh) = ((f.width / 2.0 - 1.0) * sx, (f.height / 2.0 - 1.0) * sy);
        let (cx, cy) = (CENTER_X * px, (CENTER_Y + f.offset_y) * px);
        self.clip.SetLeft(cx - hw)?;
        self.clip.SetRight(cx + hw)?;
        self.clip.SetTop(cy - hh)?;
        self.clip.SetBottom(cy + hh)?;
        let r = Vector2 { X: hh.max(0.0).min(hw.max(0.0)), Y: hh.max(0.0).min(hw.max(0.0)) };
        self.clip.SetTopLeftRadius(r)?;
        self.clip.SetTopRightRadius(r)?;
        self.clip.SetBottomLeftRadius(r)?;
        self.clip.SetBottomRightRadius(r)?;
        let sharp = 1.0 - (f.blur / 5.0).clamp(0.0, 1.0);
        self.backdrop.SetOpacity(if frosted { f.opacity.clamp(0.0, 1.0) * sharp } else { 0.0 })
    }
}

struct Thread {
    hwnd: HWND,
    level: Level,
    rx: Receiver<Command>,
    scene: Scene,
    error: String,
    preview: Option<(Preset, Instant, u8)>,
    layers: Layers,
    gpu: Option<(Renderer, SpriteVisual)>,
    frosted: bool,
    dark: bool,
    position: OverlayPosition,
    last_used: Instant,
    _queue: DispatcherQueueController,
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn transparency_enabled() -> bool {
    let (mut on, mut size) = (1u32, 4u32);
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut on as *mut u32 as *mut _),
            Some(&mut size),
        );
    }
    on != 0
}

impl Thread {
    fn new(level: Level, rx: Receiver<Command>) -> Result<Self> {
        unsafe {
            let queue = CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_STA,
            })?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("InstantDictateOverlay"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
                class.lpszClassName,
                w!("InstantDictate Overlay"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let on = BOOL(1);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
            Ok(Self {
                layers: Layers::new(hwnd)?,
                hwnd,
                level,
                rx,
                scene: Scene::new(),
                error: String::new(),
                preview: None,
                gpu: None,
                frosted: true,
                dark: false,
                position: OverlayPosition::Bottom,
                last_used: Instant::now(),
                _queue: queue,
            })
        }
    }

    fn run(&mut self) {
        let mut last = Instant::now();
        loop {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            while let Ok(c) = self.rx.try_recv() {
                self.preview = None;
                match c {
                    Command::Show(phase, preset, dark, pos, text) => {
                        if phase == Phase::Error {
                            self.error = text;
                        }
                        self.set_dark(dark);
                        let moved = self.position != pos;
                        self.position = pos;
                        if moved && self.scene.visible() {
                            self.place();
                        }
                        self.show(phase, preset);
                    }
                    Command::Hide => self.scene.hide(),
                    Command::Preview(p, dark, pos) => {
                        self.set_dark(dark);
                        let moved = self.position != pos;
                        self.position = pos;
                        if moved && self.scene.visible() {
                            self.place();
                        }
                        self.preview = Some((p, Instant::now(), 0));
                        self.show(Phase::Recording, p);
                    }
                }
                last = Instant::now();
            }
            if self.scene.visible() {
                if let Some((r, _)) = &self.gpu {
                    r.wait();
                }
                let now = Instant::now();
                self.tick((now - last).as_secs_f32().min(0.05));
                last = now;
            } else {
                self.idle();
            }
        }
    }

    fn idle(&mut self) {
        let left = KEEP_GPU.saturating_sub(self.last_used.elapsed());
        if left.is_zero() {
            self.release();
        }
        let ms = if self.gpu.is_some() { left.as_millis() as u32 + 1 } else { u32::MAX };
        unsafe {
            MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }

    fn release(&mut self) {
        if let Some((_, sprite)) = self.gpu.take() {
            let _ = self.layers.root.Children().and_then(|c| c.Remove(&sprite));
        }
    }

    fn set_dark(&mut self, dark: bool) {
        if self.dark != dark {
            self.dark = dark;
            self.release();
        }
    }

    fn show(&mut self, phase: Phase, preset: Preset) {
        if !self.scene.visible() {
            self.place();
        } else if self.gpu.is_none() {
            self.place();
        }
        if let Some((r, _)) = &mut self.gpu {
            if phase == Phase::Error {
                r.set_error(&self.error);
            }
            self.scene.set_text_widths(r.widths());
        }
        self.scene.show(phase, preset);
    }

    /// Bottom centre of the monitor the user is working on.
    fn place(&mut self) {
        unsafe {
            let front = GetForegroundWindow();
            let monitor = if front.is_invalid() {
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                MonitorFromPoint(p, MONITOR_DEFAULTTOPRIMARY)
            } else {
                MonitorFromWindow(front, MONITOR_DEFAULTTOPRIMARY)
            };
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut info);
            let (mut dpi, mut _y) = (96, 96);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut _y);

            let frosted = transparency_enabled();
            if frosted != self.frosted
                || self.gpu.as_ref().is_some_and(|(r, _)| r.dpi != dpi as f32 || r.dark != self.dark)
            {
                self.release();
            }
            self.frosted = frosted;
            self.prepare(dpi as f32);

            let px = |dip: f32| (dip * dpi as f32 / 96.0).round() as i32;
            let (wx, wy) = match self.position {
                OverlayPosition::Bottom => (
                    (info.rcWork.left + info.rcWork.right) / 2 - px(CENTER_X),
                    info.rcWork.bottom - px(TASKBAR_GAP + CAPSULE_H / 2.0) - px(CENTER_Y),
                ),
                OverlayPosition::Top => (
                    (info.rcWork.left + info.rcWork.right) / 2 - px(CENTER_X),
                    info.rcWork.top + px(16.0 + CAPSULE_H / 2.0) - px(CENTER_Y),
                ),
                OverlayPosition::Right => (
                    info.rcWork.right - px(18.0 + 115.0) - px(CENTER_X),
                    (info.rcWork.top + info.rcWork.bottom) / 2 - px(CENTER_Y),
                ),
            };
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                wx,
                wy,
                px(WIN_W),
                px(WIN_H),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    fn prepare(&mut self, dpi: f32) {
        if self.gpu.is_some() {
            return;
        }
        let alpha = if self.frosted { if self.dark { 0.88 } else { GLASS_ALPHA } } else { 1.0 };
        self.gpu = Renderer::new(dpi, alpha, self.dark).ok().and_then(|mut r| {
            r.set_error(&self.error);
            let sprite = unsafe { self.layers.attach(&r) }.ok()?;
            Some((r, sprite))
        });
    }

    fn tick(&mut self, dt: f32) {
        let mut level = self.level.get();
        if let Some((preset, since, step)) = self.preview {
            let t = since.elapsed().as_secs_f32();
            level = preview_level(t);
            let next = match step {
                0 if t > 2.2 => Some(Phase::Transcribing),
                1 if t > 3.5 => Some(Phase::Inserted),
                _ => None,
            };
            if let Some(phase) = next {
                self.preview = Some((preset, since, step + 1));
                self.scene.show(phase, preset);
            }
        }
        let frame = self.scene.step(dt, level);
        self.last_used = Instant::now();

        let Some((r, _)) = &self.gpu else {
            std::thread::sleep(Duration::from_millis(16));
            return self.hide_when_done();
        };
        let dpi = r.dpi;
        let drawn = r.draw(&frame).and_then(|_| r.present());
        let _ = self.layers.follow(&frame, dpi / 96.0, self.frosted);
        if drawn.is_err() {
            // Driver reset or GPU change: start over with a fresh device.
            self.release();
            self.prepare(dpi);
        }
        self.hide_when_done();
    }

    fn hide_when_done(&mut self) {
        if !self.scene.visible() {
            self.preview = None;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}
