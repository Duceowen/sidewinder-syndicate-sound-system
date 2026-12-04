// Copyright (C) 2026 Keel contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Band-limited 48 kHz ↔ 16 kHz conversion for the isolate model.
//!
//! The isolate model only accepts 16 kHz. Averaging three samples and holding
//! the result for three samples aliases on the way down and stair-steps on the
//! way back. These are linear-phase FIR filters: low-pass, then keep every
//! third sample, and on the way up insert the two missing samples and low-pass
//! again. Nothing here allocates after construction.

const TAPS: usize = 96;
const CUTOFF_HZ: f64 = 7_000.0;
const SAMPLE_RATE: f64 = 48_000.0;

/// Group delay of one of these filters, in 48 kHz samples.
pub const FIR_DELAY: usize = (TAPS - 1) / 2;

struct Fir {
    coeffs: [f32; TAPS],
    hist: [f32; TAPS],
    pos: usize,
}

impl Fir {
    fn new(gain: f32) -> Self {
        Self {
            coeffs: design(gain),
            hist: [0.0; TAPS],
            pos: 0,
        }
    }

    fn push(&mut self, sample: f32) -> f32 {
        self.hist[self.pos] = sample;
        self.pos += 1;
        if self.pos == TAPS {
            self.pos = 0;
        }
        let mut acc = 0.0f32;
        let mut idx = self.pos;
        for &coeff in &self.coeffs {
            acc += coeff * self.hist[idx];
            idx += 1;
            if idx == TAPS {
                idx = 0;
            }
        }
        acc
    }
}

fn design(gain: f32) -> [f32; TAPS] {
    let cutoff = CUTOFF_HZ / SAMPLE_RATE;
    let center = (TAPS - 1) as f64 / 2.0;
    let mut coeffs = [0.0f32; TAPS];
    let mut sum = 0.0f64;
    for n in 0..TAPS {
        let x = n as f64 - center;
        let sinc = if x.abs() < 1.0e-12 {
            2.0 * cutoff
        } else {
            (2.0 * cutoff * std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
        };
        let window = 0.54 - 0.46 * (std::f64::consts::TAU * n as f64 / (TAPS - 1) as f64).cos();
        let value = sinc * window;
        sum += value;
        coeffs[n] = value as f32;
    }
    let scale = gain as f64 / sum;
    for coeff in &mut coeffs {
        *coeff = (*coeff as f64 * scale) as f32;
    }
    coeffs
}

/// 48 kHz to 16 kHz. `push` returns a sample on every third call.
pub struct Decimator3 {
    fir: Fir,
    phase: u8,
}

impl Decimator3 {
    pub fn new() -> Self {
        Self {
            fir: Fir::new(1.0),
            phase: 0,
        }
    }

    pub fn push(&mut self, sample: f32) -> Option<f32> {
        let filtered = self.fir.push(sample);
        self.phase += 1;
        if self.phase == 3 {
            self.phase = 0;
            Some(filtered)
        } else {
            None
        }
    }
}

impl Default for Decimator3 {
    fn default() -> Self {
        Self::new()
    }
}

/// 16 kHz to 48 kHz. Each input sample becomes three output samples.
pub struct Interpolator3 {
    fir: Fir,
}

impl Interpolator3 {
    pub fn new() -> Self {
        // Zero-stuffing divides the gain by three. Put it back.
        Self { fir: Fir::new(3.0) }
    }

    pub fn push(&mut self, sample: f32) -> [f32; 3] {
        [
            self.fir.push(sample),
            self.fir.push(0.0),
            self.fir.push(0.0),
        ]
    }
}

impl Default for Interpolator3 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(xs: &[f32]) -> f32 {
        (xs.iter().map(|s| s * s).sum::<f32>() / xs.len() as f32).sqrt()
    }

    fn roundtrip(input: &[f32]) -> Vec<f32> {
        let mut down = Decimator3::new();
        let mut up = Interpolator3::new();
        let mut output = Vec::with_capacity(input.len());
        for &sample in input {
            if let Some(low) = down.push(sample) {
                output.extend_from_slice(&up.push(low));
            }
        }
        output
    }

    fn best_lag(input: &[f32], output: &[f32]) -> usize {
        let start = 2_000;
        let span = 4_000;
        let mut best = (0usize, f32::MIN);
        for lag in 0..400 {
            let mut dot = 0.0f32;
            for i in start..start + span {
                dot += input[i] * output[i + lag];
            }
            if dot > best.1 {
                best = (lag, dot);
            }
        }
        best.0
    }

    #[test]
    fn a_low_tone_survives_the_roundtrip() {
        let n = 12_000;
        let mut input = vec![0.0; n];
        for (i, sample) in input.iter_mut().enumerate() {
            *sample = (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin() * 0.4;
        }
        let output = roundtrip(&input);
        let lag = best_lag(&input, &output);
        let mut err = 0.0f32;
        let mut energy = 0.0f32;
        for i in 4_000..8_000 {
            let diff = input[i] - output[i + lag];
            err += diff * diff;
            energy += input[i] * input[i];
        }
        assert!(
            err / energy < 0.01,
            "roundtrip distorted a 1 kHz tone (relative error {}) at lag {lag}",
            err / energy
        );
        // Two 96-tap filters plus the decimator phase. Measured, not the
        // textbook group delay: the kept phase shifts the peak.
        assert!(
            lag > FIR_DELAY && (lag as i32 - 237).abs() <= 2,
            "roundtrip delay changed: measured {lag}, one filter is {FIR_DELAY}"
        );
    }

    #[test]
    fn content_above_the_nyquist_is_rejected() {
        let n = 12_000;
        let mut high = vec![0.0; n];
        for (i, sample) in high.iter_mut().enumerate() {
            *sample = (std::f32::consts::TAU * 12_000.0 * i as f32 / 48_000.0).sin() * 0.5;
        }
        let output = roundtrip(&high);
        assert!(
            rms(&output[4_000..8_000]) < 0.02,
            "12 kHz leaked through at rms {}",
            rms(&output[4_000..8_000])
        );
    }
}
