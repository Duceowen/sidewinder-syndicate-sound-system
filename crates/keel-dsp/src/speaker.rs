use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use realfft::RealFftPlanner;

use crate::{db_to_lin, smooth_coeff, Biquad, FilterKind, VoiceMode, VoiceParams, SAMPLE_RATE};

const MODEL_BYTES: u64 = 26_530_309;
const EMBEDDING_DIM: usize = 256;
/// Analysis window at 16 kHz. 400 ms is enough for an embedding and is about
/// half the work of the old 750 ms window.
const ANALYSIS_16K: usize = 6_400;
/// How often a new score is requested, at 16 kHz (100 ms).
const HOP_16K: usize = 1_600;
/// Fixed delay while My voice is selected. The model runs beside this, so a
/// slow embedding does not hold the microphone.
pub const TARGET_DELAY_SAMPLES: usize = HOP_16K * 3;
const ENROLL_WINDOW: usize = 8_000;
const ENROLL_SAMPLES: usize = 3;
const ENROLL_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_CONSISTENCY: f32 = 0.20;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EnrollmentInfo {
    pub active: bool,
    pub good: u32,
    pub rejected: u32,
    pub elapsed_ms: u32,
    pub peak: f32,
}

#[derive(Debug)]
enum Command {
    #[allow(dead_code)]
    Analyze {
        id: u64,
        window: Vec<f32>,
        profile: Vec<f32>,
    },
    Enroll {
        window: Vec<f32>,
    },
}

#[derive(Debug)]
enum Response {
    Analysis {
        id: u64,
        result: Result<f32, String>,
    },
    Enrollment(Result<Option<Vec<f32>>, String>),
}

struct PendingChunk {
    id: u64,
    samples: Vec<f32>,
}

/// One analysis the audio thread fills and the worker reads.
///
/// The audio thread writes the window only while `state` is 0, then stores 1
/// with release ordering. The worker swaps 1 to 2, reads, writes the gain, and
/// stores 0. Those are the only accesses, so the callback does not lock.
struct AnalysisJob {
    state: AtomicU8,
    gain_bits: AtomicU32,
    failed: AtomicBool,
    window: UnsafeCell<Box<[f32]>>,
    profile: UnsafeCell<[f32; EMBEDDING_DIM]>,
    threshold: UnsafeCell<f32>,
    strength: UnsafeCell<f32>,
}

unsafe impl Sync for AnalysisJob {}

impl AnalysisJob {
    fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
            failed: AtomicBool::new(false),
            window: UnsafeCell::new(vec![0.0; ANALYSIS_16K].into_boxed_slice()),
            profile: UnsafeCell::new([0.0; EMBEDDING_DIM]),
            threshold: UnsafeCell::new(0.42),
            strength: UnsafeCell::new(0.8),
        }
    }
}

struct SpeakerModel {
    session: Session,
}

impl SpeakerModel {
    fn load(model: &Path, runtime: &Path) -> Result<Self, String> {
        let size = std::fs::metadata(model)
            .map_err(|err| format!("speaker model is unavailable: {err}"))?
            .len();
        if size != MODEL_BYTES {
            return Err(format!("speaker model has the wrong size ({size} bytes)"));
        }
        if !runtime.is_file() {
            return Err("ONNX Runtime is unavailable".into());
        }
        if std::env::var_os("OMP_NUM_THREADS").is_none() {
            unsafe {
                std::env::set_var("OMP_NUM_THREADS", "1");
            }
        }
        ort::init_from(runtime)
            .map_err(|err| format!("could not load ONNX Runtime: {err}"))?
            .commit();
        let session = Session::builder()
            .and_then(|builder| {
                builder
                    .with_intra_threads(1)?
                    .with_optimization_level(GraphOptimizationLevel::Level1)?
                    .commit_from_file(model)
            })
            .map_err(|err| format!("could not load the speaker model: {err}"))?;
        Ok(Self { session })
    }

