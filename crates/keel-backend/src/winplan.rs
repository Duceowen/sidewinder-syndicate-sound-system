// Copyright (C) 2026 Keel contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Decisions the Windows mixer can make without talking to Windows.
//!
//! The COM calls live behind `cfg(windows)`. These functions are the part
//! that can be tested on any machine: which channel a program belongs on,
//! how a device id is wrapped for the per-app endpoint API, and which
//! installed devices look like a cable the user added themselves.

use std::cell::UnsafeCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use keel_config::Pin;
use rtrb::{Consumer, Producer};

/// Render-endpoint interface id Windows uses when a per-app default is stored.
pub const RENDER_INTERFACE_GUID: &str = "{e6327cad-dcec-4949-ae8a-991e976a79d2}";

/// WinRT class that owns the undocumented per-app endpoint settings.
pub const POLICY_CLASS: &str = "Windows.Media.Internal.AudioPolicyConfig";

/// Interface id used on Windows 10 21H2 and Windows 11.
pub const POLICY_IID_CURRENT: &str = "ab3d4648-e242-459f-b02f-541c70306324";

/// Interface id used on older Windows 10 builds. Same method slot, different id.
pub const POLICY_IID_DOWNLEVEL: &str = "2a59116d-6c4f-45e0-a74f-707e3fef9258";

/// `IUnknown` (3) + `IInspectable` (3) + 19 internal methods.
/// `SetPersistedDefaultAudioEndpoint` is the next slot.
pub const POLICY_SET_SLOT: usize = 25;

/// Where a captured program should be mixed, if Keel should capture it at all.
pub fn channel_for(match_key: &str, pins: &[Pin], route_unassigned: bool) -> Option<usize> {
    keel_engine::assigned_channel(match_key, pins, route_unassigned)
}

/// A process the Windows mixer might capture.
///
/// `playing` means a render session was seen. Call apps are captured even
/// when they are only running, so a push-to-talk blip does not have to wait
/// for the next session poll and a loopback client that is still starting.
#[derive(Clone, Debug)]
pub struct CaptureCandidate {
    pub pid: u32,
    pub match_key: String,
    pub playing: bool,
}

// Keep only a small clock buffer. 4096 frames at 48 kHz was ~85 ms of
// deliberate buffering, which is plainly audible as lag and echo when gaming.
// 256 frames is ~5.3 ms; the drift controller below still absorbs small clock
// differences between the capture and render devices.
const CLOCK_TARGET_FRAMES: usize = 256;
const CLOCK_HIGH_WATER_FRAMES: usize = CLOCK_TARGET_FRAMES * 2;
const CLOCK_TAIL_FRAMES: u32 = 480;
const CLOCK_REPRIME_FRAMES: usize = 96;
const CLOCK_MAX_DRIFT: f64 = 0.005;
const CLOCK_DRIFT_GAIN: f64 = 0.0025;
const CLOCK_DEADBAND_FRAMES: isize = 16;

pub struct ClockBuffer {
    consumer: Consumer<f32>,
    position: f64,
    current: [f32; 2],
    next: [f32; 2],
    last_output: [f32; 2],
    primed: bool,
    exhausted: bool,
    tail_left: u32,
    pending_left: Option<f32>,
    ratio: f64,
    underruns: u64,
    drops: u64,
    drift_enabled: bool,
}

impl ClockBuffer {
    pub fn new(consumer: Consumer<f32>, drift_enabled: bool) -> Self {
        Self {
            consumer,
            position: 0.0,
            current: [0.0; 2],
            next: [0.0; 2],
            last_output: [0.0; 2],
            primed: false,
            exhausted: false,
            tail_left: 0,
            pending_left: None,
            ratio: 1.0,
            underruns: 0,
            drops: 0,
            drift_enabled,
        }
    }

