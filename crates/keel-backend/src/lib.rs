// Copyright (C) 2026 Keel contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! How Keel talks to the operating system.
//!
//! The mixer itself lives in `keel-engine` and does not know about sound
//! cards. This crate is the only place that does.
//!
//! On Linux, Keel asks PipeWire (through the PulseAudio compatibility service
//! that ships with it) for virtual devices, then records each one, runs the
//! mixer, and plays the result to the headphones.
//!
//! On Windows, Keel does not ship a driver. It captures each program with the
//! per-process loopback API, runs the same mixer, and plays the result to the
//! real headset. A virtual microphone or a guaranteed single copy of the
//! sound still needs an endpoint, which a normal program cannot create.
//! `docs/WINDOWS-AUDIO.md` is the full account.

mod model;
mod winplan;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod unsupported;
#[cfg(target_os = "windows")]
mod windows;

pub use model::{AudioDevice, HostOptions, Snapshot};
pub use winplan::{
    is_sidewinder_device, is_sidewinder_microphone, is_standard_vb_cable_playback,
    looks_like_user_cable, preferred_vb_cable_playback, sidewinder_channel, suggest_silent_sink,
    vb_cable_playback_rank, MicTest,
};

#[cfg(target_os = "linux")]
pub use linux::{reconcile_login_startup, set_start_on_login, Session};
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub use unsupported::{reconcile_login_startup, set_start_on_login, Session};
#[cfg(target_os = "windows")]
pub use windows::{emergency_release, reconcile_login_startup, set_start_on_login, Session};