    fn embed(&mut self, window: &[f32]) -> Result<Option<Vec<f32>>, String> {
        let mut voiced = Vec::with_capacity(window.len());
        for frame in window.chunks_exact(400) {
            let rms = (frame.iter().map(|sample| sample * sample).sum::<f32>()
                / frame.len() as f32)
                .sqrt();
            if rms >= 0.002 {
                voiced.extend_from_slice(frame);
            }
        }
        if voiced.len() < 4_000 {
            return Ok(None);
        }
        let features = fbank(&voiced);
        if features.is_empty() {
            return Ok(None);
        }
        let flat: Vec<f32> = features.iter().flatten().copied().collect();
        let shape = [1, features.len() as i64, N_MELS as i64];
        let input = Tensor::from_array((shape, flat))
            .map_err(|err| format!("speaker input failed: {err}"))?;
        let mut outputs = self
            .session
            .run(ort::inputs!["feats" => input])
            .map_err(|err| format!("speaker inference failed: {err}"))?;
        let value = outputs
            .remove("embs")
            .ok_or_else(|| "speaker model returned no embedding".to_string())?;
        let (_shape, values) = value
            .try_extract_tensor::<f32>()
            .map_err(|err| format!("speaker output failed: {err}"))?;
        if values.len() != EMBEDDING_DIM {
            return Err(format!("speaker model returned {} values", values.len()));
        }
        Ok(normalize(values.to_vec()))
    }
}

fn poll_job(
    job: &AnalysisJob,
    speaker: &mut Option<SpeakerModel>,
    failure: &mut Option<String>,
    model: &Path,
    runtime: &Path,
) {
    if job.state.load(Ordering::Acquire) != 1 {
        return;
    }
    if job
        .state
        .compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if speaker.is_none() && failure.is_none() {
        match SpeakerModel::load(model, runtime) {
            Ok(loaded) => *speaker = Some(loaded),
            Err(err) => *failure = Some(err),
        }
    }
    let gain = if failure.is_some() {
        job.failed.store(true, Ordering::Relaxed);
        1.0
    } else if let Some(model) = speaker.as_mut() {
        // The audio thread will not touch these until we store state 0.
        let (window, profile, threshold, strength) = unsafe {
            (
                &*job.window.get(),
                *job.profile.get(),
                *job.threshold.get(),
                *job.strength.get(),
            )
        };
        match model.embed(window) {
            Ok(Some(embedding)) => target_gain(cosine(&profile, &embedding), threshold, strength),
            Ok(None) => f32::from_bits(job.gain_bits.load(Ordering::Relaxed)),
            Err(_) => {
                job.failed.store(true, Ordering::Relaxed);
                1.0
            }
        }
    } else {
        1.0
    };
    job.gain_bits.store(gain.to_bits(), Ordering::Release);
    job.state.store(0, Ordering::Release);
}