    pub fn read(&mut self, output: &mut [f32]) -> usize {
        let frames = output.len() / 2;
        if frames == 0 {
            output.fill(0.0);
            return 0;
        }

        let mut available = self.consumer.slots();
        let pending_samples = usize::from(self.pending_left.is_some());
        let available_frames = (available + pending_samples) / 2;
        if available_frames > CLOCK_HIGH_WATER_FRAMES {
            let drop_frames = available_frames - CLOCK_TARGET_FRAMES;
            let drop_samples = drop_frames * 2 - pending_samples;
            if let Ok(chunk) = self.consumer.read_chunk(drop_samples) {
                chunk.commit_all();
                available -= drop_samples;
                self.pending_left = None;
                self.reset_interpolation();
                self.ratio = 1.0;
                self.drops += drop_frames as u64;
            }
        }

        let available_frames = (available + usize::from(self.pending_left.is_some())) / 2;
        if self.drift_enabled {
            let delta = available_frames as isize - CLOCK_TARGET_FRAMES as isize;
            let error = if delta.abs() <= CLOCK_DEADBAND_FRAMES {
                0.0
            } else {
                delta as f64 / CLOCK_TARGET_FRAMES as f64
            };
            let wanted = (1.0
                + (error * CLOCK_DRIFT_GAIN).clamp(-CLOCK_MAX_DRIFT, CLOCK_MAX_DRIFT))
            .clamp(1.0 - CLOCK_MAX_DRIFT, 1.0 + CLOCK_MAX_DRIFT);
            self.ratio = (self.ratio + (wanted - self.ratio) * CLOCK_DRIFT_GAIN)
                .clamp(1.0 - CLOCK_MAX_DRIFT, 1.0 + CLOCK_MAX_DRIFT);
        } else {
            self.ratio = 1.0;
        }

        let Ok(chunk) = self.consumer.read_chunk(available) else {
            self.reset_interpolation();
            output.fill(0.0);
            return 0;
        };
        let (first, second) = chunk.as_slices();
        let mut first = first;
        let mut second = second;
        let mut pending_left = self.pending_left.take();
        let mut consumed = 0;
        let mut pop_sample = || {
            if let Some((sample, rest)) = first.split_first() {
                first = rest;
                consumed += 1;
                return Some(*sample);
            }
            if let Some((sample, rest)) = second.split_first() {
                second = rest;
                consumed += 1;
                return Some(*sample);
            }
            None
        };
        let mut next_frame = || {
            let left = match pending_left.take() {
                Some(left) => left,
                None => pop_sample()?,
            };
            let Some(right) = pop_sample() else {
                pending_left = Some(left);
                return None;
            };
            Some([left, right])
        };

        let mut underrun = false;
        if self.primed && self.exhausted {
            if available_frames >= CLOCK_REPRIME_FRAMES {
                if let Some(frame) = next_frame() {
                    self.current = frame;
                    self.position = 0.0;
                    self.tail_left = 0;
                    if let Some(next) = next_frame() {
                        self.next = next;
                        self.exhausted = false;
                    } else {
                        self.next = frame;
                        self.last_output = frame;
                        self.exhausted = true;
                    }
                }
            }
        }
        if !self.primed {
            if available_frames >= CLOCK_REPRIME_FRAMES {
                if let Some(current) = next_frame() {
                    self.current = current;
                    self.position = 0.0;
                    if let Some(next) = next_frame() {
                        self.next = next;
                        self.exhausted = false;
                    } else {
                        self.next = current;
                        self.last_output = current;
                        self.exhausted = true;
                    }
                    self.primed = true;
                } else {
                    underrun = true;
                }
            } else {
                underrun = true;
            }
        }

        let mut written = 0;
        while !underrun && written < frames {
            if self.exhausted {
                if self.tail_left == 0 {
                    self.tail_left = CLOCK_TAIL_FRAMES;
                }
                let gain = self.tail_left as f32 / CLOCK_TAIL_FRAMES as f32;
                output[written * 2] = self.last_output[0] * gain;
                output[written * 2 + 1] = self.last_output[1] * gain;
                written += 1;
                self.tail_left -= 1;
                if self.tail_left == 0 {
                    underrun = true;
                }
                continue;
            }
            let t = self.position as f32;
            let left = self.current[0] + (self.next[0] - self.current[0]) * t;
            let right = self.current[1] + (self.next[1] - self.current[1]) * t;
            output[written * 2] = left;
            output[written * 2 + 1] = right;
            self.last_output = [left, right];
            written += 1;
            self.position += self.ratio;
            while self.position >= 1.0 {
                self.position -= 1.0;
                self.current = self.next;
                if let Some(next) = next_frame() {
                    self.next = next;
                } else {
                    self.next = self.current;
                    self.position = 0.0;
                    self.exhausted = true;
                    break;
                }
            }
        }

        drop(next_frame);
        drop(pop_sample);
        chunk.commit(consumed);
        self.pending_left = pending_left;
        if underrun {
            self.underruns += 1;
            self.reset_interpolation();
            output[written * 2..].fill(0.0);
            return written;
        } else if output.len() % 2 == 1 {
            output[output.len() - 1] = 0.0;
        }
        written
    }

    pub fn take_underruns(&mut self) -> u64 {
        std::mem::take(&mut self.underruns)
    }

    pub fn take_drops(&mut self) -> u64 {
        std::mem::take(&mut self.drops)
    }

    pub fn queued_frames(&self) -> usize {
        (self.consumer.slots() + usize::from(self.pending_left.is_some())) / 2
    }

    pub fn reset(&mut self) {
        while self.consumer.pop().is_ok() {}
        self.pending_left = None;
        self.ratio = 1.0;
        self.reset_interpolation();
    }

    fn reset_interpolation(&mut self) {
        self.position = 0.0;
        self.current = [0.0; 2];
        self.next = [0.0; 2];
        self.last_output = [0.0; 2];
        self.primed = false;
        self.exhausted = false;
        self.tail_left = 0;
    }
}

/// Pids to manage, in candidate order, one entry per pid.
pub fn capture_plan(
    candidates: &[CaptureCandidate],
    pins: &[Pin],
    route_unassigned: bool,
) -> Vec<(u32, usize)> {
    let mut chosen: Vec<(u32, usize)> = Vec::new();
    let mut seen = HashSet::new();
    for candidate in candidates {
        let Some(channel) = channel_for(&candidate.match_key, pins, route_unassigned) else {
            continue;
        };
        if !(candidate.playing || keel_engine::is_chat_app(&candidate.match_key)) {
            continue;
        }
        if seen.insert(candidate.pid) {
            chosen.push((candidate.pid, channel));
        }
    }
    chosen
}

pub fn capture_roots(chosen: &[(u32, usize)], parents: &HashMap<u32, u32>) -> Vec<(u32, usize)> {
    let selected: HashSet<u32> = chosen.iter().map(|(pid, _)| *pid).collect();
    chosen
        .iter()
        .copied()
        .filter(|(pid, _)| capture_root_for(*pid, &selected, parents) == *pid)
        .collect()
}

pub fn capture_root_for(pid: u32, selected: &HashSet<u32>, parents: &HashMap<u32, u32>) -> u32 {
    let mut current = pid;
    let mut seen = HashSet::new();
    while seen.insert(current) {
        let Some(parent) = parents.get(&current).copied() else {
            break;
        };
        if parent == 0 || !selected.contains(&parent) {
            break;
        }
        current = parent;
    }
    current
}

pub fn process_tree_members(root: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
    let mut members = vec![root];
    let mut changed = true;
    while changed {
        changed = false;
        for (pid, parent) in parents {
            if *parent != 0 && members.contains(parent) && !members.contains(pid) {
                members.push(*pid);
                changed = true;
            }
        }
    }
    members.sort_unstable();
    members
}

