//! Damped harmonic oscillator (mass = 1), integrated in fixed 1 ms steps so the
//! motion is identical at 60, 144 or 240 Hz.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub x: f32,
    pub v: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    pub const fn new(x: f32, stiffness: f32, damping: f32) -> Self {
        Self { x, v: 0.0, target: x, stiffness, damping }
    }

    pub fn tune(&mut self, stiffness: f32, damping: f32) {
        self.stiffness = stiffness;
        self.damping = damping;
    }

    pub fn snap(&mut self, x: f32) {
        self.x = x;
        self.v = 0.0;
        self.target = x;
    }

    pub fn step(&mut self, dt: f32) {
        let mut left = dt;
        while left > 0.0 {
            let h = left.min(0.001);
            self.v += (self.stiffness * (self.target - self.x) - self.damping * self.v) * h;
            self.x += self.v * h;
            left -= h;
        }
    }

    #[cfg(test)]
    pub fn settled(&self, eps: f32) -> bool {
        (self.x - self.target).abs() < eps && self.v.abs() < eps * 10.0
    }
}