fn worker(
    model: PathBuf,
    runtime: PathBuf,
    commands: Receiver<Command>,
    responses: Sender<Response>,
    stop: Arc<AtomicBool>,
    job: Arc<AnalysisJob>,
) {
    let mut speaker: Option<SpeakerModel> = None;
    let mut failure: Option<String> = None;
    while !stop.load(Ordering::Relaxed) {
        poll_job(&job, &mut speaker, &mut failure, &model, &runtime);
        let command = match commands.recv_timeout(Duration::from_millis(4)) {
            Ok(command) => command,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if speaker.is_none() && failure.is_none() {
            match SpeakerModel::load(&model, &runtime) {
                Ok(loaded) => speaker = Some(loaded),
                Err(err) => failure = Some(err),
            }
        }
        if let Some(err) = failure.as_ref() {
            let message = err.clone();
            match command {
                Command::Analyze { id, .. } => {
                    let _ = responses.send(Response::Analysis {
                        id,
                        result: Err(message),
                    });
                }
                Command::Enroll { .. } => {
                    let _ = responses.send(Response::Enrollment(Err(message)));
                }
            }
            continue;
        }
        let Some(speaker) = speaker.as_mut() else {
            continue;
        };
        match command {
            Command::Analyze {
                id,
                window,
                profile,
            } => {
                let result = speaker.embed(&window).map(|embedding| {
                    embedding
                        .as_ref()
                        .map(|value| cosine(&profile, value))
                        .unwrap_or(0.0)
                });
                let _ = responses.send(Response::Analysis { id, result });
            }
            Command::Enroll { window } => {
                let _ = responses.send(Response::Enrollment(speaker.embed(&window)));
            }
        }
    }
}

pub struct TargetVoiceGate {
    enabled: bool,
    threshold: f32,
    strength: f32,
    profile: Option<Vec<f32>>,
    model: PathBuf,
    runtime: PathBuf,
    commands: Option<Sender<Command>>,
    responses: Option<Receiver<Response>>,
    thread: Option<JoinHandle<()>>,
    stop: Option<Arc<AtomicBool>>,
    job: Option<Arc<AnalysisJob>>,
    delay: Vec<f32>,
    delay_pos: usize,
    live_analysis: Vec<f32>,
    live_pos: usize,
    live_filled: bool,
    live_hop: usize,
    live_decim: usize,
    live_lp: Biquad,
    live_lp2: Biquad,
    attack: f32,
    release: f32,
    downsample: [f32; 3],
    downsample_count: usize,
    next_id: u64,
    pending: VecDeque<PendingChunk>,
    ready: VecDeque<f32>,
    gain: f32,
    status: String,
    enrolling: bool,
    enrollment: Vec<f32>,
    enrollment_pending: usize,
    enrollment_embeddings: Vec<Vec<f32>>,
    enrollment_result: Option<Result<Vec<f32>, String>>,
    enrollment_active: bool,
    enrollment_good: usize,
    enrollment_rejected: usize,
    enrollment_started: Option<Instant>,
    enrollment_peak: f32,
}

impl TargetVoiceGate {
    pub fn new() -> Self {
        Self {
            enabled: false,
            threshold: 0.5,
            strength: 0.85,
            profile: None,
            model: default_model_path(),
            runtime: default_runtime_path(),
            commands: None,
            responses: None,
            thread: None,
            stop: None,
            job: None,
            delay: vec![0.0; TARGET_DELAY_SAMPLES],
            delay_pos: 0,
            live_analysis: vec![0.0; ANALYSIS_16K],
            live_pos: 0,
            live_filled: false,
            live_hop: 0,
            live_decim: 0,
            live_lp: Biquad::design(FilterKind::LowPass, 7_000.0, 0.0, 0.707, SAMPLE_RATE),
            live_lp2: Biquad::design(FilterKind::LowPass, 7_000.0, 0.0, 0.707, SAMPLE_RATE),
            attack: smooth_coeff(0.015, SAMPLE_RATE),
            release: smooth_coeff(0.12, SAMPLE_RATE),
            downsample: [0.0; 3],
            downsample_count: 0,
            next_id: 0,
            pending: VecDeque::with_capacity(4),
            ready: VecDeque::with_capacity(TARGET_DELAY_SAMPLES * 2),
            gain: 1.0,
            status: String::new(),
            enrolling: false,
            enrollment: Vec::with_capacity(ENROLL_WINDOW),
            enrollment_pending: 0,
            enrollment_embeddings: Vec::with_capacity(ENROLL_SAMPLES),
            enrollment_result: None,
            enrollment_active: false,
            enrollment_good: 0,
            enrollment_rejected: 0,
            enrollment_started: None,
            enrollment_peak: 0.0,
        }
    }

    pub fn set(&mut self, params: &VoiceParams) {
        let enabled = params.mode == VoiceMode::Target;
        let threshold = params.target_threshold.clamp(0.2, 0.8);
        let strength = params.strength.clamp(0.0, 1.0);
        if enabled != self.enabled {
            self.enabled = enabled;
            self.reset_analysis();
            if !enabled && !self.enrolling {
                self.stop_worker();
            }
        }
        self.threshold = threshold;
        self.strength = strength;
        if enabled && self.profile.is_some() {
            self.ensure_worker();
            if self.status.is_empty() {
                self.status = "Target voice ready".into();
            }
        } else if enabled && !self.enrolling {
            self.status = "Enroll your voice first".into();
        }
    }

    pub fn set_profile(&mut self, profile: &[f32]) {
        let normalized = normalize(profile.to_vec());
        let changed = normalized != self.profile;
        self.profile = normalized;
        if changed {
            self.reset_analysis();
            if self.enabled && self.profile.is_some() {
                self.status = "Target voice ready".into();
                self.ensure_worker();
            } else if self.enabled {
                self.status = "Enroll your voice first".into();
                if !self.enrolling {
                    self.stop_worker();
                }
            }
        }
    }

    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        if self.enrolling {
            output.copy_from_slice(input);
            if self
                .enrollment_started
                .map(|started| started.elapsed() > ENROLL_TIMEOUT)
                .unwrap_or(false)
            {
                let good = self.enrollment_good;
                self.fail_enrollment(format!(
                    "Enrollment timed out with {good}/{ENROLL_SAMPLES} good samples. Try again in a quiet room."
                ));
                output.copy_from_slice(input);
                return;
            }
            for sample in input {
                self.accept_sample(*sample);
            }
            self.poll_responses();
            return;
        }
        if !self.enabled || self.profile.is_none() {
            output.copy_from_slice(input);
            return;
        }
        self.note_model_failure();
        let frames = input.len().min(output.len());
        for index in 0..frames {
            let sample = input[index];
            let delayed = self.delay[self.delay_pos];
            self.delay[self.delay_pos] = sample;
            self.delay_pos += 1;
            if self.delay_pos == self.delay.len() {
                self.delay_pos = 0;
            }
            let low = self.live_lp2.process(self.live_lp.process(sample));
            self.live_decim += 1;
            if self.live_decim == 3 {
                self.live_decim = 0;
                self.live_analysis[self.live_pos] = low;
                self.live_pos += 1;
                if self.live_pos == self.live_analysis.len() {
                    self.live_pos = 0;
                    self.live_filled = true;
                }
                self.live_hop += 1;
                if self.live_hop == HOP_16K && self.live_filled {
                    self.live_hop = 0;
                    self.submit_window();
                }
            }
            let target = self
                .job
                .as_ref()
                .map(|job| f32::from_bits(job.gain_bits.load(Ordering::Acquire)))
                .unwrap_or(1.0);
            let coeff = if target > self.gain {
                self.attack
            } else {
                self.release
            };
            self.gain += (target - self.gain) * coeff;
            output[index] = delayed * self.gain;
        }
        if frames < output.len() {
            output[frames..].fill(0.0);
        }
    }

    pub fn start_enrollment(&mut self) {
        self.reset_analysis();
        self.enrolling = true;
        self.enrollment.clear();
        self.enrollment_pending = 0;
        self.enrollment_embeddings.clear();
        self.enrollment_result = None;
        self.enrollment_active = true;
        self.enrollment_good = 0;
        self.enrollment_rejected = 0;
        self.enrollment_started = Some(Instant::now());
        self.enrollment_peak = 0.0;
        self.status = "Listening… say something normally (0/3 good samples)".into();
        self.ensure_worker();
    }

    /// Cancel an enrollment attempt without touching an existing profile or mode.
    pub fn cancel_enrollment(&mut self) {
        if !self.enrolling {
            return;
        }
        self.enrolling = false;
        self.enrollment_active = false;
        self.enrollment.clear();
        self.enrollment_pending = 0;
        self.enrollment_embeddings.clear();
        self.enrollment_result = None;
        self.reset_analysis();
        self.status = if self.profile.is_some() {
            "Enrollment cancelled. Existing voice profile kept.".into()
        } else {
            "Enrollment cancelled.".into()
        };
        if !self.enabled {
            self.stop_worker();
        }
    }

    pub fn enrollment_info(&self) -> EnrollmentInfo {
        EnrollmentInfo {
            active: self.enrollment_active,
            good: self.enrollment_good as u32,
            rejected: self.enrollment_rejected as u32,
            elapsed_ms: self
                .enrollment_started
                .map(|started| started.elapsed().as_millis().min(u32::MAX as u128) as u32)
                .unwrap_or(0),
            peak: self.enrollment_peak,
        }
    }

    pub fn take_enrollment(&mut self) -> Option<Result<Vec<f32>, String>> {
        let result = self.enrollment_result.take();
        if let Some(Ok(profile)) = result.as_ref() {
            self.profile = Some(profile.clone());
            self.status = "Voice enrolled".into();
        }
        result
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    fn ensure_worker(&mut self) {
        if self.commands.is_some() {
            return;
        }
        let (command_tx, command_rx) = mpsc::channel();
        let (response_tx, response_rx) = mpsc::channel();
        let model = self.model.clone();
        let runtime = self.runtime.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let job = Arc::new(AnalysisJob::new());
        let thread_job = Arc::clone(&job);
        self.thread = thread::Builder::new()
            .name("keel-speaker".into())
            .spawn(move || {
                worker(
                    model,
                    runtime,
                    command_rx,
                    response_tx,
                    thread_stop,
                    thread_job,
                )
            })
            .ok();
        self.job = Some(job);
        self.commands = Some(command_tx);
        self.responses = Some(response_rx);
        self.stop = Some(stop);
    }

    fn stop_worker(&mut self) {
        self.commands.take();
        self.responses.take();
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.job.take();
    }

    fn reset_analysis(&mut self) {
        self.downsample_count = 0;
        self.next_id = self.next_id.wrapping_add(1);
        self.pending.clear();
        self.ready.clear();
        self.gain = 1.0;
        self.delay.fill(0.0);
        self.delay_pos = 0;
        self.live_analysis.fill(0.0);
        self.live_pos = 0;
        self.live_filled = false;
        self.live_hop = 0;
        self.live_decim = 0;
        if let Some(job) = &self.job {
            job.gain_bits.store(1.0f32.to_bits(), Ordering::Relaxed);
        }
    }

    fn note_model_failure(&mut self) {
        let failed = self
            .job
            .as_ref()
            .map(|job| job.failed.load(Ordering::Relaxed))
            .unwrap_or(false);
        if failed && !self.status.starts_with("Speaker model") {
            self.status =
                "Speaker model is unavailable. The microphone is delayed, but not filtered.".into();
        }
    }

    fn submit_window(&mut self) {
        let Some(job) = self.job.as_ref() else {
            return;
        };
        if job.state.load(Ordering::Acquire) != 0 {
            return;
        }
        let Some(profile) = self.profile.as_ref() else {
            return;
        };
        if profile.len() != EMBEDDING_DIM {
            return;
        }
        unsafe {
            let dst = &mut *job.window.get();
            let pos = self.live_pos;
            let tail = ANALYSIS_16K - pos;
            dst[..tail].copy_from_slice(&self.live_analysis[pos..]);
            dst[tail..].copy_from_slice(&self.live_analysis[..pos]);
            let slot = &mut *job.profile.get();
            for (into, value) in slot.iter_mut().zip(profile) {
                *into = *value;
            }
            *job.threshold.get() = self.threshold;
            *job.strength.get() = self.strength;
        }
        job.state.store(1, Ordering::Release);
    }

    fn accept_sample(&mut self, sample: f32) {
        self.downsample[self.downsample_count] = sample;
        self.downsample_count += 1;
        if self.downsample_count < 3 {
            return;
        }
        let value = (self.downsample[0] + self.downsample[1] + self.downsample[2]) / 3.0;
        self.downsample_count = 0;
        {
            self.enrollment_peak = self.enrollment_peak.max(value.abs());
            self.enrollment.push(value);
            if self.enrollment.len() == ENROLL_WINDOW {
                let window = std::mem::take(&mut self.enrollment);
                let rms = (window.iter().map(|s| s * s).sum::<f32>() / window.len() as f32).sqrt();
                if rms < 0.004 {
                    self.enrollment_rejected += 1;
                    self.status = format!(
                        "Too quiet — move closer or speak up. {} good, {} skipped.",
                        self.enrollment_good, self.enrollment_rejected
                    );
                } else if self
                    .commands
                    .as_ref()
                    .and_then(|sender| sender.send(Command::Enroll { window }).ok())
                    .is_some()
                {
                    self.enrollment_pending += 1;
                    let collected = self.enrollment_good + self.enrollment_pending;
                    let step = collected.min(ENROLL_SAMPLES);
                    self.status =
                        format!("Listening… keep talking naturally ({step}/{ENROLL_SAMPLES} good)");
                } else {
                    self.enrollment_rejected += 1;
                    self.status = "Voice engine is not ready. Try again.".into();
                }
            }
        }
    }

    fn poll_responses(&mut self) {
        let Some(responses) = self.responses.take() else {
            return;
        };
        let mut disconnected = false;
        loop {
            match responses.try_recv() {
                Ok(Response::Analysis { id, result }) => {
                    let Some(index) = self.pending.iter().position(|chunk| chunk.id == id) else {
                        continue;
                    };
                    if index != 0 {
                        continue;
                    }
                    let mut chunk = self.pending.pop_front().unwrap();
                    match result {
                        Ok(score) => {
                            let target = target_gain(score, self.threshold, self.strength);
                            apply_gain(&mut chunk.samples, &mut self.gain, target);
                        }
                        Err(err) => {
                            self.status = err;
                            while let Some(waiting) = self.pending.pop_front() {
                                self.ready.extend(waiting.samples);
                            }
                        }
                    }
                    self.ready.extend(chunk.samples);
                }
                Ok(Response::Enrollment(result)) => {
                    self.enrollment_pending = self.enrollment_pending.saturating_sub(1);
                    match result {
                        Ok(Some(embedding)) => {
                            self.enrollment_embeddings.push(embedding);
                            self.enrollment_good = self.enrollment_embeddings.len();
                            let step = self.enrollment_good.min(ENROLL_SAMPLES);
                            self.status = format!(
                                "Good sample {step}/{ENROLL_SAMPLES}. Keep talking naturally."
                            );
                            if self.enrollment_good >= ENROLL_SAMPLES
                                && self.enrollment_pending == 0
                            {
                                self.finish_enrollment();
                            }
                        }
                        Ok(None) => {
                            self.enrollment_rejected += 1;
                            self.status = format!(
                                "Could not hear a clear voice there. {} good, {} skipped. Keep talking.",
                                self.enrollment_good, self.enrollment_rejected
                            );
                        }
                        Err(err) => self.fail_enrollment(err),
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    self.commands.take();
                    self.thread.take();
                    self.status = "Speaker engine stopped".into();
                    while let Some(chunk) = self.pending.pop_front() {
                        self.ready.extend(chunk.samples);
                    }
                    break;
                }
            }
        }
        if !disconnected && self.commands.is_some() {
            self.responses = Some(responses);
        }
    }

    fn finish_enrollment(&mut self) {
        let consistency = consistency(&self.enrollment_embeddings);
        let Some(profile) = robust_centroid(&self.enrollment_embeddings) else {
            self.fail_enrollment(
                "The samples did not form a usable profile. Try again in a quieter room.".into(),
            );
            return;
        };
        if consistency < MIN_CONSISTENCY {
            // Keep the best matching subset instead of discarding the attempt.
            self.status = format!(
                "Profile saved from the best matching samples (match {:.2}).",
                consistency
            );
        } else {
            self.status = format!("Voice profile ready (match {:.2}).", consistency);
        }
        self.enrolling = false;
        self.enrollment_active = false;
        self.enrollment_result = Some(Ok(profile));
        if !self.enabled {
            self.stop_worker();
        }
    }

    fn fail_enrollment(&mut self, message: String) {
        self.enrolling = false;
        self.enrollment_active = false;
        self.enrollment_result = Some(Err(message.clone()));
        self.status = message;
        if !self.enabled {
            self.stop_worker();
        }
    }
}

impl Default for TargetVoiceGate {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TargetVoiceGate {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

fn apply_gain(samples: &mut [f32], gain: &mut f32, target: f32) {
    let attack = smooth_coeff(0.015, SAMPLE_RATE);
    let release = smooth_coeff(0.12, SAMPLE_RATE);
    for sample in samples {
        let coeff = if target > *gain { attack } else { release };
        *gain += (target - *gain) * coeff;
        *sample *= *gain;
    }
}

fn target_gain(score: f32, threshold: f32, strength: f32) -> f32 {
    if score >= threshold {
        return 1.0;
    }
    let width = 0.12;
    let blend = ((score - (threshold - width)) / width).clamp(0.0, 1.0);
    let closed = db_to_lin(-(6.0 + strength * 36.0));
    closed + (1.0 - closed) * blend
}

fn normalize(mut values: Vec<f32>) -> Option<Vec<f32>> {
    if values.len() != EMBEDDING_DIM || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let norm = values.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm <= 1.0e-6 {
        return None;
    }
    for value in &mut values {
        *value /= norm;
    }
    Some(values)
}

fn centroid(samples: &[Vec<f32>]) -> Option<Vec<f32>> {
    let mut sum = vec![0.0; EMBEDDING_DIM];
    for sample in samples {
        for (total, value) in sum.iter_mut().zip(sample) {
            *total += value;
        }
    }
    for value in &mut sum {
        *value /= samples.len() as f32;
    }
    normalize(sum)
}

fn robust_centroid(samples: &[Vec<f32>]) -> Option<Vec<f32>> {
    if samples.len() <= 2 || consistency(samples) >= MIN_CONSISTENCY {
        return centroid(samples);
    }
    // One sample can be affected by coughing, a door, or a phone buzzing.
    // Keep the two closest embeddings instead of rejecting the whole attempt.
    let mut best = (0usize, 1usize, -1.0f32);
    for at in 0..samples.len() {
        for other in (at + 1)..samples.len() {
            let score = cosine(&samples[at], &samples[other]);
            if score > best.2 {
                best = (at, other, score);
            }
        }
    }
    centroid(&[samples[best.0].clone(), samples[best.1].clone()])
}

fn consistency(samples: &[Vec<f32>]) -> f32 {
    let mut total = 0.0;
    let mut pairs = 0;
    for (at, sample) in samples.iter().enumerate() {
        for other in &samples[at + 1..] {
            total += cosine(sample, other);
            pairs += 1;
        }
    }
    if pairs == 0 {
        1.0
    } else {
        total / pairs as f32
    }
}

fn cosine(left: &[f32], right: &[f32]) -> f32 {
    left.iter()
        .zip(right)
        .map(|(a, b)| a * b)
        .sum::<f32>()
        .clamp(-1.0, 1.0)
}

fn default_model_path() -> PathBuf {
    if let Some(path) = std::env::var_os("KEEL_SPEAKER_MODEL") {
        return PathBuf::from(path);
    }
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("models")
        .join("voxceleb_resnet34_LM.onnx")
}

fn default_runtime_path() -> PathBuf {
    if let Some(path) = std::env::var_os("ORT_DYLIB_PATH") {
        return PathBuf::from(path);
    }
    let base = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let direct = if cfg!(windows) {
        base.join("onnxruntime.dll")
    } else {
        base.join("libonnxruntime.so")
    };
    if direct.is_file() {
        direct
    } else if cfg!(windows) {
        base.join("lib").join("onnxruntime.dll")
    } else {
        base.join("lib").join("libonnxruntime.so")
    }
}

const FRAME_LENGTH: usize = 400;
const FRAME_SHIFT: usize = 160;
const PADDED_LENGTH: usize = 512;
const N_FREQS: usize = PADDED_LENGTH / 2 + 1;
const N_FFT_BINS: usize = PADDED_LENGTH / 2;
const N_MELS: usize = 80;

fn fbank(samples: &[f32]) -> Vec<[f32; N_MELS]> {
    if samples.len() < FRAME_LENGTH {
        return Vec::new();
    }
    let n_frames = 1 + (samples.len() - FRAME_LENGTH) / FRAME_SHIFT;
    let window = hamming();
    let mel = mel_filterbank();
    let fft = RealFftPlanner::<f64>::new().plan_fft_forward(PADDED_LENGTH);
    let mut input = fft.make_input_vec();
    let mut spectrum = fft.make_output_vec();
    let mut power = [0.0_f64; N_FREQS];
    let mut features = vec![[0.0_f64; N_MELS]; n_frames];
    for (index, feature) in features.iter_mut().enumerate() {
        let frame = &samples[index * FRAME_SHIFT..index * FRAME_SHIFT + FRAME_LENGTH];
        for (into, sample) in input.iter_mut().zip(frame) {
            *into = f64::from(*sample) * 32_768.0;
        }
        input[FRAME_LENGTH..].fill(0.0);
        let offset = input[..FRAME_LENGTH].iter().sum::<f64>() / FRAME_LENGTH as f64;
        for value in &mut input[..FRAME_LENGTH] {
            *value -= offset;
        }
        for at in (1..FRAME_LENGTH).rev() {
            input[at] -= 0.97 * input[at - 1];
        }
        input[0] -= 0.97 * input[0];
        for (value, weight) in input[..FRAME_LENGTH].iter_mut().zip(window) {
            *value *= f64::from(*weight);
        }
        let _ = fft.process(&mut input, &mut spectrum);
        for (bin, value) in power.iter_mut().zip(&spectrum) {
            *bin = value.norm_sqr();
        }
        for (out, filter) in feature.iter_mut().zip(mel) {
            let energy: f64 = power[..N_FFT_BINS]
                .iter()
                .zip(filter)
                .map(|(p, w)| p * w)
                .sum();
            *out = energy.max(f32::EPSILON as f64).ln();
        }
    }
    let mut mean = [0.0_f64; N_MELS];
    for feature in &features {
        for (sum, value) in mean.iter_mut().zip(feature) {
            *sum += value;
        }
    }
    features
        .iter()
        .map(|feature| {
            std::array::from_fn(|bin| (feature[bin] - mean[bin] / n_frames as f64) as f32)
        })
        .collect()
}

fn hamming() -> &'static [f32; FRAME_LENGTH] {
    static WINDOW: OnceLock<[f32; FRAME_LENGTH]> = OnceLock::new();
    WINDOW.get_or_init(|| {
        std::array::from_fn(|n| {
            let phase = std::f64::consts::TAU * n as f64 / (FRAME_LENGTH - 1) as f64;
            (0.54 - 0.46 * phase.cos()) as f32
        })
    })
}

fn mel_filterbank() -> &'static Vec<[f64; N_FFT_BINS]> {
    static FILTERS: OnceLock<Vec<[f64; N_FFT_BINS]>> = OnceLock::new();
    FILTERS.get_or_init(|| {
        let hz_to_mel = |hz: f64| 1127.0 * (1.0 + hz / 700.0).ln();
        let bin_width = 16_000.0 / PADDED_LENGTH as f64;
        let mel_low = hz_to_mel(20.0);
        let mel_high = hz_to_mel(8_000.0);
        let mel_delta = (mel_high - mel_low) / (N_MELS + 1) as f64;
        (0..N_MELS)
            .map(|filter| {
                let left = mel_low + filter as f64 * mel_delta;
                let center = left + mel_delta;
                let right = center + mel_delta;
                std::array::from_fn(|bin| {
                    let mel = hz_to_mel(bin_width * bin as f64);
                    if mel <= left || mel >= right {
                        0.0
                    } else if mel <= center {
                        (mel - left) / (center - left)
                    } else {
                        (right - mel) / (right - center)
                    }
                })
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn my_voice_delays_by_one_hop_and_does_not_wait_on_the_model() {
        let mut gate = TargetVoiceGate::new();
        let mut profile = vec![0.0; EMBEDDING_DIM];
        profile[0] = 1.0;
        gate.set_profile(&profile);
        gate.set(&VoiceParams {
            mode: VoiceMode::Target,
            strength: 0.8,
            target_threshold: 0.5,
            ..VoiceParams::default()
        });
        let n = TARGET_DELAY_SAMPLES + 8_000;
        let mut input = vec![0.0; n];
        input[200] = 0.8;
        let mut output = vec![0.0; n];
        let started = std::time::Instant::now();
        gate.process(&input, &mut output);
        let elapsed = started.elapsed();
        let peak = output
            .iter()
            .position(|sample| sample.abs() > 0.4)
            .expect("delayed impulse missing");
        assert_eq!(peak, 200 + TARGET_DELAY_SAMPLES);
        assert!(
            elapsed.as_millis() < 500,
            "the microphone waited on the speaker model ({elapsed:?})"
        );
        assert_eq!(
            TARGET_DELAY_SAMPLES as f32 * 1_000.0 / SAMPLE_RATE,
            VoiceMode::Target.added_delay_ms()
        );
    }

    #[test]
    fn target_gain_opens_at_the_threshold_and_closes_below_it() {
        assert_eq!(target_gain(0.7, 0.5, 0.85), 1.0);
        assert!(target_gain(0.38, 0.5, 0.85) < 0.2);
        assert!(target_gain(0.3, 0.5, 0.85) < target_gain(0.45, 0.5, 0.85));
    }

    #[test]
    fn profiles_are_unit_length_and_reject_the_wrong_dimension() {
        let mut profile = vec![0.0; EMBEDDING_DIM];
        profile[0] = 3.0;
        profile[1] = 4.0;
        let normalized = normalize(profile).unwrap();
        assert!((normalized[0] - 0.6).abs() < 1.0e-6);
        assert!((normalized[1] - 0.8).abs() < 1.0e-6);
        assert!(normalize(vec![1.0; 2]).is_none());
    }

    #[test]
    fn centroid_averages_voice_samples() {
        let mut first = vec![0.0; EMBEDDING_DIM];
        first[0] = 1.0;
        let mut second = vec![0.0; EMBEDDING_DIM];
        second[1] = 1.0;
        let mean = centroid(&[first, second]).unwrap();
        assert!((mean[0] - mean[1]).abs() < 1.0e-6);
        assert_eq!(consistency(&[vec![1.0, 0.0], vec![1.0, 0.0]]), 1.0);
    }

    #[test]
    fn short_or_silent_windows_have_no_embedding() {
        assert!(fbank(&[0.0; 100]).is_empty());
    }

    #[test]
    #[ignore]
    fn bundled_speaker_model_runs() {
        let model = default_model_path();
        let runtime = default_runtime_path();
        let mut speaker = SpeakerModel::load(&model, &runtime).expect("bundled model loads");
        let window: Vec<f32> = (0..16_000)
            .map(|n| {
                0.4 * (std::f32::consts::TAU * 180.0 * n as f32 / 16_000.0).sin()
                    + 0.2 * (std::f32::consts::TAU * 360.0 * n as f32 / 16_000.0).sin()
                    + 0.03 * (std::f32::consts::TAU * 1_000.0 * n as f32 / 16_000.0).sin()
            })
            .collect();
        assert!(speaker.embed(&window).unwrap().is_some());
    }
}
