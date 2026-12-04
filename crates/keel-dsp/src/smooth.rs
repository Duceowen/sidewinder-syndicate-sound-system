// Copyright (C) 2026 Keel contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Full-band microphone smoothing.
//!
//! This is the recommended microphone sound. It stays at 48 kHz, so air and
//! consonants are not thrown away, and it only turns down bins that have been
//! sitting at a steady level (a fan, hiss, a hum). A loud harmonic is left
//! alone. Gains move quickly upward and slowly downward, which is what keeps
//! the noise floor from bubbling without dulling a word that just started.
//!
//! The overlap-add delay is fixed. `process` returns as many samples as it is
//! given; the first few milliseconds are the filter filling up.

use std::collections::VecDeque;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::SAMPLE_RATE;

const FFT_SIZE: usize = 1024;
const HOP: usize = 256;
const BINS: usize = FFT_SIZE / 2 + 1;

/// Samples of delay from a silence-primed stream to a reconstructed tone.
/// Overlap-add holds one window, and the stream keeps one hop queued so a
/// short block can still be filled. Measured by `smooth_delay_matches_a_tone`.
pub const SMOOTH_DELAY_SAMPLES: usize = 1024;

pub struct SmoothVoice {
    window: Vec<f32>,
    hist: Vec<f32>,
    ola: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    noise: Vec<f32>,
    gain: Vec<f32>,
    shaped: Vec<f32>,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    ola_scale: f32,
    amount: f32,
    fill: usize,
    hop_in: Vec<f32>,
    hop_out: Vec<f32>,
    pending_out: VecDeque<f32>,
}

impl SmoothVoice {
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
        let mut pending_out = VecDeque::with_capacity(HOP * 4);
        pending_out.extend(std::iter::repeat(0.0).take(HOP));
        Self {
            window,
            hist: vec![0.0; FFT_SIZE],
            ola: vec![0.0; FFT_SIZE],
            spectrum: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            noise: vec![0.0; BINS],
            gain: vec![1.0; BINS],
            shaped: vec![1.0; BINS],
            forward,
            inverse,
            ola_scale,
            amount: 0.8,
            fill: 0,
            hop_in: vec![0.0; HOP],
            hop_out: vec![0.0; HOP],
            pending_out,
        }
    }

    pub fn set_amount(&mut self, amount: f32) {
        self.amount = amount.clamp(0.0, 1.0);
    }

    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        assert_eq!(input.len(), output.len());
        let mut produced = 0;
        for &sample in input {
            self.hop_in[self.fill] = sample;
            self.fill += 1;
            if self.fill == HOP {
                self.process_hop();
                self.fill = 0;
                for &value in &self.hop_out {
                    self.pending_out.push_back(value);
                }
            }
            if produced < output.len() {
                if let Some(value) = self.pending_out.pop_front() {
                    output[produced] = value;
                    produced += 1;
                }
            }
        }
        while produced < output.len() {
            output[produced] = self.pending_out.pop_front().unwrap_or(0.0);
            produced += 1;
        }
    }

    fn process_hop(&mut self) {
        self.hist.copy_within(HOP.., 0);
        self.hist[FFT_SIZE - HOP..].copy_from_slice(&self.hop_in);
        for i in 0..FFT_SIZE {
            self.spectrum[i] = Complex::new(self.hist[i] * self.window[i], 0.0);
        }
        self.forward
            .process_with_scratch(&mut self.spectrum, &mut self.scratch);

        let amount = self.amount;
        let mut mags = [0.0f32; BINS];
        let mut protect = [false; BINS];
        for bin in 0..BINS {
            mags[bin] = self.spectrum[bin].norm();
        }
        for bin in 0..BINS {
            let mag = mags[bin];
            let left = mags[bin.saturating_sub(4)];
            let right = mags[(bin + 4).min(BINS - 1)];
            if mag > left * 1.6 && mag > right * 1.6 && mag > 1.0e-4 {
                for neighbor in bin.saturating_sub(1)..=(bin + 1).min(BINS - 1) {
                    protect[neighbor] = true;
                }
            }
        }
        for bin in 0..BINS {
            let mag = mags[bin];
            self.track_noise(bin, mag, protect[bin]);
            let target = if amount <= 0.001 {
                1.0
            } else {
                wiener(bin, mag, self.noise[bin], amount)
            };
            let coeff = if target > self.gain[bin] { 0.85 } else { 0.35 };
            self.gain[bin] += (target - self.gain[bin]) * coeff;
        }
        self.shaped[0] = self.gain[0];
        for bin in 1..BINS - 1 {
            self.shaped[bin] =
                0.25 * self.gain[bin - 1] + 0.5 * self.gain[bin] + 0.25 * self.gain[bin + 1];
        }
        self.shaped[BINS - 1] = self.gain[BINS - 1];
        // Do not punch the harmonic bins back up after smoothing. A deep
        // notch between harmonics, with the lines forced loud, is the hollow
        // tube sound. The noise tracker already refuses to learn those peaks.
        for bin in 0..BINS {
            let gain = self.shaped[bin];
            self.spectrum[bin] *= gain;
            if bin != 0 && bin != BINS - 1 {
                self.spectrum[FFT_SIZE - bin] *= gain;
            }
        }

        self.inverse
            .process_with_scratch(&mut self.spectrum, &mut self.scratch);
        for i in 0..FFT_SIZE {
            self.ola[i] += self.spectrum[i].re * self.ola_scale * self.window[i];
        }
        self.hop_out.copy_from_slice(&self.ola[..HOP]);
        self.ola.copy_within(HOP.., 0);
        self.ola[FFT_SIZE - HOP..].fill(0.0);
    }

    fn track_noise(&mut self, bin: usize, mag: f32, peak: bool) {
        let current = self.noise[bin];
        // Peaks are not the floor. Everything else (a fan, hiss, the gaps
        // between harmonics) is, and it is allowed to fall quickly.
        let alpha = if mag < current {
            0.22
        } else if peak {
            0.0
        } else if current < 1.0e-6 {
            0.45
        } else {
            0.08
        };
        self.noise[bin] = current + alpha * (mag - current);
    }
}

