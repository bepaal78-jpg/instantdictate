//! Turns one microphone level into 37 calm, organic bars.

pub const BARS: usize = 37;
const HIST: usize = 64;
const HIST_DT: f32 = 0.008;

pub struct Waveform {
    t: f32,
    level: f32,
    history: [f32; HIST],
    head: usize,
    acc: f32,
    heights: [f32; BARS],
}

impl Waveform {
    pub fn new() -> Self {
        Self { t: 0.0, level: 0.0, history: [0.0; HIST], head: 0, acc: 0.0, heights: [0.0; BARS] }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Relative bar height, 0..1.
    pub fn height(&self, i: usize) -> f32 {
        self.heights[i]
    }

    pub fn step(&mut self, dt: f32, level: f32) {
        self.t += dt;
        // Fast attack, slow release: speech onsets register at once, gaps fall softly.
        let tau = if level > self.level { 0.035 } else { 0.19 };
        self.level += (level.clamp(0.0, 1.0) - self.level) * (1.0 - (-dt / tau).exp());

        self.acc += dt;
        while self.acc >= HIST_DT {
            self.acc -= HIST_DT;
            self.head = (self.head + 1) % HIST;
            self.history[self.head] = self.level;
        }

        let mid = (BARS / 2) as f32;
        let smooth = 1.0 - (-dt / 0.045).exp();
        for i in 0..BARS {
            let x = i as f32;
            let dist = (x - mid).abs();
            // The level travels outwards from the centre.
            let level = self.history[(self.head + HIST - (dist * 1.4) as usize) % HIST];
            // Four slowly drifting humps, tapered at both ends.
            let hump = (std::f32::consts::PI * (x + 0.5) / 9.1 + self.t * 0.9).sin().abs();
            let taper = 1.0 - 0.75 * (dist / mid).powi(6);
            let grain = 0.86 + 0.14 * (self.t * (3.1 + (x * 1.7).sin()) + x * 2.4).sin();
            let target = level * (0.22 + 0.78 * hump.powf(1.3)) * taper * grain;
            self.heights[i] += (target - self.heights[i]) * smooth;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_is_flat_loud_is_tall_and_never_jitters() {
        let mut w = Waveform::new();
        (0..60).for_each(|_| w.step(1.0 / 60.0, 0.0));
        assert!((0..BARS).all(|i| w.height(i) < 0.001));
        let mut prev = w.heights;
        for n in 0..240 {
            // Worst case: input alternates between full and silent every frame.
            w.step(1.0 / 60.0, (n % 2) as f32);
            for i in 0..BARS {
                assert!((w.height(i) - prev[i]).abs() < 0.2);
            }
            prev = w.heights;
        }
        (0..60).for_each(|_| w.step(1.0 / 60.0, 1.0));
        assert!((0..BARS).any(|i| w.height(i) > 0.7));
        assert!((0..BARS).all(|i| w.height(i) <= 1.0));
    }
}