pub fn push_pending(pending: &mut VecDeque<f32>, incoming: &[f32], producer: &mut Producer<f32>) {
    pending.extend(
        incoming
            .iter()
            .map(|s| if s.is_finite() { *s } else { 0.0 }),
    );
    let ready = (producer.slots() & !1).min(pending.len() & !1);
    let written = {
        let (pushed, _) = producer.push_partial_slice(&pending.make_contiguous()[..ready]);
        pushed.len()
    };
    pending.drain(..written);
    trim_pending(pending);
}

fn trim_pending(pending: &mut VecDeque<f32>) {
    const CAP: usize = 4_800;
    if pending.len() > CAP {
        let drop = ((pending.len() - CAP + 1) / 2) * 2;
        pending.drain(..drop);
    }
}

/// An endpoint the person is not listening to. Programs can render here so the
/// headset does not also play their untreated copy. Process loopback still
/// hears them, because that capture follows the process, not the endpoint.
pub fn suggest_silent_sink<'a>(names: &'a [(&'a str, &'a str)], avoid: &[&str]) -> Option<&'a str> {
    let mut best: Option<(&str, i32)> = None;
    for (id, name) in names {
        if avoid.iter().any(|skip| *skip == *id) {
            continue;
        }
        let score = silent_sink_score(name);
        if score <= 0 {
            continue;
        }
        if best.map(|(_, current)| score > current).unwrap_or(true) {
            best = Some((*id, score));
        }
    }
    best.map(|(id, _)| id)
}

fn silent_sink_score(name: &str) -> i32 {
    let name = name.to_ascii_lowercase();
    if name.contains("virtual audio device")
        || name.contains("game")
        || name.contains("voice")
        || name.contains("earphone")
        || name.contains("headphone")
        || name.contains("microphone")
        || name.contains("mic)")
    {
        return -1;
    }
    if name.contains("streaming speakers") {
        return 80;
    }
    if name.contains("hdmi") || name.contains("display") || name.contains("monitor") {
        return 70;
    }
    if name.contains("high definition audio") || name.contains("nvidia") {
        return 60;
    }
    // A normal speaker or DAC stays available for a channel output, not as the
    // automatic silent sink.
    0
}

/// The per-app API wants the endpoint id inside a fixed device path.
pub fn wrap_render_device_id(mmdevice_id: &str) -> String {
    format!(r"\\?\SWD#MMDEVAPI#{mmdevice_id}#{RENDER_INTERFACE_GUID}")
}

/// A device the user installed, which can hide the untreated copy of a program.
///
/// Run-key / autostart name written by the current program.
pub const LOGIN_NAME_CURRENT: &str = "Sidewinder";

/// Older installs wrote this name. It is removed whenever startup is reconciled.
pub const LOGIN_NAME_LEGACY: &str = "Keel";

/// What the login entry currently says, before we touch it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoginEntries {
    pub current: Option<String>,
    pub legacy: Option<String>,
}

/// How to make the login entry and the checkbox tell the same story.
///
/// The saved checkbox follows what is already registered. An empty registry
/// is not filled in, and a registered entry is not deleted, just because the
/// settings file disagrees. The legacy name is always removed. If it was the
/// only entry, the current executable is registered so login does not stop
/// launching the program. An entry that already launches this same executable
/// without `--background` is rewritten so login does not open a window that
/// quitting would close.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginReconcile {
    pub enabled: bool,
    pub remove_legacy: bool,
    /// Command line to write under [`LOGIN_NAME_CURRENT`], when the legacy
    /// name was the only reason startup was on.
    pub install_current: Option<String>,
}

pub fn reconcile_login(entries: &LoginEntries, current_exe: &str) -> LoginReconcile {
    let enabled = entries
        .current
        .as_ref()
        .is_some_and(|value| !value.trim().is_empty())
        || entries
            .legacy
            .as_ref()
            .is_some_and(|value| !value.trim().is_empty());
    let bare = entries
        .current
        .as_ref()
        .is_none_or(|value| value.trim().is_empty());
    let legacy_only = bare
        && entries
            .legacy
            .as_ref()
            .is_some_and(|value| !value.trim().is_empty());
    let refresh_background = entries
        .current
        .as_ref()
        .is_some_and(|value| launches_this_exe(value, current_exe) && !value.contains("--background"));
    let install_current = if legacy_only || refresh_background {
        Some(login_launch_command(current_exe))
    } else {
        None
    };
    LoginReconcile {
        enabled,
        remove_legacy: entries
            .legacy
            .as_ref()
            .is_some_and(|value| !value.trim().is_empty()),
        install_current,
    }
}

/// A Run-key command. Paths with spaces are quoted so Windows can launch them.
pub fn quote_login_command(exe: &str) -> String {
    let exe = exe.trim().trim_matches('"');
    if exe.contains(' ') || exe.contains('\t') {
        format!("\"{exe}\"")
    } else {
        exe.to_string()
    }
}

/// Login starts the program without a window. A later launch brings that
/// window forward. The program keeps running if the hidden window is closed.
pub fn login_launch_command(exe: &str) -> String {
    format!("{} --background", quote_login_command(exe))
}

fn launches_this_exe(command: &str, exe: &str) -> bool {
    let command = command.trim().trim_matches('"').trim_end_matches(" --background").trim().trim_matches('"');
    let exe = exe.trim().trim_matches('"');
    command == exe
}

pub const SIDEWINDER_CHANNELS: [&str; 4] = [
    "Sidewinder Game",
    "Sidewinder Chat",
    "Sidewinder Media",
    "Sidewinder Aux",
];

pub const SIDEWINDER_MICROPHONE: &str = "Sidewinder Microphone";

/// Playback device for one of our channels, if `name` is one.
pub fn sidewinder_channel(name: &str) -> Option<usize> {
    let lower = name.to_ascii_lowercase();
    if !lower.contains("sidewinder") {
        return None;
    }
    SIDEWINDER_CHANNELS
        .iter()
        .position(|label| lower.contains(&label.to_ascii_lowercase()))
}

