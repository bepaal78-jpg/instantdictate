//! Pure animation model: state in, drawable `Frame` out. No Windows calls, so
//! every preset can be unit-tested. All lengths are DIPs.

mod spring;
mod waveform;

pub use spring::Spring;
pub use waveform::{Waveform, BARS};

use serde::{Deserialize, Serialize};

pub const CAPSULE_H: f32 = 48.0;
pub const BAR_W: f32 = 2.6;
pub const BAR_PITCH: f32 = 5.0;
pub const BAR_MAX_H: f32 = 28.0;
/// Horizontal centre of the status icon and start of the content, from the capsule's left edge.
pub const ICON_X: f32 = CAPSULE_H / 2.0 + 1.0;
pub const CONTENT_X: f32 = 47.0;
const RECORDING_W: f32 = CONTENT_X + (BARS - 1) as f32 * BAR_PITCH + BAR_W + 20.0;
const INSERTED_HOLD: f32 = 0.9;
const ERROR_HOLD: f32 = 1.9;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Preset {
    #[default]
    DynamicIsland,
    FluidRise,
    LiquidExpansion,
    SonicBloom,
    OrbitalPulse,
    MagneticSnap,
}

impl Preset {
    pub fn from_index(i: usize) -> Self {
        [
            Self::DynamicIsland,
            Self::FluidRise,
            Self::LiquidExpansion,
            Self::SonicBloom,
            Self::OrbitalPulse,
            Self::MagneticSnap,
        ][i.min(5)]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Recording,
    Transcribing,
    Inserted,
    Error,
}

/// Rendered text widths, measured once by the renderer.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextWidths {
    pub transcribing: f32,
    pub inserted: f32,
    pub error: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub offset_y: f32,
    pub opacity: f32,
    pub blur: f32,
    /// Content-only scale around the capsule centre (Liquid Expansion collapse).
    pub content_scale: f32,
    /// Specular glass shimmer sweep (-1.0 = off, 0.0..1.0 = sweeping across pill).
    pub shimmer: f32,
    /// Expanding radial energy halo around capsule (0.0 = off, 0.0..1.0 = expanding).
    pub halo: f32,
    /// Opacity per phase, indexed by `Phase as usize`.
    pub layers: [f32; 4],
    pub bars: [f32; BARS],
    pub bar_alpha: [f32; BARS],
    /// 0..1 breathing of the record dot.
    pub pulse: f32,
    pub dots: [f32; 3],
    pub check_scale: f32,
    pub check_draw: f32,
}

pub struct Scene {
    preset: Preset,
    phase: Phase,
    visible: bool,
    leaving: bool,
    phase_t: f32,
    total_t: f32,
    leave_t: f32,
    width: Spring,
    scale: Spring,
    scale_x: Spring,
    scale_y: Spring,
    offset_y: Spring,
    opacity: Spring,
    blur: Spring,
    content_scale: Spring,
    layers: [Spring; 4],
    check: Spring,
    reveal: [Spring; BARS],
    wave: Waveform,
    text: TextWidths,
}

impl Scene {
    pub fn new() -> Self {
        Self {
            preset: Preset::DynamicIsland,
            phase: Phase::Recording,
            visible: false,
            leaving: false,
            phase_t: 0.0,
            total_t: 0.0,
            leave_t: 0.0,
            width: Spring::new(CAPSULE_H, 380.0, 30.0),
            scale: Spring::new(1.0, 380.0, 30.0),
            scale_x: Spring::new(1.0, 420.0, 24.0),
            scale_y: Spring::new(1.0, 420.0, 24.0),
            offset_y: Spring::new(0.0, 280.0, 23.0),
            opacity: Spring::new(0.0, 700.0, 53.0),
            blur: Spring::new(0.0, 300.0, 34.0),
            content_scale: Spring::new(1.0, 380.0, 36.0),
            layers: [Spring::new(0.0, 420.0, 41.0); 4],
            check: Spring::new(0.0, 420.0, 24.0),
            reveal: [Spring::new(0.0, 340.0, 26.0); BARS],
            wave: Waveform::new(),
            text: TextWidths::default(),
        }
    }

