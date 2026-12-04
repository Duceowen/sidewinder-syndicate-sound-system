// Copyright (C) 2026 Keel contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Microphone voice cleaning. Everything here is local: the weights are
//! compiled into the program, and nothing is uploaded.
//!
//! Four cleaners, chosen because they fail in different ways:
//!
//! * **Smooth** is the one to start with. It stays at 48 kHz and only turns
//!   down bins that have been steady (a fan, hiss, a hum). A loud harmonic,
//!   including the air above 6.5 kHz, is left in. Gains rise quickly and fall
//!   slowly, so the floor does not bubble and a consonant is not dulled.
//! * **Light** is RNNoise (via the `nnnoiseless` crate, a Rust port of the
//!   Xiph model). It is cheap, about one percent of a core, and good at fans,
//!   hiss, and keyboard noise. It treats other people talking as speech, so it
//!   leaves them in.
//! * **Strong** is DeepFilterNet3 (via `dfn3_rs`, weights embedded). It costs
//!   more CPU and about 30 ms of delay, and it handles televisions, clatter,
//!   and messy rooms better than the light model.
//! * **Isolate** is the Hush model (via `hush-vani`). It is a DeepFilterNet3
//!   derivative trained to turn down background speech as well as noise. The
//!   model itself is 16 kHz. Keel low-passes and decimates on the way in, and
//!   reconstructs with the same kind of filter on the way out, then mixes the
//!   original air (above about 9 kHz) back in, following the model's level.
//!   A person talking as loudly as you, into the same microphone, is still
//!   part of the signal. This is near-field preference, not a guess about who
//!   someone is. The model is still the expensive part; the resampling is not.
//!
//! Latency, measured as algorithmic delay before the rest of the mixer. The
//! numbers are checked by `voice::tests::measured_delays_match_the_published_ones`.
//!
//! * Smooth: 1024 samples, 21.3 ms.
//! * Light: one queued 10 ms frame. 480 samples, 10 ms.
//! * Strong: the model's 30 ms lookahead plus one queued 10 ms frame. 40 ms.
//! * Isolate: the model's 10 ms hop, the resampler, and one queued frame.
//!   1037 samples, 21.6 ms. The model is still the CPU cost.
//!
//! The cleaner always returns the same number of samples it was given. The
//! first few milliseconds are silence while the frame buffer fills. After that
//! the delay stays constant, which keeps the gate and the compressor lined up
//! with the cleaned audio.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use nnnoiseless::DenoiseState;
use signalsmith_stretch::Stretch;

use crate::resample::{Decimator3, Interpolator3};
use crate::smooth::{SmoothVoice, SMOOTH_DELAY_SAMPLES};
use crate::{Biquad, CompressorParams, FilterKind, GateParams, SAMPLE_RATE};

const FRAME: usize = 480;
const HUSH_FRAME: usize = 160;
/// Delay inside one isolate frame, in 48 kHz samples: the Hush model lags by
/// 10 ms (480 samples once it is back at 48 kHz) and the resampler round-trip
/// adds the 237 samples measured in `resample::tests`. The cleaner also queues
/// one 10 ms frame in front of this. `added_delay_samples` adds that frame.
const ISOLATE_MODEL_DELAY: usize = 557;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VoiceMode {
    #[default]
    Off,
    /// Full-band steady-noise smoother. The recommended microphone sound.
    Smooth,
    /// RNNoise. Low CPU.
    Light,
    /// DeepFilterNet3. Higher quality, higher CPU.
    Strong,
    /// Hush. Also turns down quieter background speech.
    Isolate,
    Target,
}

impl<'de> Deserialize<'de> for VoiceMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.to_ascii_lowercase().as_str() {
            "off" => VoiceMode::Off,
            "smooth" => VoiceMode::Smooth,
            "light" => VoiceMode::Light,
            "strong" => VoiceMode::Strong,
            "isolate" => VoiceMode::Isolate,
            "target" => VoiceMode::Target,
            // An unknown name must not reject the whole settings file.
            _ => VoiceMode::Off,
        })
    }
}