/// Capture or playback side of our virtual microphone.
pub fn is_sidewinder_microphone(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains(&SIDEWINDER_MICROPHONE.to_ascii_lowercase())
}

pub fn is_sidewinder_device(name: &str) -> bool {
    sidewinder_channel(name).is_some() || is_sidewinder_microphone(name)
}

/// Shared-memory layout a future virtual-microphone driver reads.
/// The app publishes the cleaned microphone here. Nothing in user mode can
/// turn this into a device Discord can select.
pub const VIRTUAL_MIC_MAGIC: u32 = 0x5357_5641;
pub const VIRTUAL_MIC_VERSION: u32 = 1;
pub const VIRTUAL_MIC_CAPACITY: usize = 48_000 * 2;

pub fn virtual_mic_map_bytes() -> usize {
    16 + VIRTUAL_MIC_CAPACITY * 4
}

/// Append interleaved f32 samples to the ring. Returns the new write index.
pub fn publish_virtual_mic(bytes: &mut [u8], write_sample: u32, interleaved: &[f32]) -> u32 {
    if bytes.len() < virtual_mic_map_bytes() {
        return write_sample;
    }
    bytes[0..4].copy_from_slice(&VIRTUAL_MIC_MAGIC.to_le_bytes());
    bytes[4..8].copy_from_slice(&VIRTUAL_MIC_VERSION.to_le_bytes());
    bytes[12..16].copy_from_slice(&(VIRTUAL_MIC_CAPACITY as u32).to_le_bytes());
    let mut cursor = write_sample as usize % VIRTUAL_MIC_CAPACITY;
    let samples = &mut bytes[16..];
    for sample in interleaved {
        let start = cursor * 4;
        samples[start..start + 4].copy_from_slice(&sample.to_le_bytes());
        cursor = (cursor + 1) % VIRTUAL_MIC_CAPACITY;
    }
    let next = cursor as u32;
    bytes[8..12].copy_from_slice(&next.to_le_bytes());
    next
}

/// Two seconds of stereo microphone audio for the test button.
pub const MIC_TEST_SAMPLES: usize = 48_000 * 2 * 2;

/// Records the processed microphone, then plays that clip into the headphones.
///
/// The audio thread is the only one that touches `samples`, and only while
/// `state` is recording or playing. The window only reads `state` and flips it
/// with `arm` or `replay`. No lock.
pub struct MicTest {
    state: AtomicU8,
    pos: AtomicU32,
    filled: AtomicBool,
    samples: UnsafeCell<Box<[f32]>>,
}

unsafe impl Sync for MicTest {}

impl MicTest {
    pub const IDLE: u8 = 0;
    pub const RECORDING: u8 = 1;
    pub const PLAYING: u8 = 2;

    pub fn new() -> Self {
        Self {
            state: AtomicU8::new(Self::IDLE),
            pos: AtomicU32::new(0),
            filled: AtomicBool::new(false),
            samples: UnsafeCell::new(vec![0.0; MIC_TEST_SAMPLES].into_boxed_slice()),
        }
    }

    pub fn state(&self) -> u8 {
        self.state.load(Ordering::Relaxed)
    }

    /// Start a new recording. Playback of the previous clip stops.
    pub fn arm(&self) {
        self.pos.store(0, Ordering::Relaxed);
        self.filled.store(false, Ordering::Relaxed);
        self.state.store(Self::RECORDING, Ordering::Release);
    }

    /// Play the last clip again. Does nothing until a recording has finished.
    pub fn replay(&self) {
        if !self.filled.load(Ordering::Acquire) {
            return;
        }
        self.pos.store(0, Ordering::Relaxed);
        self.state.store(Self::PLAYING, Ordering::Release);
    }

    /// Mix one block. `mic` is the processed microphone. Playback is added only
    /// to `headphones`, never back into the microphone.
    pub fn service(&self, mic: &[f32], headphones: &mut [f32]) {
        let state = self.state.load(Ordering::Acquire);
        if state == Self::RECORDING {
            let pos = self.pos.load(Ordering::Relaxed) as usize;
            let buf = unsafe { &mut *self.samples.get() };
            let room = buf.len().saturating_sub(pos);
            let n = mic.len().min(room);
            buf[pos..pos + n].copy_from_slice(&mic[..n]);
            let next = pos + n;
            self.pos.store(next as u32, Ordering::Relaxed);
            if next >= buf.len() {
                self.filled.store(true, Ordering::Release);
                self.pos.store(0, Ordering::Relaxed);
                self.state.store(Self::PLAYING, Ordering::Release);
            }
        } else if state == Self::PLAYING {
            let pos = self.pos.load(Ordering::Relaxed) as usize;
            let buf = unsafe { &*self.samples.get() };
            let room = buf.len().saturating_sub(pos);
            let n = headphones.len().min(room);
            for i in 0..n {
                let sample = headphones[i] + buf[pos + i] * 0.8;
                headphones[i] = sample.clamp(-1.0, 1.0);
            }
            let next = pos + n;
            self.pos.store(next as u32, Ordering::Relaxed);
            if next >= buf.len() {
                self.state.store(Self::IDLE, Ordering::Release);
            }
        }
    }
}

/// Playback side of the standard VB-CABLE, the device the cleaned microphone
/// is written to. Recording apps then select CABLE Output.
///
/// VB-CABLE A+B, C+D, and other VB-Audio products are not this cable.
pub fn is_standard_vb_cable_playback(name: &str) -> bool {
    vb_cable_playback_rank(name) > 0
}

