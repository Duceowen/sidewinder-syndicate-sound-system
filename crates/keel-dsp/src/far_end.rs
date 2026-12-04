// Copyright (C) 2026 Keel contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cleanup for audio coming from other people.
//!
//! There is no far-end reference: we never hear the room they are sitting in,
//! only the mix their app already sent. Two things in that mix are still
//! predictable enough to turn down.
//!
//! * Steady noise (a fan, hiss, a hum) sits at the same level in a bin. A slow
//!   noise floor tracks it, and those bins are turned down.
//! * Late room sound is what is left ringing after a syllable. A short peak
//!   memory notices the ring and turns that down. A steady vowel is as loud as
//!   its own recent peak, so it is not treated as echo.
//!
//! The gain floor stays high on purpose. Pulling a bin to silence is what
//! makes a voice sound underwater. High bins are pulled even less, so the
//! voice keeps its air. The overlap-add delay is constant.

use std::collections::VecDeque;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::SAMPLE_RATE;

const FFT_SIZE: usize = 512;
const HOP: usize = 256;
const BINS: usize = FFT_SIZE / 2 + 1;
const TAIL_HOPS: usize = 4;

/// Samples of delay while denoise or dereverb is on. Measured by
/// `far_end_delay_is_one_window`.
pub const FAR_END_DELAY_SAMPLES: usize = 512;

pub struct FarEndCleaner {
    window: Vec<f32>,
    hist_l: Vec<f32>,
    hist_r: Vec<f32>,
    ola_l: Vec<f32>,
    ola_r: Vec<f32>,
    spec_l: Vec<Complex<f32>>,
    spec_r: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    noise: Vec<f32>,
    peak: Vec<f32>,
    tail: Vec<Vec<f32>>,
    tail_pos: usize,
    rev: Vec<f32>,
    gain: Vec<f32>,
    shaped: Vec<f32>,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    ola_scale: f32,
    denoise: f32,
    dereverb: f32,
    active: bool,
    fill: usize,
    hop_l: Vec<f32>,
    hop_r: Vec<f32>,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
    pending_l: VecDeque<f32>,
    pending_r: VecDeque<f32>,
}

