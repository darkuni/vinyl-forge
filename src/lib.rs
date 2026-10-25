//! VinylForge - a vinyl/tape archival suite.
//!
//! Module map:
//!   audio   - core PCM buffer type and level helpers
//!   wav     - WAV read/write
//!   engine  - the non-destructive edit model + render pipeline (the spine)
//!   dsp     - filters (biquads) and the hiss/declick DSP
//!   capture - live recording via cpal/WASAPI          [feature = "capture"]
//!   ui      - the egui desktop front end               [feature = "gui"]
//!
//! The core (audio/wav/engine/dsp) is pure Rust and builds on any platform,
//! so it can be tested without audio or display libraries.

pub mod acoustid;
pub mod audio;
pub mod coverart;
pub mod db;
pub mod declick;
pub mod decrackle;
pub mod dsp;
pub mod engine;
pub mod export;
pub mod fingerprint;
pub mod import;
pub mod musicbrainz;
pub mod tracks;
pub mod wav;

#[cfg(feature = "capture")]
pub mod capture;

#[cfg(feature = "capture")]
pub mod playback;

#[cfg(feature = "gui")]
pub mod ui;