/// Higher is a better playback endpoint when Windows lists more than one.
/// Zero means this is not the standard cable's playback side.
pub fn vb_cable_playback_rank(name: &str) -> i32 {
    let lower = name.to_ascii_lowercase();
    if !lower.contains("vb-audio virtual cable") || !lower.contains("cable input") {
        return 0;
    }
    const SKIP: &[&str] = &[
        "cable-a", "cable-b", "cable-c", "cable-d", "cable a", "cable b", "cable c", "cable d",
        "hifi", "voicemeeter",
    ];
    if SKIP.iter().any(|hint| lower.contains(hint)) {
        return 0;
    }
    if lower.contains("line") {
        1
    } else {
        2
    }
}

/// Id of the standard VB-CABLE playback device to use when the person has not
/// chosen one. `devices` is `(id, friendly name)`.
pub fn preferred_vb_cable_playback(devices: &[(&str, &str)]) -> Option<String> {
    devices
        .iter()
        .filter_map(|(id, name)| {
            let rank = vb_cable_playback_rank(name);
            (rank > 0).then_some((rank, *id))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id.to_string())
}

/// Other apps follow the "hide each app's own playback" switch.
/// A chat app is not muted here: muting it before the capture is known to be
/// audible silences the app, because the session mute can also silence the
/// loopback.
pub fn suppress_raw_playback(is_chat: bool, silence_apps: bool) -> bool {
    let _ = is_chat;
    silence_apps
}

/// Play the captured mix only after the raw playback is actually muted.
/// Otherwise the person would hear the app twice.
pub fn play_captured_mix(is_chat: bool, silence_apps: bool, raw_muted: bool) -> bool {
    suppress_raw_playback(is_chat, silence_apps) && raw_muted
}

/// A playback device a person can actually hear. Cables and streaming
/// endpoints are not this: sending a game there leaves the headphones silent.
pub fn is_listening_playback(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("cable input")
        || lower.contains("cable in")
        || lower.contains("vb-audio virtual cable")
        || lower.contains("streaming speakers")
        || lower.contains("streaming microphone")
    {
        return false;
    }
    if is_standard_vb_cable_playback(name) {
        return false;
    }
    !lower.trim().is_empty()
}

/// Capture level that counts as "we are receiving this app".
pub const CAPTURE_AUDIBLE: f32 = 0.01;
/// Session meter level that counts as "the app is still producing audio".
pub const SESSION_AUDIBLE: f32 = 0.02;

/// How a managed app is heard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListenState {
    /// Muting the session silenced the capture. Leave the app's own playback on.
    pub gave_up: bool,
    /// Mute the session and play our copy.
    pub replaying: bool,
}

impl ListenState {
    pub const DIRECT: Self = Self {
        gave_up: false,
        replaying: false,
    };
}

/// Decide whether to mute an app and play our copy of it.
///
/// `replay_settled` is true only after a replay has had time to deliver
/// samples. A capture that is still silent then, while the app's own meter is
/// moving, means the mute ate the loopback.
pub fn next_listen(
    state: ListenState,
    managing: bool,
    capture_audible: bool,
    session_audible: bool,
    replay_settled: bool,
) -> ListenState {
    if !managing {
        return ListenState::DIRECT;
    }
    if state.gave_up {
        return ListenState {
            gave_up: true,
            replaying: false,
        };
    }
    if state.replaying {
        if capture_audible {
            return state;
        }
        if session_audible && replay_settled {
            return ListenState {
                gave_up: true,
                replaying: false,
            };
        }
        return state;
    }
    if capture_audible {
        ListenState {
            gave_up: false,
            replaying: true,
        }
    } else {
        ListenState::DIRECT
    }
}