    pub fn set_text_widths(&mut self, text: TextWidths) {
        self.text = text;
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    fn target_width(&self) -> f32 {
        match self.phase {
            Phase::Recording => RECORDING_W,
            Phase::Transcribing => CONTENT_X + self.text.transcribing + 22.0,
            Phase::Inserted => CONTENT_X + self.text.inserted + 22.0,
            Phase::Error => CONTENT_X + self.text.error + 22.0,
        }
    }

    /// Enters or cross-fades to `phase`. Interrupting any motion keeps its velocity.
    pub fn show(&mut self, phase: Phase, preset: Preset) {
        let entering = !self.visible;
        let returning = self.leaving;
        self.phase = phase;
        self.phase_t = 0.0;
        self.leaving = false;
        if entering {
            self.preset = preset;
            self.total_t = 0.0;
            self.visible = true;
            self.wave.reset();
            self.layers.iter_mut().for_each(|l| l.snap(0.0));
            self.prepare_entry();
        }
        if entering || returning {
            let staged = matches!(self.preset, Preset::LiquidExpansion | Preset::SonicBloom)
                && phase == Phase::Recording;
            for r in &mut self.reveal {
                r.snap(if staged { 0.0 } else { 1.0 });
            }
        }
        if phase == Phase::Inserted || phase == Phase::Error {
            self.check.snap(0.0);
            if self.preset == Preset::MagneticSnap {
                self.check.tune(560.0, 21.0);
            } else {
                self.check.tune(420.0, 24.0);
            }
            self.check.target = 1.0;
        }
        for (i, l) in self.layers.iter_mut().enumerate() {
            l.target = if i == phase as usize { 1.0 } else { 0.0 };
            // Outgoing content clears first so two labels never sit on top of each other.
            if l.target > 0.0 { l.tune(300.0, 34.0) } else { l.tune(900.0, 60.0) }
        }
        self.scale.target = 1.0;
        self.scale_x.target = 1.0;
        self.scale_y.target = 1.0;
        self.offset_y.target = 0.0;
        self.opacity.target = 1.0;
        self.blur.target = 0.0;
        self.content_scale.target = 1.0;
    }

    fn prepare_entry(&mut self) {
        self.offset_y.snap(0.0);
        self.blur.snap(0.0);
        self.content_scale.snap(1.0);
        self.opacity.snap(0.0);
        self.scale_x.tune(420.0, 24.0);
        self.scale_y.tune(420.0, 24.0);
        self.scale_x.snap(1.0);
        self.scale_y.snap(1.0);
        self.width.tune(380.0, 30.0);
        match self.preset {
            Preset::DynamicIsland => {
                self.width.snap(CAPSULE_H);
                self.scale.tune(520.0, 34.0);
                self.scale.snap(0.25);
            }
            Preset::FluidRise => {
                self.width.snap(self.target_width());
                self.scale.tune(260.0, 24.0);
                self.scale.snap(0.92);
                self.offset_y.tune(280.0, 22.0);
                self.offset_y.snap(44.0);
                self.blur.snap(7.0);
            }
            Preset::LiquidExpansion => {
                self.width.snap(self.target_width() * 0.55);
                self.width.tune(300.0, 25.0);
                self.scale.tune(300.0, 25.0);
                self.scale.snap(0.55);
                self.blur.snap(10.0);
            }
            Preset::SonicBloom => {
                self.width.snap(self.target_width() * 0.65);
                self.width.tune(360.0, 22.0);
                self.scale.tune(420.0, 24.0);
                self.scale.snap(0.85);
                self.scale_x.tune(400.0, 20.0);
                self.scale_y.tune(400.0, 20.0);
                self.scale_x.snap(0.45);
                self.scale_y.snap(1.38);
                self.offset_y.tune(320.0, 22.0);
                self.offset_y.snap(26.0);
            }
            Preset::OrbitalPulse => {
                self.width.snap(CAPSULE_H);
                self.width.tune(420.0, 26.0);
                self.scale.tune(440.0, 26.0);
                self.scale.snap(0.36);
                self.offset_y.tune(340.0, 20.0);
                self.offset_y.snap(54.0);
                self.blur.snap(5.0);
            }
            Preset::MagneticSnap => {
                self.width.snap(self.target_width());
                self.width.tune(560.0, 30.0);
                self.scale.tune(620.0, 28.0);
                self.scale.snap(0.92);
                self.scale_x.tune(620.0, 26.0);
                self.scale_y.tune(620.0, 26.0);
                self.scale_x.snap(1.16);
                self.scale_y.snap(0.45);
                self.offset_y.tune(540.0, 28.0);
                self.offset_y.snap(16.0);
            }
        }
    }

    pub fn hide(&mut self) {
        if !self.visible || self.leaving {
            return;
        }
        self.leaving = true;
        self.leave_t = 0.0;
        match self.preset {
            Preset::DynamicIsland => {} // width collapses first, see `step`
            Preset::FluidRise => {
                self.offset_y.tune(200.0, 28.0);
                self.offset_y.target = 44.0;
                self.scale.target = 0.94;
                self.blur.target = 6.0;
                self.opacity.target = 0.0;
                self.opacity.tune(260.0, 32.0);
            }
            Preset::LiquidExpansion => {
                self.content_scale.target = 0.35;
                self.layers.iter_mut().for_each(|l| {
                    l.target = 0.0;
                    l.tune(300.0, 34.0);
                });
                self.scale.target = 0.6;
                self.blur.target = 8.0;
                self.opacity.target = 0.0;
                self.opacity.tune(170.0, 26.0);
            }
            Preset::SonicBloom => {
                self.scale_x.tune(320.0, 28.0);
                self.scale_y.tune(320.0, 28.0);
                self.scale_x.target = 0.30;
                self.scale_y.target = 1.24;
                self.offset_y.target = 22.0;
                self.opacity.target = 0.0;
                self.opacity.tune(260.0, 32.0);
            }
            Preset::OrbitalPulse => {
                self.offset_y.tune(240.0, 26.0);
                self.offset_y.target = 36.0;
                self.blur.target = 4.0;
            }
            Preset::MagneticSnap => {
                self.scale_x.tune(520.0, 32.0);
                self.scale_y.tune(520.0, 32.0);
                self.scale_x.target = 1.12;
                self.scale_y.target = 0.20;
                self.opacity.target = 0.0;
                self.opacity.tune(480.0, 44.0);
            }
        }
    }

    /// Advances by `dt` seconds with the current microphone level (0..1).
    pub fn step(&mut self, dt: f32, level: f32) -> Frame {
        self.phase_t += dt;
        self.total_t += dt;

        match self.phase {
            Phase::Inserted if self.phase_t > INSERTED_HOLD => self.hide(),
            Phase::Error if self.phase_t > ERROR_HOLD => self.hide(),
            _ => {}
        }

        if self.leaving {
            self.leave_t += dt;
            match self.preset {
                Preset::DynamicIsland => {
                    self.width.target = CAPSULE_H;
                    if self.leave_t > 0.17 {
                        self.scale.target = 0.2;
                        self.opacity.target = 0.0;
                        self.opacity.tune(420.0, 41.0);
                    }
                }
                Preset::OrbitalPulse => {
                    self.width.target = CAPSULE_H;
                    if self.leave_t > 0.14 {
                        self.scale.target = 0.25;
                        self.opacity.target = 0.0;
                        self.opacity.tune(380.0, 38.0);
                    }
                }
                Preset::FluidRise | Preset::SonicBloom | Preset::MagneticSnap => {}
                Preset::LiquidExpansion => self.width.target = CAPSULE_H * 1.2,
            }
        } else {
            self.opacity.tune(700.0, 53.0);
            // The island/orb is a plain circle for a moment before it opens.
            let hold = matches!(self.preset, Preset::DynamicIsland | Preset::OrbitalPulse) && self.total_t < 0.085;
            self.width.target = if hold { CAPSULE_H } else { self.target_width() };
        }

        for s in [
            &mut self.width,
            &mut self.scale,
            &mut self.scale_x,
            &mut self.scale_y,
            &mut self.offset_y,
            &mut self.opacity,
            &mut self.blur,
            &mut self.content_scale,
        ] {
            s.step(dt);
        }
        if self.phase_t > 0.07 {
            self.check.step(dt);
        }
        // Incoming content waits until the outgoing one has mostly cleared.
        let first = self.total_t <= self.phase_t + 1e-4;
        for l in &mut self.layers {
            if l.target < 0.5 || first || self.phase_t > 0.06 {
                l.step(dt);
            }
        }
        let mid = (BARS / 2) as f32;
        for (i, r) in self.reveal.iter_mut().enumerate() {
            let delay = if self.preset == Preset::SonicBloom {
                0.05 + i as f32 * 0.011
            } else {
                0.10 + (i as f32 - mid).abs() * 0.011
            };
            if self.phase_t > delay {
                r.target = 1.0;
            }
            r.step(dt);
        }
        self.wave.step(dt, if self.phase == Phase::Recording && !self.leaving { level } else { 0.0 });

        if self.leaving && self.opacity.x < 0.012 {
            self.visible = false;
            self.leaving = false;
        }
        self.frame()
    }

    fn frame(&self) -> Frame {
        let width = self.width.x.max(CAPSULE_H);
        let mut bars = [0.0; BARS];
        let mut bar_alpha = [0.0; BARS];
        for i in 0..BARS {
            let r = self.reveal[i].x.max(0.0);
            bars[i] = BAR_W + (self.wave.height(i) * (BAR_MAX_H - BAR_W)) * r;
            // Bars dissolve toward the capsule's moving right edge instead of being cut.
            let right = CONTENT_X + i as f32 * BAR_PITCH + BAR_W;
            bar_alpha[i] = smoothstep((width - 8.0 - right) / 14.0) * r.min(1.0);
        }
        let t = self.phase_t;
        let dots = std::array::from_fn(|i| {
            let p = (t * 1.05 - i as f32 * 0.17).rem_euclid(1.0);
            (0.5 + 0.5 * (p * std::f32::consts::TAU).cos()).powf(1.6)
        });
        let shimmer = match self.preset {
            Preset::OrbitalPulse if !self.leaving && t < 0.65 => ((t - 0.08) / 0.52).clamp(-1.0, 1.4),
            Preset::MagneticSnap if !self.leaving && t < 0.42 => (t / 0.36).clamp(-1.0, 1.4),
            _ => -1.0,
        };
        let halo = match self.preset {
            Preset::SonicBloom if !self.leaving && t < 0.55 => (t / 0.55).clamp(0.0, 1.0),
            Preset::OrbitalPulse if !self.leaving && self.phase == Phase::Inserted && t < 0.50 => {
                (t / 0.50).clamp(0.0, 1.0)
            }
            _ => 0.0,
        };
        Frame {
            width,
            height: CAPSULE_H,
            scale: self.scale.x.max(0.0),
            scale_x: self.scale_x.x.max(0.05),
            scale_y: self.scale_y.x.max(0.05),
            offset_y: self.offset_y.x,
            opacity: self.opacity.x.clamp(0.0, 1.0),
            blur: self.blur.x.max(0.0),
            content_scale: self.content_scale.x.max(0.0),
            shimmer,
            halo,
            layers: std::array::from_fn(|i| self.layers[i].x.clamp(0.0, 1.0)),
            bars,
            bar_alpha,
            pulse: 0.5 - 0.5 * (self.total_t * 4.2).cos(),
            dots,
            check_scale: 0.6 + 0.4 * self.check.x,
            check_draw: smoothstep((t - 0.16) / 0.26),
        }
    }
}

pub fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Scripted run for the "Vorschau testen" button.
pub fn preview_level(t: f32) -> f32 {
    let syllables = (0.5 + 0.5 * (t * 9.3).sin()) * (0.65 + 0.35 * (t * 3.1 + 1.0).sin());
    (0.25 + 0.75 * syllables) * smoothstep((t - 0.35) / 0.3)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESETS: [Preset; 6] = [
        Preset::DynamicIsland,
        Preset::FluidRise,
        Preset::LiquidExpansion,
        Preset::SonicBloom,
        Preset::OrbitalPulse,
        Preset::MagneticSnap,
    ];

    fn scene() -> Scene {
        let mut s = Scene::new();
        s.set_text_widths(TextWidths { transcribing: 88.0, inserted: 60.0, error: 90.0 });
        s
    }

    fn run(s: &mut Scene, secs: f32, hz: f32) -> Vec<Frame> {
        (0..(secs * hz) as usize).map(|_| s.step(1.0 / hz, 0.7)).collect()
    }

    #[test]
    fn full_sequence_has_no_jumps_and_ends_hidden() {
        for preset in PRESETS {
            for hz in [60.0, 144.0] {
                let mut s = scene();
                let mut frames = vec![];
                s.show(Phase::Recording, preset);
                frames.extend(run(&mut s, 1.5, hz));
                s.show(Phase::Transcribing, preset);
                frames.extend(run(&mut s, 0.8, hz));
                s.show(Phase::Inserted, preset);
                frames.extend(run(&mut s, 2.0, hz));
                assert!(!s.visible(), "{preset:?} never hid");
                for p in frames.windows(2) {
                    let (a, b) = (&p[0], &p[1]);
                    assert!((a.width - b.width).abs() < 45.0 * 60.0 / hz, "{preset:?} width jump");
                    assert!((a.scale - b.scale).abs() < 0.2, "{preset:?} scale jump");
                    assert!((a.opacity - b.opacity).abs() < 0.35, "{preset:?} opacity jump");
                    assert!(b.width.is_finite() && b.width < RECORDING_W * 1.12);
                }
            }
        }
    }

    #[test]
    fn island_starts_as_circle_and_reaches_width() {
        let mut s = scene();
        s.show(Phase::Recording, Preset::DynamicIsland);
        assert!((s.step(1.0 / 60.0, 0.0).width - CAPSULE_H).abs() < 0.01);
        let last = *run(&mut s, 1.0, 60.0).last().unwrap();
        assert!((last.width - RECORDING_W).abs() < 0.5);
    }

    #[test]
    fn inserted_stays_readable_for_about_900_ms() {
        let mut s = scene();
        s.show(Phase::Inserted, Preset::FluidRise);
        assert!(run(&mut s, 0.9, 60.0).last().unwrap().opacity > 0.95);
        run(&mut s, 0.9, 60.0);
        assert!(!s.visible());
    }

    #[test]
    fn new_recording_can_interrupt_the_exit() {
        for preset in PRESETS {
            let mut s = scene();
            s.show(Phase::Recording, preset);
            run(&mut s, 0.5, 60.0);
            s.hide();
            run(&mut s, 0.1, 60.0);
            s.show(Phase::Recording, preset);
            let last = *run(&mut s, 1.0, 60.0).last().unwrap();
            assert!(s.visible() && last.opacity > 0.98 && last.scale > 0.98, "{preset:?}");
        }
    }

    #[test]
    fn spring_is_frame_rate_independent() {
        let go = |hz: f32| {
            let mut s = Spring::new(0.0, 380.0, 30.0);
            s.target = 100.0;
            (0..(0.2 * hz) as usize).for_each(|_| s.step(1.0 / hz));
            s.x
        };
        assert!((go(60.0) - go(240.0)).abs() < 1.0);
        let mut s = Spring::new(0.0, 380.0, 30.0);
        s.target = 1.0;
        (0..200).for_each(|_| s.step(0.01));
        assert!(s.settled(0.001));
    }
}