impl FarEndCleaner {
    pub fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(FFT_SIZE);
        let inverse = planner.plan_fft_inverse(FFT_SIZE);
        let scratch_len = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        let mut window = vec![0.0; FFT_SIZE];
        for (i, sample) in window.iter_mut().enumerate() {
            let hann = 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / FFT_SIZE as f32).cos());
            *sample = hann.sqrt();
        }
        let ola_scale = 1.0 / (FFT_SIZE as f32 * cola_sum(&window));
        let mut cleaner = Self {
            window,
            hist_l: vec![0.0; FFT_SIZE],
            hist_r: vec![0.0; FFT_SIZE],
            ola_l: vec![0.0; FFT_SIZE],
            ola_r: vec![0.0; FFT_SIZE],
            spec_l: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            spec_r: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            noise: vec![0.0; BINS],
            peak: vec![0.0; BINS],
            tail: vec![vec![0.0; BINS]; TAIL_HOPS],
            tail_pos: 0,
            rev: vec![0.0; BINS],
            gain: vec![1.0; BINS],
            shaped: vec![1.0; BINS],
            forward,
            inverse,
            ola_scale,
            denoise: 0.0,
            dereverb: 0.0,
            active: false,
            fill: 0,
            hop_l: vec![0.0; HOP],
            hop_r: vec![0.0; HOP],
            out_l: vec![0.0; HOP],
            out_r: vec![0.0; HOP],
            pending_l: VecDeque::with_capacity(HOP * 4),
            pending_r: VecDeque::with_capacity(HOP * 4),
        };
        cleaner.prime();
        cleaner
    }

    pub fn set_amounts(&mut self, denoise: f32, dereverb: f32) {
        let denoise = denoise.clamp(0.0, 1.0);
        let dereverb = dereverb.clamp(0.0, 1.0);
        let active = denoise > 0.001 || dereverb > 0.001;
        if active && !self.active {
            self.reset_stream();
        }
        self.denoise = denoise;
        self.dereverb = dereverb;
        self.active = active;
    }

    /// In place, interleaved stereo. With both amounts at zero this is a copy.
    /// Does not allocate after construction.
    pub fn process_interleaved(&mut self, samples: &mut [f32]) {
        if !self.active || samples.len() < 2 {
            return;
        }
        let frames = samples.len() / 2;
        let mut produced = 0;
        for frame in 0..frames {
            self.hop_l[self.fill] = samples[frame * 2];
            self.hop_r[self.fill] = samples[frame * 2 + 1];
            self.fill += 1;
            if self.fill == HOP {
                self.process_hop();
                self.fill = 0;
                for i in 0..HOP {
                    self.pending_l.push_back(self.out_l[i]);
                    self.pending_r.push_back(self.out_r[i]);
                }
            }
            if produced < frames {
                if let (Some(left), Some(right)) =
                    (self.pending_l.pop_front(), self.pending_r.pop_front())
                {
                    samples[produced * 2] = left;
                    samples[produced * 2 + 1] = right;
                    produced += 1;
                }
            }
        }
        while produced < frames {
            samples[produced * 2] = self.pending_l.pop_front().unwrap_or(0.0);
            samples[produced * 2 + 1] = self.pending_r.pop_front().unwrap_or(0.0);
            produced += 1;
        }
    }

    /// Mono convenience for tests. The same gains are applied to both sides.
    pub fn process_mono(&mut self, input: &[f32], output: &mut [f32]) {
        assert_eq!(input.len(), output.len());
        let mut interleaved = vec![0.0; input.len() * 2];
        for (i, sample) in input.iter().enumerate() {
            interleaved[i * 2] = *sample;
            interleaved[i * 2 + 1] = *sample;
        }
        self.process_interleaved(&mut interleaved);
        for (i, sample) in output.iter_mut().enumerate() {
            *sample = interleaved[i * 2];
        }
    }

    fn reset_stream(&mut self) {
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        self.ola_l.fill(0.0);
        self.ola_r.fill(0.0);
        self.noise.fill(0.0);
        self.peak.fill(0.0);
        for row in &mut self.tail {
            row.fill(0.0);
        }
        self.tail_pos = 0;
        self.rev.fill(0.0);
        self.gain.fill(1.0);
        self.fill = 0;
        self.prime();
    }

    fn prime(&mut self) {
        self.pending_l.clear();
        self.pending_r.clear();
        self.pending_l.extend(std::iter::repeat(0.0).take(HOP));
        self.pending_r.extend(std::iter::repeat(0.0).take(HOP));
    }

    fn process_hop(&mut self) {
        self.hist_l.copy_within(HOP.., 0);
        self.hist_r.copy_within(HOP.., 0);
        self.hist_l[FFT_SIZE - HOP..].copy_from_slice(&self.hop_l);
        self.hist_r[FFT_SIZE - HOP..].copy_from_slice(&self.hop_r);
        for i in 0..FFT_SIZE {
            self.spec_l[i] = Complex::new(self.hist_l[i] * self.window[i], 0.0);
            self.spec_r[i] = Complex::new(self.hist_r[i] * self.window[i], 0.0);
        }
        self.forward
            .process_with_scratch(&mut self.spec_l, &mut self.scratch);
        self.forward
            .process_with_scratch(&mut self.spec_r, &mut self.scratch);

        let denoise = self.denoise;
        let dereverb = self.dereverb;
        let mut mags = [0.0f32; BINS];
        let mut protect = [false; BINS];
        for bin in 0..BINS {
            mags[bin] = 0.5 * (self.spec_l[bin].norm() + self.spec_r[bin].norm());
        }
        for bin in 0..BINS {
            let mag = mags[bin];
            let left = mags[bin.saturating_sub(1)];
            let right = mags[(bin + 1).min(BINS - 1)];
            if mag > left * 1.25 && mag > right * 1.25 && mag > 1.0e-4 {
                protect[bin] = true;
            }
        }
        for bin in 0..BINS {
            let mag = mags[bin];
            let power = mag * mag;
            self.track_noise(bin, mag, protect[bin]);
            self.track_tail(bin, power);
            let target = wiener(bin, mag, self.noise[bin], self.rev[bin], denoise, dereverb);
            let coeff = if target > self.gain[bin] { 0.75 } else { 0.4 };
            self.gain[bin] += (target - self.gain[bin]) * coeff;
        }
        self.tail_pos = (self.tail_pos + 1) % TAIL_HOPS;
        self.shaped[0] = self.gain[0];
        for bin in 1..BINS - 1 {
            self.shaped[bin] =
                0.25 * self.gain[bin - 1] + 0.5 * self.gain[bin] + 0.25 * self.gain[bin + 1];
        }
        self.shaped[BINS - 1] = self.gain[BINS - 1];
        for bin in 0..BINS {
            if protect[bin] {
                let falling = self.rev[bin] > mags[bin] * mags[bin] * 0.25;
                let floor = if falling { 0.4 } else { 0.88 };
                self.shaped[bin] = self.shaped[bin].max(floor);
            }
        }
        for bin in 0..BINS {
            let gain = self.shaped[bin];
            self.spec_l[bin] *= gain;
            self.spec_r[bin] *= gain;
            if bin != 0 && bin != BINS - 1 {
                self.spec_l[FFT_SIZE - bin] *= gain;
                self.spec_r[FFT_SIZE - bin] *= gain;
            }
        }

        self.inverse
            .process_with_scratch(&mut self.spec_l, &mut self.scratch);
        for i in 0..FFT_SIZE {
            self.ola_l[i] += self.spec_l[i].re * self.ola_scale * self.window[i];
        }
        self.inverse
            .process_with_scratch(&mut self.spec_r, &mut self.scratch);
        for i in 0..FFT_SIZE {
            self.ola_r[i] += self.spec_r[i].re * self.ola_scale * self.window[i];
        }
        self.out_l.copy_from_slice(&self.ola_l[..HOP]);
        self.out_r.copy_from_slice(&self.ola_r[..HOP]);
        self.ola_l.copy_within(HOP.., 0);
        self.ola_r.copy_within(HOP.., 0);
        self.ola_l[FFT_SIZE - HOP..].fill(0.0);
        self.ola_r[FFT_SIZE - HOP..].fill(0.0);
    }

    fn track_noise(&mut self, bin: usize, mag: f32, peak: bool) {
        let current = self.noise[bin];
        let alpha = if mag < current {
            0.2
        } else if peak {
            0.0
        } else if current < 1.0e-6 {
            0.4
        } else {
            0.07
        };
        self.noise[bin] = current + alpha * (mag - current);
    }

    fn track_tail(&mut self, bin: usize, power: f32) {
        // The peak falls in about 80 ms. While a vowel holds, power stays near
        // the peak and there is nothing to call echo. After the vowel, power
        // drops and the delayed peak is the ring we want to turn down.
        let decay = (-(HOP as f32) / (0.160 * SAMPLE_RATE)).exp();
        self.peak[bin] = self.peak[bin] * decay;
        if power > self.peak[bin] {
            self.peak[bin] = power;
        }
        let delayed = self.tail[self.tail_pos][bin];
        self.tail[self.tail_pos][bin] = self.peak[bin];
        let excess = (delayed * 0.75 - power).max(0.0);
        self.rev[bin] = 0.82 * self.rev[bin] + 0.18 * excess;
    }
}