/// This only recognises names. It does not download or bundle anything.
pub fn looks_like_user_cable(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "vb-audio",
        "vb-cable",
        "cable output",
        "cable input",
        "virtual audio cable",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_config::RouteTarget;
    use rtrb::RingBuffer;

    fn pin(key: &str, target: RouteTarget) -> Pin {
        Pin {
            match_key: key.into(),
            label: key.into(),
            target,
            leave_device: true,
            mic_cleaner: "app".into(),
        }
    }

    #[test]
    fn unassigned_programs_follow_the_switch() {
        assert_eq!(channel_for("game.exe", &[], true), Some(0));
        assert_eq!(channel_for("game.exe", &[], false), None);
    }

    #[test]
    fn a_direct_pin_is_not_captured() {
        let pins = vec![pin("music.exe", RouteTarget::Direct)];
        assert_eq!(channel_for("music.exe", &pins, true), None);
    }

    #[test]
    fn a_chat_pin_wins_over_the_default() {
        let pins = vec![pin("talk.exe", RouteTarget::Chat)];
        assert_eq!(channel_for("TALK.EXE", &pins, true), Some(1));
    }

    #[test]
    fn device_ids_are_wrapped_for_the_per_app_api() {
        let wrapped = wrap_render_device_id("{0.0.1.00000000}.{abc}");
        assert!(wrapped.starts_with(r"\\?\SWD#MMDEVAPI#"));
        assert!(wrapped.contains("{0.0.1.00000000}.{abc}"));
        assert!(wrapped.ends_with(RENDER_INTERFACE_GUID));
    }

    #[test]
    fn cable_names_are_recognised_without_matching_ordinary_headsets() {
        assert!(looks_like_user_cable(
            "CABLE Input (VB-Audio Virtual Cable)"
        ));
        assert!(!looks_like_user_cable("Speakers (USB AUDIO DAC)"));
        assert!(!looks_like_user_cable("Streaming Speakers"));
        assert!(!looks_like_user_cable("Something Virtual Audio Device"));
        assert!(!looks_like_user_cable("Headphones (Realtek)"));
        assert_eq!(
            sidewinder_channel("Speakers (Sidewinder Game)"),
            Some(0)
        );
        assert_eq!(sidewinder_channel("Sidewinder Chat"), Some(1));
        assert!(is_sidewinder_microphone(
            "Microphone (Sidewinder Microphone)"
        ));
        assert!(sidewinder_channel("Microphone (Streaming Microphone)").is_none());
        assert!(!is_sidewinder_microphone("Streaming Microphone"));
        assert!(is_standard_vb_cable_playback(
            "CABLE Input (VB-Audio Virtual Cable)"
        ));
        assert!(!is_standard_vb_cable_playback(
            "CABLE Output (VB-Audio Virtual Cable)"
        ));
        assert!(!is_standard_vb_cable_playback(
            "CABLE-A Input (VB-Audio Cable A)"
        ));
        assert!(!is_standard_vb_cable_playback(
            "CABLE Input (VB-Audio Cable A)"
        ));
        assert!(!is_standard_vb_cable_playback(
            "CABLE-C Input (VB-Audio Cable C)"
        ));
        assert!(!is_standard_vb_cable_playback(
            "Hi-Fi Cable Input (VB-Audio Hi-Fi Cable)"
        ));
        assert!(is_listening_playback("Headphones (A50 Game)"));
        assert!(!is_listening_playback("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(!is_listening_playback("CABLE In 16ch (VB-Audio Virtual Cable)"));
        assert!(!is_listening_playback("Speakers (Streaming Speakers)"));
        let devices = [
            ("line", "Line (CABLE Input (VB-Audio Virtual Cable))"),
            ("main", "CABLE Input (VB-Audio Virtual Cable)"),
            ("ab", "CABLE-A Input (VB-Audio Cable A)"),
        ];
        assert_eq!(
            preferred_vb_cable_playback(&devices).as_deref(),
            Some("main")
        );
        assert!(!play_captured_mix(true, false, true));
        assert!(!play_captured_mix(false, false, true));
        assert!(play_captured_mix(false, true, true));
        assert!(!suppress_raw_playback(true, false));
        assert!(suppress_raw_playback(false, true));
        let direct = ListenState::DIRECT;
        assert_eq!(
            next_listen(direct, true, false, true, false),
            direct,
            "a loud app with a silent capture stays unmuted"
        );
        let replay = next_listen(direct, true, true, true, false);
        assert!(replay.replaying && !replay.gave_up);
        assert_eq!(
            next_listen(replay, true, false, true, false),
            replay,
            "a fresh mute is given time to deliver samples"
        );
        let gave_up = next_listen(replay, true, false, true, true);
        assert!(gave_up.gave_up && !gave_up.replaying);
        assert_eq!(
            next_listen(gave_up, true, true, true, true),
            gave_up,
            "once muting silences the capture, do not mute again"
        );
        assert_eq!(
            next_listen(replay, true, false, false, true),
            replay,
            "a pause is not treated as a failed mute"
        );
        let mut map = vec![0u8; virtual_mic_map_bytes()];
        let next = publish_virtual_mic(&mut map, 0, &[0.5, -0.25]);
        assert_eq!(next, 2);
        assert_eq!(u32::from_le_bytes(map[0..4].try_into().unwrap()), VIRTUAL_MIC_MAGIC);
        assert_eq!(u32::from_le_bytes(map[8..12].try_into().unwrap()), 2);
    }

    #[test]
    fn a_monitor_or_streaming_endpoint_can_be_the_silent_sink() {
        let devices = [
            ("game", "Headphones (Game)"),
            ("voice", "Headset Earphone (Voice)"),
            ("dac", "Speakers (USB AUDIO DAC)"),
            ("hdmi", "4 - Panel (AMD High Definition Audio Device)"),
            ("stream", "Speakers (Streaming Speakers)"),
            ("suite", "Mix (Virtual Audio Device)"),
        ];
        assert_eq!(suggest_silent_sink(&devices, &["game"]), Some("stream"));
        let no_stream = [devices[0], devices[1], devices[2], devices[3], devices[5]];
        assert_eq!(suggest_silent_sink(&no_stream, &[]), Some("hdmi"));
    }

    #[test]
    fn the_policy_method_slot_skips_the_runtime_preamble() {
        assert_eq!(3 + 3 + 19, POLICY_SET_SLOT);
    }

    #[test]
    fn a_call_app_is_captured_before_it_opens_a_session() {
        let candidates = vec![
            CaptureCandidate {
                pid: 5,
                match_key: "discord.exe".into(),
                playing: false,
            },
            CaptureCandidate {
                pid: 9,
                match_key: "game.exe".into(),
                playing: false,
            },
            CaptureCandidate {
                pid: 9,
                match_key: "game.exe".into(),
                playing: true,
            },
        ];
        let plan = capture_plan(&candidates, &[], true);
        assert_eq!(plan, vec![(5, 1), (9, 0)]);
    }

    #[test]
    fn overlapping_process_trees_use_one_capture_root() {
        let chosen = vec![(11, 1), (12, 1), (10, 1), (20, 2), (21, 2)];
        let parents = HashMap::from([(11, 10), (12, 10), (21, 20)]);
        let roots = capture_roots(&chosen, &parents);
        assert_eq!(roots, vec![(10, 1), (20, 2)]);
        assert_eq!(process_tree_members(10, &parents), vec![10, 11, 12]);
    }

    #[test]
    fn clock_buffer_keeps_stereo_frames_aligned() {
        let (mut producer, consumer) = RingBuffer::new(4_096);
        for _ in 0..2_048 {
            producer.push(0.25).unwrap();
            producer.push(-0.5).unwrap();
        }
        let mut clock = ClockBuffer::new(consumer, true);
        let mut output = vec![9.0; 512];
        assert_eq!(clock.read(&mut output), 256);
        assert!(output
            .chunks_exact(2)
            .all(|frame| { (frame[0] - 0.25).abs() < 1.0e-6 && (frame[1] + 0.5).abs() < 1.0e-6 }));
    }

    fn prime(producer: &mut Producer<f32>, left: f32, right: f32) {
        for _ in 0..CLOCK_REPRIME_FRAMES {
            producer.push(left).unwrap();
            producer.push(right).unwrap();
        }
    }

    #[test]
    fn clock_buffer_fades_the_last_frame_before_zero_filling_an_underrun() {
        let (mut producer, consumer) = RingBuffer::new(CLOCK_REPRIME_FRAMES * 2 + 8);
        prime(&mut producer, 0.5, 0.25);
        let mut clock = ClockBuffer::new(consumer, true);
        let mut output = vec![9.0; (CLOCK_REPRIME_FRAMES + CLOCK_TAIL_FRAMES as usize + 4) * 2];
        let written = clock.read(&mut output);
        assert!(written > 0);
        // first frame is the valid sample
        assert!((output[0] - 0.5).abs() < 1e-6);
        assert!((output[1] - 0.25).abs() < 1e-6);
        // after written frames, remainder should be zero
        assert!(output[written * 2..].iter().all(|s| *s == 0.0));
        assert_eq!(clock.take_underruns(), 1);
    }

    #[test]
    fn clock_buffer_resets_interpolation_after_an_underrun() {
        let (mut producer, consumer) = RingBuffer::new(CLOCK_REPRIME_FRAMES * 2 + 8);
        prime(&mut producer, 0.5, 0.25);
        let mut clock = ClockBuffer::new(consumer, true);
        let mut output = vec![9.0; (CLOCK_REPRIME_FRAMES + CLOCK_TAIL_FRAMES as usize + 2) * 2];
        let written = clock.read(&mut output);
        assert!(written > 0);
        assert_eq!(clock.take_underruns(), 1);

        // A new program has to fill the reprime window before it is heard.
        prime(&mut producer, 0.75, -0.5);
        let mut output = [9.0; 2];
        assert_eq!(clock.read(&mut output), 1);
        assert_eq!(output, [0.75, -0.5]);
    }

    #[test]
    fn clock_buffer_continues_cleanly_across_a_callback_boundary() {
        let (mut producer, consumer) = RingBuffer::new(CLOCK_REPRIME_FRAMES * 2 + 8);
        prime(&mut producer, 1.0, 2.0);
        let mut clock = ClockBuffer::new(consumer, false);
        let mut first = [9.0; 2];
        assert_eq!(clock.read(&mut first), 1);
        assert_eq!(first, [1.0, 2.0]);

        // The next callback picks up the next frame without a gap or a repeat.
        let mut output = [9.0; 8];
        assert_eq!(clock.read(&mut output), 4);
        assert_eq!(output, [1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0]);
    }

    #[test]
    fn clock_buffer_carries_an_unpaired_sample_without_splitting_stereo() {
        let (mut producer, consumer) = RingBuffer::new(CLOCK_REPRIME_FRAMES * 2 + 64);
        for _ in 0..CLOCK_REPRIME_FRAMES {
            producer.push(0.0).unwrap();
            producer.push(0.0).unwrap();
        }
        for sample in [1.0, 2.0, 3.0] {
            producer.push(sample).unwrap();
        }
        let mut clock = ClockBuffer::new(consumer, false);
        // Drain past the prime and the fade so only the odd sample is left.
        let mut output = vec![9.0; (CLOCK_REPRIME_FRAMES + CLOCK_TAIL_FRAMES as usize + 8) * 2];
        let written = clock.read(&mut output);
        assert!(written >= CLOCK_REPRIME_FRAMES);

        // The held sample pairs with the next left channel, never with itself.
        producer.push(4.0).unwrap();
        for _ in 0..CLOCK_REPRIME_FRAMES {
            producer.push(5.0).unwrap();
            producer.push(6.0).unwrap();
        }
        let mut output = [9.0; 2];
        assert_eq!(clock.read(&mut output), 1);
        assert_eq!(output, [3.0, 4.0]);
    }

    #[test]
    fn clock_buffer_reset_discards_queued_audio_and_tail_state() {
        let (mut producer, consumer) = RingBuffer::new(CLOCK_REPRIME_FRAMES * 2 + 16);
        prime(&mut producer, 0.5, 0.25);
        let mut clock = ClockBuffer::new(consumer, true);
        let mut output = [9.0; 2];
        assert_eq!(clock.read(&mut output), 1);
        assert_eq!(output, [0.5, 0.25]);

        producer.push(0.75).unwrap();
        producer.push(-0.5).unwrap();
        clock.reset();
        let mut output = [9.0; 4];
        assert_eq!(clock.read(&mut output), 0);
        assert_eq!(output, [0.0; 4]);

        // The discarded frames must not appear once the buffer is primed again.
        prime(&mut producer, 0.125, -0.25);
        let mut output = [9.0; 2];
        assert_eq!(clock.read(&mut output), 1);
        assert_eq!(output, [0.125, -0.25]);
    }

    #[test]
    fn clock_buffer_recovers_from_high_water_by_dropping_old_frames() {
        let total = CLOCK_HIGH_WATER_FRAMES + 32;
        let (mut producer, consumer) = RingBuffer::new(total * 2);
        for frame in 0..total {
            producer.push(frame as f32).unwrap();
            producer.push(frame as f32).unwrap();
        }
        let mut clock = ClockBuffer::new(consumer, true);
        let mut output = [9.0; 2];
        assert_eq!(clock.read(&mut output), 1);
        assert_eq!(output, [(total - CLOCK_TARGET_FRAMES) as f32; 2]);
    }

    #[test]
    fn clock_buffer_drift_correction_is_directional_and_bounded() {
        let (mut producer, consumer) = RingBuffer::new(16_384);
        for _ in 0..(CLOCK_TARGET_FRAMES + 128) {
            producer.push(0.0).unwrap();
            producer.push(0.0).unwrap();
        }
        let mut clock = ClockBuffer::new(consumer, true);
        let mut output = [0.0; 2];
        assert_eq!(clock.read(&mut output), 1);
        assert!(clock.ratio > 1.0);
        assert!(clock.ratio <= 1.0 + CLOCK_MAX_DRIFT);

        let (mut producer, consumer) = RingBuffer::new(CLOCK_REPRIME_FRAMES * 2 + 8);
        prime(&mut producer, 0.0, 0.0);
        let mut clock = ClockBuffer::new(consumer, true);
        let mut output = [0.0; 2];
        assert_eq!(clock.read(&mut output), 1);
        assert!(clock.ratio < 1.0);
        assert!(clock.ratio >= 1.0 - CLOCK_MAX_DRIFT);
    }

    #[test]
    fn push_pending_keeps_stereo_aligned_when_only_odd_slots_are_free() {
        let (mut producer, mut consumer) = RingBuffer::new(7);
        let mut pending = VecDeque::new();
        let burst = [0.25f32, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];
        push_pending(&mut pending, &burst, &mut producer);
        assert_eq!(consumer.slots(), 6);
        assert_eq!(pending.len(), 2);
        for expected in &burst[..6] {
            assert_eq!(consumer.pop(), Ok(*expected));
        }

        push_pending(&mut pending, &[], &mut producer);
        assert!(pending.is_empty());
        for expected in &burst[6..] {
            assert_eq!(consumer.pop(), Ok(*expected));
        }
    }

    #[test]
    fn push_pending_preserves_order_across_pending_and_incoming() {
        let (mut producer, mut consumer) = RingBuffer::new(8);
        producer.push(8.0).unwrap();
        producer.push(9.0).unwrap();
        let mut pending = VecDeque::from([0.0, 1.0, 2.0, 3.0]);
        push_pending(&mut pending, &[4.0, 5.0, 6.0, 7.0], &mut producer);
        assert_eq!(pending, VecDeque::from([6.0, 7.0]));
        for expected in [8.0, 9.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0] {
            assert_eq!(consumer.pop(), Ok(expected));
        }

        push_pending(&mut pending, &[], &mut producer);
        assert!(pending.is_empty());
        assert_eq!(consumer.pop(), Ok(6.0));
        assert_eq!(consumer.pop(), Ok(7.0));
    }

    #[test]
    fn push_pending_caps_backlog_on_stereo_boundaries() {
        let (mut producer, _consumer) = RingBuffer::new(2);
        producer.push(99.0).unwrap();
        producer.push(100.0).unwrap();
        let mut pending: VecDeque<f32> = (0..4_803).map(|sample| sample as f32).collect();
        push_pending(&mut pending, &[], &mut producer);
        assert_eq!(pending.len(), 4_799);
        assert_eq!(pending.front(), Some(&4.0));
        assert_eq!(pending.back(), Some(&4_802.0));
    }

    #[test]
    fn login_checkbox_follows_a_registered_entry_and_drops_the_old_name() {
        let exe = r"C:\Users\someone\AppData\Local\Programs\Sidewinder\Sidewinder.exe";
        let none = reconcile_login(&LoginEntries::default(), exe);
        assert!(!none.enabled);
        assert!(!none.remove_legacy);
        assert!(none.install_current.is_none());

        let current_only = reconcile_login(
            &LoginEntries {
                current: Some(exe.into()),
                legacy: None,
            },
            exe,
        );
        assert!(current_only.enabled);
        assert!(!current_only.remove_legacy);
        assert_eq!(
            current_only.install_current.as_deref(),
            Some(format!("{exe} --background").as_str())
        );
        let already = reconcile_login(
            &LoginEntries {
                current: Some(format!("{exe} --background")),
                legacy: None,
            },
            exe,
        );
        assert!(already.install_current.is_none());

        let legacy_only = reconcile_login(
            &LoginEntries {
                current: None,
                legacy: Some(
                    r"C:\pinokio\api\sidewinder-syndicate-sound-system\app\Sidewinder.exe".into(),
                ),
            },
            exe,
        );
        assert!(legacy_only.enabled);
        assert!(legacy_only.remove_legacy);
        assert_eq!(
            legacy_only.install_current.as_deref(),
            Some(format!("{exe} --background").as_str())
        );

        let both = reconcile_login(
            &LoginEntries {
                current: Some(exe.into()),
                legacy: Some("old".into()),
            },
            r"C:\somewhere\else.exe",
        );
        assert!(both.enabled);
        assert!(both.remove_legacy);
        assert!(both.install_current.is_none());
    }

    #[test]
    fn mic_test_records_then_plays_into_the_headphones_only() {
        let test = MicTest::new();
        assert_eq!(test.state(), MicTest::IDLE);
        test.replay();
        assert_eq!(test.state(), MicTest::IDLE);
        test.arm();
        assert_eq!(test.state(), MicTest::RECORDING);
        let chunk = vec![0.25f32; 256];
        let mut phones = vec![0.1f32; 256];
        let mut fed = 0usize;
        while test.state() == MicTest::RECORDING {
            let before = phones[0];
            test.service(&chunk, &mut phones);
            assert_eq!(phones[0], before, "recording must not play into the headphones");
            fed += chunk.len();
            assert!(fed < MIC_TEST_SAMPLES + chunk.len());
        }
        assert_eq!(test.state(), MicTest::PLAYING);
        phones.fill(0.0);
        test.service(&chunk, &mut phones);
        assert!((phones[0] - 0.2).abs() < 1.0e-5, "playback level {}", phones[0]);
    }

    #[test]
    fn login_command_quotes_a_path_with_spaces() {
        assert_eq!(
            quote_login_command(r"C:\Program Files\Sidewinder\Sidewinder.exe"),
            r#""C:\Program Files\Sidewinder\Sidewinder.exe""#
        );
        assert_eq!(
            quote_login_command(r"C:\Users\someone\Sidewinder.exe"),
            r"C:\Users\someone\Sidewinder.exe"
        );
    }
}