impl Default for SmoothVoice {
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

fn wiener(bin: usize, mag: f32, noise: f32, amount: f32) -> f32 {
    let freq = bin as f32 * SAMPLE_RATE / FFT_SIZE as f32;
    // Light subtraction. Heavy oversubtraction scoops the gaps between
    // harmonics and leaves a hollow, tube-like voice.
    let oversub = 1.05 + amount * 0.45;
    let mut floor = (0.88 - amount * 0.18).clamp(0.68, 0.95);
    // Leave the top octave mostly alone. That is the air in a voice.
    if freq >= 6_500.0 {
        floor = floor.max(0.82);
    }
    if mag <= 1.0e-8 {
        return floor;
    }
    (1.0 - oversub * noise / mag).clamp(floor, 1.0)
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
        let start = input.len() / 4;
        let span = input.len() / 3;
        let mut best = (0usize, f32::MIN);
        for lag in 0..2_048 {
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

    fn render(amount: f32, input: &[f32]) -> Vec<f32> {
        let mut voice = SmoothVoice::new();
        voice.set_amount(amount);
        let mut output = vec![0.0; input.len()];
        voice.process(input, &mut output);
        output
    }

    #[test]
    fn smooth_delay_matches_a_tone() {
        let n = 24_000;
        let mut input = vec![0.0; n];
        for (i, sample) in input.iter_mut().enumerate() {
            *sample = (std::f32::consts::TAU * 440.0 * i as f32 / SAMPLE_RATE).sin() * 0.3;
        }
        let output = render(0.0, &input);
        let lag = delay_of(&input, &output);
        assert_eq!(
            lag, SMOOTH_DELAY_SAMPLES,
            "smooth delay changed; update SMOOTH_DELAY_SAMPLES and the docs"
        );
        let mut err = 0.0f32;
        let mut energy = 0.0f32;
        for i in 8_000..16_000 {
            let diff = input[i] - output[i + lag];
            err += diff * diff;
            energy += input[i] * input[i];
        }
        assert!(
            err / energy < 1.0e-4,
            "bypass did not reconstruct (relative error {})",
            err / energy
        );
    }

    #[test]
    fn steady_noise_drops_and_a_vowel_stays_full() {
        let n = 48_000;
        let mut state = 0x51_u32;
        let mut noise = vec![0.0f32; n];
        for sample in &mut noise {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *sample = ((state >> 8) as f32 / (1 << 24) as f32) * 2.0 - 1.0;
            *sample *= 0.04;
        }
        // A fan-like rumble: keep the low half of the noise by a one-pole.
        let mut fan = vec![0.0f32; n];
        let mut acc = 0.0f32;
        for (dst, sample) in fan.iter_mut().zip(&noise) {
            acc += 0.08 * (sample - acc);
            *dst = acc;
        }
        let learned = render(1.0, &fan);
        let noise_in = rms(&fan[n / 2..]);
        let noise_out = rms(&learned[n / 2..]);
        assert!(
            noise_out < noise_in * 0.85,
            "fan noise rms {noise_out} vs {noise_in}"
        );

        let mut vowel = fan.clone();
        for (i, sample) in vowel.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE;
            *sample += (std::f32::consts::TAU * 180.0 * t).sin() * 0.18
                + (std::f32::consts::TAU * 360.0 * t).sin() * 0.09
                + (std::f32::consts::TAU * 540.0 * t).sin() * 0.045
                + (std::f32::consts::TAU * 2_400.0 * t).sin() * 0.03
                + (std::f32::consts::TAU * 8_000.0 * t).sin() * 0.02;
        }
        let output = render(0.85, &vowel);
        assert!(output.iter().all(|sample| sample.is_finite()));
        let tail_in = &vowel[n / 2..];
        let tail_out = &output[n / 2..];
        let fundamental = goertzel(tail_out, 180.0) / goertzel(tail_in, 180.0);
        let air = goertzel(tail_out, 8_000.0) / goertzel(tail_in, 8_000.0);
        assert!(
            fundamental > 0.75,
            "vowel fundamental was dulled ({fundamental})"
        );
        assert!(air > 0.55, "air at 8 kHz was stripped ({air})");
    }

    #[test]
    fn a_clean_vowel_keeps_its_level_and_its_shape() {
        let n = 48_000;
        let mut vowel = vec![0.0f32; n];
        for (i, sample) in vowel.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE;
            *sample = (std::f32::consts::TAU * 180.0 * t).sin() * 0.12
                + (std::f32::consts::TAU * 360.0 * t).sin() * 0.06
                + (std::f32::consts::TAU * 540.0 * t).sin() * 0.03
                + (std::f32::consts::TAU * 2_400.0 * t).sin() * 0.02;
        }
        let output = render(1.0, &vowel);
        let lag = SMOOTH_DELAY_SAMPLES;
        let inn = &vowel[n / 2..n / 2 + 8_000];
        let out = &output[n / 2 + lag..n / 2 + lag + 8_000];
        let level = rms(out) / rms(inn);
        assert!(
            (0.75..1.12).contains(&level),
            "clean vowel level changed ({level})"
        );
        let dry = goertzel(inn, 360.0) / goertzel(inn, 180.0);
        let wet = goertzel(out, 360.0) / goertzel(out, 180.0);
        let shape = wet / dry;
        assert!(
            (0.75..1.30).contains(&shape),
            "vowel shape was hollowed ({shape})"
        );
    }

    #[test]
    fn one_second_stays_well_under_realtime() {
        let n = 48_000;
        let mut state = 9_u32;
        let mut input = vec![0.0f32; n];
        for sample in &mut input {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *sample = (((state >> 8) as f32 / (1 << 24) as f32) * 2.0 - 1.0) * 0.05;
        }
        let started = std::time::Instant::now();
        let output = render(0.8, &input);
        let elapsed = started.elapsed();
        assert!(output.iter().all(|sample| sample.is_finite()));
        assert!(
            elapsed.as_millis() < 400,
            "smooth mode took {elapsed:?} for 1 second"
        );
    }
}