impl Default for FarEndCleaner {
    fn default() -> Self {
        Self::new()
    }
}

fn cola_sum(window: &[f32]) -> f32 {
    let mut acc = vec![0.0f32; FFT_SIZE];
    for shift in 0..(FFT_SIZE / HOP) {
        for (index, sample) in window.iter().enumerate() {
            acc[(index + shift * HOP) % FFT_SIZE] += sample * sample;
        }
    }
    acc[FFT_SIZE / 2]
}

fn wiener(bin: usize, mag: f32, noise: f32, rev: f32, denoise: f32, dereverb: f32) -> f32 {
    let freq = bin as f32 * SAMPLE_RATE / FFT_SIZE as f32;
    let depth = denoise.max(dereverb);
    let mut floor = (0.58 - depth * 0.36).clamp(0.2, 0.95);
    if freq >= 7_000.0 {
        floor = floor.max(0.62);
    }
    if mag <= 1.0e-8 {
        return floor;
    }
    let nuisance = denoise * 2.4 * noise + dereverb * 1.3 * rev.sqrt();
    (1.0 - nuisance / mag).clamp(floor, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(xs: &[f32]) -> f32 {
        (xs.iter().map(|s| s * s).sum::<f32>() / xs.len() as f32).sqrt()
    }

    fn goertzel(xs: &[f32], freq: f32) -> f32 {
        let mut re = 0.0f32;
        let mut im = 0.0f32;
        let w = std::f32::consts::TAU * freq / SAMPLE_RATE;
        for (n, sample) in xs.iter().enumerate() {
            let angle = w * n as f32;
            re += sample * angle.cos();
            im -= sample * angle.sin();
        }
        (re * re + im * im).sqrt() / xs.len() as f32
    }

    fn delay_of(input: &[f32], output: &[f32]) -> usize {
        let start = 4_000.min(input.len() / 4);
        let span = 4_000.min(input.len() / 3);
        let mut best = (0usize, f32::MIN);
        for lag in 0..1_500 {
            if start + span + lag > output.len() {
                break;
            }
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

    fn render(denoise: f32, dereverb: f32, input: &[f32]) -> Vec<f32> {
        let mut cleaner = FarEndCleaner::new();
        cleaner.set_amounts(denoise, dereverb);
        let mut output = vec![0.0; input.len()];
        cleaner.process_mono(input, &mut output);
        output
    }

    #[test]
    fn far_end_delay_is_one_window() {
        let n = 16_000;
        let mut input = vec![0.0; n];
        for (i, sample) in input.iter_mut().enumerate() {
            *sample = (std::f32::consts::TAU * 440.0 * i as f32 / SAMPLE_RATE).sin() * 0.25;
        }
        let output = render(0.0, 0.0, &input);
        assert_eq!(output, input, "amounts at zero must be a copy");
        let mut sweep = vec![0.0f32; n];
        let mut phase = 0.0f32;
        for (i, sample) in sweep.iter_mut().enumerate() {
            let f = 200.0 + 800.0 * (i as f32 / n as f32);
            phase += f / SAMPLE_RATE;
            *sample = (std::f32::consts::TAU * phase).sin() * 0.2;
        }
        let output = render(0.2, 0.2, &sweep);
        let lag = delay_of(&sweep, &output);
        assert!(
            (lag as i32 - FAR_END_DELAY_SAMPLES as i32).abs() <= 40,
            "far-end delay measured {lag}, expected {FAR_END_DELAY_SAMPLES}"
        );
    }

    #[test]
    fn fan_noise_drops_and_a_vowel_keeps_its_harmonics() {
        let n = 48_000;
        let mut state = 0xA5_u32;
        let mut fan = vec![0.0f32; n];
        let mut acc = 0.0f32;
        for (i, sample) in fan.iter_mut().enumerate() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let white = ((state >> 8) as f32 / (1 << 24) as f32) * 2.0 - 1.0;
            acc += 0.06 * (white * 0.12 - acc);
            let t = i as f32 / SAMPLE_RATE;
            *sample = acc + (std::f32::consts::TAU * 120.0 * t).sin() * 0.025;
        }
        let noise_out = render(0.85, 0.2, &fan);
        let noise_in_rms = rms(&fan[n / 2..]);
        let noise_out_rms = rms(&noise_out[n / 2..]);
        assert!(
            noise_out_rms < noise_in_rms * 0.6,
            "fan rms {noise_out_rms} vs {noise_in_rms}"
        );

        let mut mixed = fan.clone();
        for (i, sample) in mixed.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE;
            *sample += (std::f32::consts::TAU * 200.0 * t).sin() * 0.16
                + (std::f32::consts::TAU * 400.0 * t).sin() * 0.08
                + (std::f32::consts::TAU * 600.0 * t).sin() * 0.04
                + (std::f32::consts::TAU * 3_000.0 * t).sin() * 0.03
                + (std::f32::consts::TAU * 9_000.0 * t).sin() * 0.02;
        }
        let output = render(0.75, 0.35, &mixed);
        let inn = &mixed[n / 2..];
        let out = &output[n / 2..];
        let fundamental = goertzel(out, 200.0) / goertzel(inn, 200.0);
        let presence = goertzel(out, 3_000.0) / goertzel(inn, 3_000.0);
        let air = goertzel(out, 9_000.0) / goertzel(inn, 9_000.0);
        assert!(fundamental > 0.72, "fundamental ratio {fundamental}");
        assert!(presence > 0.65, "3 kHz ratio {presence}");
        assert!(air > 0.55, "9 kHz ratio {air}");
    }

    #[test]
    fn a_late_echo_loses_more_than_the_vowel_does() {
        let n = 36_000;
        let mut dry = vec![0.0f32; n];
        for i in 0..4_800 {
            let t = i as f32 / SAMPLE_RATE;
            let env = (std::f32::consts::PI * i as f32 / 4_800.0).sin();
            dry[i] = env
                * ((std::f32::consts::TAU * 180.0 * t).sin() * 0.22
                    + (std::f32::consts::TAU * 360.0 * t).sin() * 0.1);
        }
        // A short room: each 30 ms the previous sound comes back quieter.
        let loop_delay = 1_440usize;
        let mut wet = dry.clone();
        for i in loop_delay..n {
            wet[i] += 0.45 * wet[i - loop_delay];
        }
        let output = render(0.0, 1.0, &wet);
        let direct_in = rms(&wet[1_200..3_600]);
        let direct_out = rms(&output[1_200 + FAR_END_DELAY_SAMPLES..3_600 + FAR_END_DELAY_SAMPLES]);
        // Well after the syllable, only the decaying repeats are left.
        let echo_in = rms(&wet[8_000..12_000]);
        let echo_out = rms(&output[8_000 + FAR_END_DELAY_SAMPLES..12_000 + FAR_END_DELAY_SAMPLES]);
        let direct_ratio = direct_out / direct_in;
        let echo_ratio = echo_out / echo_in.max(1.0e-8);
        assert!(
            direct_ratio > 0.65,
            "the syllable itself was turned down ({direct_ratio})"
        );
        assert!(
            echo_ratio < direct_ratio * 0.8,
            "tail ratio {echo_ratio} was not below the syllable ratio {direct_ratio}"
        );
    }
}
