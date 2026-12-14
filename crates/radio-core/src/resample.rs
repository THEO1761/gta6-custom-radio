//! 4-point Catmull-Rom / Hermite stereo resampler targeting 48 kHz interleaved `i16`.

/// Native game radio PCM sample rate (`48_000` Hz).
pub const TARGET_SAMPLE_RATE: u32 = 48_000;

/// Streaming stereo resampler using 4-point Catmull-Rom cubic Hermite interpolation.
#[derive(Debug, Clone)]
pub struct HermiteResampler {
    in_rate: u32,
    out_rate: u32,
    step: f64,
    pos: f64,
    initialized: bool,
    history: Vec<[f32; 2]>,
}

impl HermiteResampler {
    /// Creates a new stereo resampler from `in_rate` Hz to `out_rate` Hz.
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let in_rate = in_rate.max(1);
        let out_rate = out_rate.max(1);
        Self {
            in_rate,
            out_rate,
            step: in_rate as f64 / out_rate as f64,
            pos: 0.0,
            initialized: false,
            history: Vec::with_capacity(2048),
        }
    }

    /// Updates input/output sample rates while preserving buffered continuity.
    pub fn set_sample_rates(&mut self, in_rate: u32, out_rate: u32) {
        let in_rate = in_rate.max(1);
        let out_rate = out_rate.max(1);
        if self.in_rate == in_rate && self.out_rate == out_rate {
            return;
        }
        self.in_rate = in_rate;
        self.out_rate = out_rate;
        self.step = in_rate as f64 / out_rate as f64;
    }

    /// Clears internal streaming lookahead history for a fresh track.
    pub fn reset(&mut self) {
        self.history.clear();
        self.pos = 0.0;
        self.initialized = false;
    }

    /// Resamples interleaved stereo `f32` frames and appends clamped `i16` stereo samples to `out_interleaved`.
    pub fn process_stereo_f32(
        &mut self,
        in_interleaved: &[f32],
        out_interleaved: &mut Vec<i16>,
        gain: f32,
    ) {
        let gain = if gain.is_finite() { gain } else { 0.0 };
        let (frames, _) = in_interleaved.as_chunks::<2>();
        if frames.is_empty() {
            return;
        }

        if self.in_rate == self.out_rate && !self.initialized {
            out_interleaved.reserve(frames.len() * 2);
            for &[l, r] in frames {
                out_interleaved.push(f32_to_i16(l * gain));
                out_interleaved.push(f32_to_i16(r * gain));
            }
            return;
        }

        self.history.reserve(frames.len() + 4);
        self.history.extend_from_slice(frames);

        if !self.initialized {
            if self.history.is_empty() {
                return;
            }
            self.history.insert(0, self.history[0]);
            self.initialized = true;
            self.pos = 1.0;
        }

        if self.history.len() < 4 {
            return;
        }

        let approx_out =
            ((self.history.len() as f64 - self.pos - 2.0).max(0.0) / self.step).ceil() as usize + 2;
        out_interleaved.reserve(approx_out * 2);

        while (self.pos.floor() as usize) + 2 < self.history.len() {
            let i = self.pos.floor() as usize;
            let t = (self.pos - i as f64) as f32;
            let p0 = self.history[i - 1];
            let p1 = self.history[i];
            let p2 = self.history[i + 1];
            let p3 = self.history[i + 2];

            let l = catmull_rom(p0[0], p1[0], p2[0], p3[0], t) * gain;
            let r = catmull_rom(p0[1], p1[1], p2[1], p3[1], t) * gain;
            out_interleaved.push(f32_to_i16(l));
            out_interleaved.push(f32_to_i16(r));

            self.pos += self.step;
        }

        let next_i = self.pos.floor() as usize;
        let drop_count = next_i.saturating_sub(1).min(self.history.len());
        if drop_count > 0 {
            self.history.drain(..drop_count);
            self.pos -= drop_count as f64;
        }
    }

    /// Flushes trailing lookahead samples at natural end-of-stream by repeating the last frame.
    pub fn flush(&mut self, out_interleaved: &mut Vec<i16>, gain: f32) {
        if !self.initialized {
            return;
        }
        let last = *self.history.last().unwrap_or(&[0.0, 0.0]);
        let pad = [last[0], last[1], last[0], last[1]];
        self.process_stereo_f32(&pad, out_interleaved, gain);
        self.reset();
    }
}

#[inline]
fn catmull_rom(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

#[inline]
fn f32_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    (sample * 32767.0).round().clamp(-32768.0, 32767.0) as i16
}