impl VoiceMode {
    pub fn label_key(self) -> &'static str {
        match self {
            VoiceMode::Off => "mic.mode.off",
            VoiceMode::Smooth => "mic.mode.smooth",
            VoiceMode::Light => "mic.mode.light",
            VoiceMode::Strong => "mic.mode.strong",
            VoiceMode::Isolate => "mic.mode.isolate",
            VoiceMode::Target => "mic.mode.target",
        }
    }

    pub fn hint_key(self) -> &'static str {
        match self {
            VoiceMode::Off => "mic.hint.off",
            VoiceMode::Smooth => "mic.hint.smooth",
            VoiceMode::Light => "mic.hint.light",
            VoiceMode::Strong => "mic.hint.strong",
            VoiceMode::Isolate => "mic.hint.isolate",
            VoiceMode::Target => "mic.hint.target",
        }
    }

    /// Algorithmic delay added by this mode, in samples at 48 kHz.
    ///
    /// These are the lags measured by `measured_delays_match_the_published_ones`
    /// (and the speaker-gate constant for Target). Target's delay applies only
    /// while that mode is selected and a profile is loaded.
    pub fn added_delay_samples(self) -> usize {
        match self {
            VoiceMode::Off => 0,
            // Overlap-add window plus one queued hop. See `SMOOTH_DELAY_SAMPLES`.
            VoiceMode::Smooth => SMOOTH_DELAY_SAMPLES,
            // One queued 10 ms frame. RNNoise's own frame is the window.
            VoiceMode::Light => FRAME,
            // DeepFilterNet3 publishes 30 ms, plus our queued 10 ms frame.
            VoiceMode::Strong => 1_440 + FRAME,
            VoiceMode::Isolate => FRAME + ISOLATE_MODEL_DELAY,
            VoiceMode::Target => crate::TARGET_DELAY_SAMPLES,
        }
    }

    /// Algorithmic delay added by this mode, in milliseconds.
    pub fn added_delay_ms(self) -> f32 {
        self.added_delay_samples() as f32 * 1_000.0 / SAMPLE_RATE
    }

    pub fn all() -> [VoiceMode; 6] {
        [
            VoiceMode::Off,
            VoiceMode::Smooth,
            VoiceMode::Light,
            VoiceMode::Strong,
            VoiceMode::Isolate,
            VoiceMode::Target,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MicType {
    #[default]
    Unknown,
    Headset,
    Dynamic,
    Condenser,
    Usb,
    Lavalier,
}

impl MicType {
    pub fn label_key(self) -> &'static str {
        match self {
            MicType::Unknown => "mic.type.unknown",
            MicType::Headset => "mic.type.headset",
            MicType::Dynamic => "mic.type.dynamic",
            MicType::Condenser => "mic.type.condenser",
            MicType::Usb => "mic.type.usb",
            MicType::Lavalier => "mic.type.lavalier",
        }
    }

    pub fn all() -> [MicType; 6] {
        [
            MicType::Unknown,
            MicType::Headset,
            MicType::Dynamic,
            MicType::Condenser,
            MicType::Usb,
            MicType::Lavalier,
        ]
    }

    pub fn detect(name: &str) -> MicType {
        let name = name.to_ascii_lowercase();
        if name.contains("lavalier") || name.contains("lapel") || name.contains("clip-on") {
            MicType::Lavalier
        } else if name.contains("condenser") || name.contains("studio") {
            MicType::Condenser
        } else if name.contains("dynamic") || name.contains("sm57") || name.contains("beta") {
            MicType::Dynamic
        } else if name.contains("headset")
            || name.contains("headphone")
            || name.contains("gaming")
            || name.contains("a50")
        {
            MicType::Headset
        } else if name.contains("usb") {
            MicType::Usb
        } else {
            MicType::Unknown
        }
    }

    pub fn preset(self) -> MicPreset {
        match self {
            MicType::Unknown => MicPreset {
                highpass: true,
                compressor: CompressorParams::clean(),
                gate: GateParams::default(),
                strength: 0.85,
                target_threshold: 0.5,
            },
            MicType::Headset => MicPreset {
                highpass: true,
                compressor: CompressorParams::clean(),
                gate: GateParams::default(),
                strength: 0.85,
                target_threshold: 0.48,
            },
            MicType::Dynamic => MicPreset {
                highpass: true,
                compressor: CompressorParams {
                    threshold_db: -18.0,
                    ratio: 2.2,
                    makeup_db: 1.0,
                    ..CompressorParams::clean()
                },
                gate: GateParams {
                    enabled: true,
                    threshold_db: -50.0,
                    range_db: -12.0,
                    ..GateParams::default()
                },
                strength: 0.9,
                target_threshold: 0.52,
            },
            MicType::Condenser => MicPreset {
                highpass: true,
                compressor: CompressorParams {
                    threshold_db: -24.0,
                    ratio: 1.8,
                    ..CompressorParams::clean()
                },
                gate: GateParams {
                    enabled: true,
                    threshold_db: -58.0,
                    range_db: -10.0,
                    ..GateParams::default()
                },
                strength: 0.8,
                target_threshold: 0.46,
            },
            MicType::Usb => MicPreset {
                highpass: false,
                compressor: CompressorParams::clean(),
                gate: GateParams {
                    enabled: true,
                    threshold_db: -52.0,
                    range_db: -12.0,
                    ..GateParams::default()
                },
                strength: 0.8,
                target_threshold: 0.5,
            },
            MicType::Lavalier => MicPreset {
                highpass: true,
                compressor: CompressorParams {
                    threshold_db: -18.0,
                    ratio: 2.5,
                    makeup_db: 1.0,
                    ..CompressorParams::clean()
                },
                gate: GateParams {
                    enabled: true,
                    threshold_db: -50.0,
                    range_db: -12.0,
                    ..GateParams::default()
                },
                strength: 0.9,
                target_threshold: 0.5,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MicPreset {
    pub highpass: bool,
    pub compressor: CompressorParams,
    pub gate: GateParams,
    pub strength: f32,
    pub target_threshold: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceParams {
    pub mode: VoiceMode,
    /// 0 is dry. 1 is the full cleaner.
    pub strength: f32,
    pub pitch_semitones: f32,
    pub formant_semitones: f32,
    #[serde(default = "default_pitch_mix")]
    pub pitch_mix: f32,
    pub target_threshold: f32,
}

fn default_pitch_mix() -> f32 {
    1.0
}

impl Default for VoiceParams {
    fn default() -> Self {
        Self {
            mode: VoiceMode::Off,
            strength: 0.8,
            pitch_semitones: 0.0,
            formant_semitones: 0.0,
            pitch_mix: 1.0,
            target_threshold: 0.42,
        }
    }
}

/// One mono microphone cleaner. Build it before audio starts. `process` does
/// not allocate after the first time a heavy model is switched on.
pub struct VoiceCleaner {
    mode: VoiceMode,
    strength: f32,
    light: Option<DenoiseState<'static>>,
    strong: Option<dfn3_rs::Denoiser>,
    isolate: Option<hush_vani::HushStream>,
    pending: Vec<f32>,
    ready: VecDeque<f32>,
    frame_in: [f32; FRAME],
    frame_out: [f32; FRAME],
    hush_in: [f32; HUSH_FRAME],
    hush_out: [f32; HUSH_FRAME],
    smooth: SmoothVoice,
    decim: Decimator3,
    interp: Interpolator3,
    interp_dry: Interpolator3,
    air_hp: [Biquad; 2],
    air_delay: [f32; 4096],
    air_pos: usize,
    in_env: f32,
    out_env: f32,
    shifter: Option<Stretch>,
    pitch_mix: f32,
    pitch_in: Vec<f32>,
    pitch_out: Vec<f32>,
}

impl VoiceCleaner {
    pub fn new() -> Self {
        let mut ready = VecDeque::with_capacity(FRAME * 4);
        // One frame of silence up front, so a short chunk can still be filled
        // before the first full model frame is ready. See the module docs.
        ready.extend(std::iter::repeat(0.0).take(FRAME));
        Self {
            mode: VoiceMode::Off,
            strength: 0.0,
            light: None,
            strong: None,
            isolate: None,
            pending: Vec::with_capacity(FRAME * 2),
            ready,
            frame_in: [0.0; FRAME],
            frame_out: [0.0; FRAME],
            hush_in: [0.0; HUSH_FRAME],
            hush_out: [0.0; HUSH_FRAME],
            smooth: SmoothVoice::new(),
            decim: Decimator3::new(),
            interp: Interpolator3::new(),
            interp_dry: Interpolator3::new(),
            air_hp: [
                Biquad::design(FilterKind::HighPass, 7_600.0, 0.0, 0.707, SAMPLE_RATE),
                Biquad::design(FilterKind::HighPass, 7_600.0, 0.0, 0.707, SAMPLE_RATE),
            ],
            air_delay: [0.0; 4096],
            air_pos: 0,
            in_env: 0.0,
            out_env: 0.0,
            shifter: None,
            pitch_mix: 1.0,
            pitch_in: Vec::new(),
            pitch_out: Vec::new(),
        }
    }

    pub fn set(&mut self, params: &VoiceParams) {
        let mode = params.mode;
        let strength = params.strength.clamp(0.0, 1.0);
        if mode != self.mode {
            self.mode = mode;
            self.pending.clear();
            self.ready.clear();
            self.ready.extend(std::iter::repeat(0.0).take(FRAME));
            if mode != VoiceMode::Light {
                self.light = None;
            }
            if mode != VoiceMode::Strong {
                self.strong = None;
            }
            if mode != VoiceMode::Isolate {
                self.isolate = None;
            }
        }
        self.strength = strength;
        self.pitch_mix = params.pitch_mix.clamp(0.0, 1.0);
        let pitch = params.pitch_semitones.clamp(-12.0, 12.0);
        let formant = params.formant_semitones.clamp(-12.0, 12.0);
        if self.pitch_mix <= 0.001 || (pitch.abs() < 0.01 && formant.abs() < 0.01) {
            self.shifter = None;
        } else {
            if self.shifter.is_none() {
                self.shifter = Some(Stretch::preset_cheaper(1, SAMPLE_RATE as u32));
            }
            if let Some(shifter) = self.shifter.as_mut() {
                shifter.set_transpose_factor_semitones(pitch, None);
                shifter.set_formant_factor_semitones(formant, false);
            }
        }
        if mode == VoiceMode::Strong {
            if let Some(model) = self.strong.as_mut() {
                // 0 dB is delayed dry audio. 60 dB is a deep cut.
                model.set_attenuation_limit(strength * 60.0);
            }
        }
        if mode == VoiceMode::Smooth {
            self.smooth.set_amount(strength);
        }
    }

    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        assert_eq!(input.len(), output.len());
        if self.mode == VoiceMode::Off || self.mode == VoiceMode::Target || self.strength <= 0.001 {
            output.copy_from_slice(input);
            self.apply_pitch(output);
            return;
        }
        if self.mode == VoiceMode::Smooth {
            self.smooth.set_amount(self.strength);
            self.smooth.process(input, output);
            self.apply_pitch(output);
            return;
        }
        self.ensure_model();
        self.pending.extend_from_slice(input);
        while self.pending.len() >= FRAME {
            self.frame_in.copy_from_slice(&self.pending[..FRAME]);
            self.pending.drain(..FRAME);
            self.run_frame();
            self.ready.extend(self.frame_out);
        }
        for sample in output.iter_mut() {
            *sample = self.ready.pop_front().unwrap_or(0.0);
        }
        self.apply_pitch(output);
    }

    fn apply_pitch(&mut self, output: &mut [f32]) {
        let Some(shifter) = self.shifter.as_mut() else {
            return;
        };
        self.pitch_in.clear();
        self.pitch_in.extend_from_slice(output);
        self.pitch_out.resize(output.len(), 0.0);
        shifter.process(&self.pitch_in, &mut self.pitch_out);
        let dry = 1.0 - self.pitch_mix;
        for ((dst, original), shifted) in output.iter_mut().zip(&self.pitch_in).zip(&self.pitch_out)
        {
            let wet = if shifted.is_finite() {
                *shifted
            } else {
                *original
            };
            *dst = original * dry + wet * self.pitch_mix;
        }
    }

    fn ensure_model(&mut self) {
        if self.mode == VoiceMode::Light && self.light.is_none() {
            self.light = Some(*DenoiseState::new());
        }
        if self.mode == VoiceMode::Strong && self.strong.is_none() {
            let mut model = dfn3_rs::Denoiser::new();
            model.set_attenuation_limit(self.strength * 60.0);
            self.strong = Some(model);
        }
        if self.mode == VoiceMode::Isolate && self.isolate.is_none() {
            match hush_vani::Hush::new() {
                Ok(model) => {
                    let mut stream = hush_vani::HushStream::new(std::sync::Arc::new(model));
                    if self.strength < 0.98 {
                        stream.set_atten_lim_db(Some((self.strength * 30.0).max(3.0)));
                    }
                    self.isolate = Some(stream);
                }
                Err(err) => {
                    log::error!("isolate model failed to load ({err}); using the strong model");
                    self.mode = VoiceMode::Strong;
                    self.ensure_model();
                }
            }
        }
    }

    fn run_frame(&mut self) {
        match self.mode {
            VoiceMode::Off | VoiceMode::Smooth | VoiceMode::Target => {
                self.frame_out = self.frame_in
            }
            VoiceMode::Light => self.run_light(),
            VoiceMode::Strong => self.run_strong(),
            VoiceMode::Isolate => self.run_isolate(),
        }
    }

    fn run_light(&mut self) {
        // RNNoise expects 16-bit sample values stored in f32, not -1..1.
        let mut scaled = [0.0f32; FRAME];
        for (dst, src) in scaled.iter_mut().zip(self.frame_in) {
            *dst = (src * 32767.0).clamp(-32768.0, 32767.0);
        }
        let mut cleaned = [0.0f32; FRAME];
        let Some(light) = self.light.as_mut() else {
            self.frame_out = self.frame_in;
            return;
        };
        light.process_frame(&mut cleaned, &scaled);
        let wet = self.strength;
        let dry = 1.0 - wet;
        for i in 0..FRAME {
            let sample = (cleaned[i] / 32767.0) * wet + self.frame_in[i] * dry;
            self.frame_out[i] = if sample.is_finite() { sample } else { 0.0 };
        }
    }

    fn run_strong(&mut self) {
        let Some(model) = self.strong.as_mut() else {
            self.frame_out = self.frame_in;
            return;
        };
        model.set_attenuation_limit(self.strength * 60.0);
        let mut input = self.frame_in;
        let snr = model.process_frame(&mut input);
        let _ = snr;
        for (dst, src) in self.frame_out.iter_mut().zip(input) {
            *dst = if src.is_finite() { src } else { 0.0 };
        }
    }

    fn run_isolate(&mut self) {
        let Some(model) = self.isolate.as_mut() else {
            self.frame_out = self.frame_in;
            return;
        };
        if self.strength < 0.98 {
            model.set_atten_lim_db(Some((self.strength * 30.0).max(3.0)));
        } else {
            model.set_atten_lim_db(None);
        }
        let mut produced = 0usize;
        for &sample in &self.frame_in {
            if let Some(low) = self.decim.push(sample) {
                if produced < HUSH_FRAME {
                    self.hush_in[produced] = low;
                    produced += 1;
                }
            }
        }
        if produced != HUSH_FRAME {
            self.frame_out = self.frame_in;
            return;
        }
        model.process_frame(&self.hush_in, &mut self.hush_out);

        let mut low_out = [0.0f32; FRAME];
        let mut low_dry = [0.0f32; FRAME];
        let mut at = 0usize;
        for i in 0..HUSH_FRAME {
            let wet = if self.hush_out[i].is_finite() {
                self.hush_out[i]
            } else {
                0.0
            };
            let up = self.interp.push(wet);
            let dry = self.interp_dry.push(self.hush_in[i]);
            low_out[at..at + 3].copy_from_slice(&up);
            low_dry[at..at + 3].copy_from_slice(&dry);
            at += 3;
        }

        let attack = 1.0 - (-1.0 / (0.006 * SAMPLE_RATE)).exp();
        let release = 1.0 - (-1.0 / (0.045 * SAMPLE_RATE)).exp();
        let delay = ISOLATE_MODEL_DELAY.max(1);
        for i in 0..FRAME {
            let in_level = low_dry[i].abs();
            let out_level = low_out[i].abs();
            let in_coeff = if in_level > self.in_env {
                attack
            } else {
                release
            };
            let out_coeff = if out_level > self.out_env {
                attack
            } else {
                release
            };
            self.in_env += (in_level - self.in_env) * in_coeff;
            self.out_env += (out_level - self.out_env) * out_coeff;
            // Never take the air all the way out. A full mute above 8 kHz is
            // what made the old 16 kHz path sound like a telephone. About -5 dB
            // is the deepest this band goes, and only while the model is ducking.
            let ratio = (self.out_env / (self.in_env + 1.0e-4)).clamp(0.55, 1.15);

            let delayed = self.air_delay[self.air_pos];
            self.air_delay[self.air_pos] = self.frame_in[i];
            self.air_pos += 1;
            if self.air_pos >= delay {
                self.air_pos = 0;
            }
            let high = self.air_hp[0].process(delayed);
            let high = self.air_hp[1].process(high);
            let sample = low_out[i] + high * ratio;
            self.frame_out[i] = if sample.is_finite() { sample } else { 0.0 };
        }
    }
}

impl Default for VoiceCleaner {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    fn rms(xs: &[f32]) -> f32 {
        let sum: f32 = xs.iter().map(|s| s * s).sum();
        (sum / xs.len() as f32).sqrt()
    }

    fn white(n: usize, amp: f32, seed: u32) -> Vec<f32> {
        let mut state = seed;
        let mut out = vec![0.0; n];
        for sample in &mut out {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *sample = ((state >> 8) as f32 / (1 << 24) as f32) * 2.0 - 1.0;
            *sample *= amp;
        }
        out
    }

    fn render(mode: VoiceMode, strength: f32, input: &[f32]) -> Vec<f32> {
        let mut cleaner = VoiceCleaner::new();
        cleaner.set(&VoiceParams {
            mode,
            strength,
            ..VoiceParams::default()
        });
        let mut output = vec![0.0; input.len()];
        cleaner.process(input, &mut output);
        output
    }

    #[test]
    fn off_mode_is_a_copy() {
        let input = white(2_000, 0.2, 7);
        let output = render(VoiceMode::Off, 1.0, &input);
        assert_eq!(output, input);
    }

    #[test]
    fn pitch_shift_moves_a_tone_and_stays_finite() {
        let mut params = VoiceParams {
            mode: VoiceMode::Off,
            pitch_semitones: 12.0,
            ..VoiceParams::default()
        };
        let mut cleaner = VoiceCleaner::new();
        cleaner.set(&params);
        let mut output = vec![0.0; 48_000];
        let mut input = vec![0.0; 48_000];
        for (index, sample) in input.iter_mut().enumerate() {
            *sample = (std::f32::consts::TAU * 220.0 * index as f32 / 48_000.0).sin() * 0.2;
        }
        for chunk in input.chunks_exact(256).zip(output.chunks_exact_mut(256)) {
            cleaner.process(chunk.0, chunk.1);
        }
        assert!(output.iter().all(|sample| sample.is_finite()));
        let tail = &output[24_000..];
        let energy: f32 = tail.iter().map(|sample| sample * sample).sum();
        assert!(energy > 0.01, "pitch shifter produced silence");
        params.pitch_semitones = 0.0;
        cleaner.set(&params);
        let mut bypass = vec![0.0; 256];
        cleaner.process(&[0.25; 256], &mut bypass);
        assert_eq!(bypass, [0.25; 256]);
    }

    #[test]
    fn zero_pitch_mix_is_an_exact_dry_copy() {
        let mut cleaner = VoiceCleaner::new();
        cleaner.set(&VoiceParams {
            mode: VoiceMode::Off,
            pitch_semitones: 7.0,
            formant_semitones: -3.0,
            pitch_mix: 0.0,
            ..VoiceParams::default()
        });
        let input = white(2_000, 0.2, 11);
        let mut output = vec![0.0; input.len()];
        cleaner.process(&input, &mut output);
        assert_eq!(output, input);
    }

    #[test]
    fn half_pitch_mix_stays_finite_and_audible() {
        let mut cleaner = VoiceCleaner::new();
        cleaner.set(&VoiceParams {
            mode: VoiceMode::Off,
            pitch_semitones: 5.0,
            pitch_mix: 0.5,
            ..VoiceParams::default()
        });
        let mut input = vec![0.0; 48_000];
        for (index, sample) in input.iter_mut().enumerate() {
            *sample = (std::f32::consts::TAU * 220.0 * index as f32 / 48_000.0).sin() * 0.2;
        }
        let mut output = vec![0.0; input.len()];
        for chunk in input.chunks_exact(256).zip(output.chunks_exact_mut(256)) {
            cleaner.process(chunk.0, chunk.1);
        }
        assert!(output.iter().all(|sample| sample.is_finite()));
        assert!(rms(&output[24_000..]) > 0.02);
    }

    #[test]
    fn microphone_types_have_distinct_starting_points() {
        assert_eq!(MicType::detect("Headphones (A50 Game)"), MicType::Headset);
        assert_eq!(MicType::detect("USB Audio Device"), MicType::Usb);
        assert_eq!(MicType::detect("Lavalier Clip-On"), MicType::Lavalier);
        assert!(
            MicType::Dynamic.preset().target_threshold > MicType::Unknown.preset().target_threshold
        );
        assert!(
            MicType::Condenser.preset().target_threshold
                < MicType::Unknown.preset().target_threshold
        );
    }

    #[test]
    fn light_mode_lowers_noise_and_stays_finite() {
        let n = 48_000;
        let noise = white(n, 0.05, 99);
        let started = std::time::Instant::now();
        let output = render(VoiceMode::Light, 1.0, &noise);
        let elapsed = started.elapsed();
        assert!(output.iter().all(|s| s.is_finite()));
        // Skip the fixed delay and the model's fade-in.
        let in_rms = rms(&noise[n / 2..]);
        let out_rms = rms(&output[n / 2..]);
        assert!(
            out_rms < in_rms * 0.75,
            "light mode noise rms {out_rms} vs {in_rms}"
        );
        // One second of audio should be comfortably faster than real time,
        // even in a debug build. Release builds are far under this.
        assert!(
            elapsed.as_millis() < 1_000,
            "light mode took {elapsed:?} for 1 second of audio"
        );
    }

    #[test]
    fn light_mode_keeps_a_loud_harmonic() {
        let n = 48_000;
        let mut tone = vec![0.0; n];
        for (i, sample) in tone.iter_mut().enumerate() {
            let t = i as f32 / 48_000.0;
            *sample = (2.0 * std::f32::consts::PI * 180.0 * t).sin() * 0.2
                + (2.0 * std::f32::consts::PI * 360.0 * t).sin() * 0.1
                + (2.0 * std::f32::consts::PI * 540.0 * t).sin() * 0.05;
        }
        let output = render(VoiceMode::Light, 1.0, &tone);
        let out_rms = rms(&output[n / 2..]);
        assert!(out_rms > 0.08, "harmonic was crushed to {out_rms}");
    }

    #[test]
    fn strong_and_isolate_produce_finite_audio() {
        let n = FRAME * 8;
        let noise = white(n, 0.04, 3);
        for mode in [VoiceMode::Strong, VoiceMode::Isolate, VoiceMode::Smooth] {
            let output = render(mode, 1.0, &noise);
            assert!(
                output.iter().all(|s| s.is_finite()),
                "{mode:?} produced a non-finite sample"
            );
            assert_eq!(output.len(), noise.len());
        }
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

    fn chirp(n: usize) -> Vec<f32> {
        let mut phase = 0.0f32;
        let mut out = vec![0.0; n];
        for (i, sample) in out.iter_mut().enumerate() {
            let f = 140.0 + 700.0 * (i as f32 / n as f32);
            phase += f / SAMPLE_RATE;
            *sample = (std::f32::consts::TAU * phase).sin() * 0.22;
        }
        out
    }

    /// Earliest lag that is nearly as good as the best one. A periodic tone has
    /// a peak every cycle; the first strong peak is the real delay.
    fn correlation_lag(input: &[f32], output: &[f32]) -> usize {
        let start = 6_000.min(input.len() / 5);
        let span = 8_000.min(input.len() / 3);
        let mut dots = Vec::with_capacity(4_000);
        let mut best = f32::MIN;
        for lag in 0..4_000 {
            if start + span + lag >= output.len() {
                break;
            }
            let mut dot = 0.0f32;
            for i in start..start + span {
                dot += input[i] * output[i + lag];
            }
            best = best.max(dot);
            dots.push(dot);
        }
        dots.iter()
            .position(|dot| *dot >= best * 0.82 && *dot > 0.0)
            .unwrap_or(0)
    }

    fn vowel(n: usize, air_hz: f32) -> Vec<f32> {
        let mut tone = vec![0.0; n];
        for (i, sample) in tone.iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE;
            *sample = (std::f32::consts::TAU * 180.0 * t).sin() * 0.2
                + (std::f32::consts::TAU * 360.0 * t).sin() * 0.1
                + (std::f32::consts::TAU * 720.0 * t).sin() * 0.05;
            if air_hz > 0.0 {
                *sample += (std::f32::consts::TAU * air_hz * t).sin() * 0.04;
            }
        }
        tone
    }

    #[test]
    fn smooth_lowers_noise_and_keeps_air() {
        let n = 48_000;
        let noise = white(n, 0.05, 21);
        let output = render(VoiceMode::Smooth, 0.9, &noise);
        let in_rms = rms(&noise[n / 2..]);
        let out_rms = rms(&output[n / 2..]);
        assert!(
            out_rms < in_rms * 0.85,
            "smooth noise rms {out_rms} vs {in_rms}"
        );
        let tone = vowel(n, 8_000.0);
        let kept = render(VoiceMode::Smooth, 0.85, &tone);
        let air = goertzel(&kept[n / 2..], 8_000.0) / goertzel(&tone[n / 2..], 8_000.0);
        let body = goertzel(&kept[n / 2..], 180.0) / goertzel(&tone[n / 2..], 180.0);
        assert!(body > 0.75, "smooth dulled the vowel ({body})");
        assert!(air > 0.55, "smooth stripped 8 kHz air ({air})");
    }

    #[test]
    fn isolate_keeps_air_above_the_model() {
        let n = 48_000;
        let mut tone = vowel(n, 10_000.0);
        // A little syllabic movement, so the model has something speech-shaped
        // to follow instead of a frozen buzzer.
        for (i, sample) in tone.iter_mut().enumerate() {
            let syllable =
                0.65 + 0.35 * (std::f32::consts::TAU * 4.0 * i as f32 / SAMPLE_RATE).sin();
            *sample *= syllable;
        }
        let output = render(VoiceMode::Isolate, 1.0, &tone);
        assert!(output.iter().all(|sample| sample.is_finite()));
        let air =
            goertzel(&output[n / 2..], 10_000.0) / goertzel(&tone[n / 2..], 10_000.0).max(1.0e-8);
        assert!(
            air > 0.35,
            "isolate dropped 10 kHz air to {air}; the high band is not being mixed back"
        );
        let gentle = render(VoiceMode::Isolate, 0.25, &tone);
        let body = goertzel(&gentle[n / 2..], 180.0) / goertzel(&tone[n / 2..], 180.0).max(1.0e-8);
        assert!(
            body > 0.35,
            "a mild isolate setting removed the vowel ({body})"
        );
    }

    #[test]
    fn measured_delays_match_the_published_ones() {
        let n = 48_000;
        let tone = chirp(n);
        for mode in [
            VoiceMode::Light,
            VoiceMode::Strong,
            VoiceMode::Smooth,
            VoiceMode::Isolate,
        ] {
            // Mild strength keeps a chirp intact enough to correlate. Full
            // strength on Isolate is allowed to reshape it.
            let strength = if mode == VoiceMode::Isolate {
                0.2
            } else {
                0.55
            };
            let output = render(mode, strength, &tone);
            let lag = correlation_lag(&tone, &output);
            let published = mode.added_delay_samples();
            assert!(
                (lag as i32 - published as i32).abs() <= 64,
                "{mode:?} measured {lag} samples ({:.2} ms), published {published} ({:.2} ms)",
                lag as f32 * 1_000.0 / SAMPLE_RATE,
                mode.added_delay_ms()
            );
        }
    }
}
