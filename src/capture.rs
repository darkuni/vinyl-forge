//! Audio capture from a USB interface / turntable via cpal.
//!
//! On Windows cpal uses WASAPI (shared mode), which is exactly right for a
//! USB ADC that enumerates as a normal recording device. The recorder runs
//! the device callback on cpal's real-time thread and pushes samples over a
//! lock-free channel to the main thread, which accumulates them and watches
//! the level for needle-lift auto-stop.
//!
//! Only compiled when the `capture` feature is on.

use crate::audio::{lin_to_db, AudioBuffer};
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use crossbeam_channel::{bounded, Receiver};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// A recording device exposed to the UI for selection.
#[derive(Clone, Debug)]
pub struct InputDevice {
    pub name: String,
    pub default_sample_rate: u32,
    pub max_channels: u16,
}

/// List available input (recording) devices.
pub fn list_input_devices() -> Result<Vec<InputDevice>> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    for dev in host.input_devices()? {
        let name = dev.name().unwrap_or_else(|_| "<unknown>".into());
        if let Ok(cfg) = dev.default_input_config() {
            out.push(InputDevice {
                name,
                default_sample_rate: cfg.sample_rate().0,
                max_channels: cfg.channels(),
            });
        }
    }
    Ok(out)
}

/// Settings for one recording pass.
#[derive(Clone, Debug)]
pub struct RecordConfig {
    /// Device name as returned by `list_input_devices`; None = system default.
    pub device_name: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    /// Auto-stop when the signal stays below this dBFS for `silence_secs`.
    /// `None` disables auto-stop (record until the user hits stop).
    pub needle_lift_db: Option<f32>,
    pub silence_secs: f32,
    /// Play captured audio through the default output while recording.
    pub monitor: bool,
}

impl Default for RecordConfig {
    fn default() -> Self {
        Self {
            device_name: None,
            sample_rate: 48_000,
            channels: 2,
            needle_lift_db: Some(-60.0),
            silence_secs: 4.0,
            monitor: false,
        }
    }
}

/// A live recording session. Poll `drain()` to pull captured audio and the
/// current peak level; call `stop()` (or let auto-stop fire) to finish.
pub struct Recorder {
    _stream: cpal::Stream,
    rx: Receiver<Vec<f32>>,
    buffer: AudioBuffer,
    cfg: RecordConfig,
    silent_frames: usize,
    stopped: Arc<AtomicBool>,
    last_peak_db: f32,
    monitor: Option<crate::playback::Monitor>,
}

impl Recorder {
    /// Open the device and start capturing immediately.
    pub fn start(cfg: RecordConfig) -> Result<Self> {
        let host = cpal::default_host();
        let device = match &cfg.device_name {
            Some(name) => host
                .input_devices()?
                .find(|d| d.name().map(|n| &n == name).unwrap_or(false))
                .ok_or_else(|| anyhow!("input device '{name}' not found"))?,
            None => host
                .default_input_device()
                .ok_or_else(|| anyhow!("no default input device"))?,
        };

        // Shared-mode WASAPI rejects any StreamConfig that isn't a format the
        // device actually offers. So instead of forcing one, we build an
        // ordered list of candidate formats the device claims to support and
        // open the first one that actually works. The default config is tried
        // first (it's the device's preferred format); then every format from
        // supported_input_configs(), at a sane rate and at its max. Whatever
        // the turntable interface runs at - 44.1k or 48k, mono or stereo,
        // 16-bit or float - one of these opens it. A device that fails every
        // candidate (like a keyboard's phantom mic) genuinely can't capture.
        let mut candidates: Vec<cpal::SupportedStreamConfig> = Vec::new();
        if let Ok(def) = device.default_input_config() {
            candidates.push(def);
        }
        if let Ok(ranges) = device.supported_input_configs() {
            for range in ranges {
                let min = range.min_sample_rate();
                let max = range.max_sample_rate();
                // Prefer 48k, then 44.1k, if they fall in range; else the max.
                for pref in [cpal::SampleRate(48_000), cpal::SampleRate(44_100)] {
                    if pref >= min && pref <= max {
                        candidates.push(range.clone().with_sample_rate(pref));
                    }
                }
                candidates.push(range.with_max_sample_rate());
            }
        }
        if candidates.is_empty() {
            return Err(anyhow!("device offers no input formats"));
        }

        let (tx, rx) = bounded::<Vec<f32>>(256);
        let stopped = Arc::new(AtomicBool::new(false));

        // Try each candidate until one opens and starts.
        let mut opened: Option<(cpal::Stream, u32, u16)> = None;
        let mut last_err = String::new();
        for cand in &candidates {
            match open_stream(&device, cand, tx.clone()) {
                Ok(stream) => match stream.play() {
                    Ok(()) => {
                        opened = Some((stream, cand.sample_rate().0, cand.channels()));
                        break;
                    }
                    Err(e) => last_err = format!("play: {e}"),
                },
                Err(e) => last_err = format!("open: {e}"),
            }
        }
        let (stream, sample_rate, channels) = opened.ok_or_else(|| {
            anyhow!("could not open any supported format for this device ({last_err})")
        })?;

        // Record the format we actually opened, so the UI and WAV writer use
        // the real rate/channels rather than what was requested.
        let mut cfg = cfg;
        cfg.sample_rate = sample_rate;
        cfg.channels = channels;

        let monitor = if cfg.monitor {
            match crate::playback::Monitor::start() {
                Ok(m) => Some(m),
                Err(e) => {
                    eprintln!("monitor unavailable: {e}");
                    None
                }
            }
        } else {
            None
        };

        Ok(Self {
            _stream: stream,
            rx,
            buffer: AudioBuffer::new(channels as usize, sample_rate),
            cfg,
            silent_frames: 0,
            stopped,
            last_peak_db: -120.0,
            monitor,
        })
    }

    /// Pull everything captured since the last call into the buffer. Returns
    /// the current peak level in dBFS for the meter, and whether auto-stop
    /// has fired (needle lifted). Call this on a UI timer (e.g. 30 Hz).
    pub fn poll(&mut self) -> (f32, bool) {
        let silence_limit =
            (self.cfg.silence_secs * self.cfg.sample_rate as f32) as usize;

        while let Ok(block) = self.rx.try_recv() {
            // Feed the live monitor (if on) before anything else.
            if let Some(m) = self.monitor.as_mut() {
                m.feed(&block, self.cfg.channels as usize, self.cfg.sample_rate);
            }

            let before = self.buffer.frame_count();
            self.buffer.push_interleaved(&block);
            let after = self.buffer.frame_count();

            let peak = self.buffer.peak(before, after);
            self.last_peak_db = lin_to_db(peak);

            if let Some(thresh) = self.cfg.needle_lift_db {
                if self.last_peak_db < thresh {
                    self.silent_frames += after - before;
                } else {
                    self.silent_frames = 0;
                }
            }
        }

        let auto_stop = self
            .cfg
            .needle_lift_db
            .is_some()
            && self.silent_frames >= silence_limit
            && self.buffer.frame_count() > silence_limit; // ignore leading silence
        (self.last_peak_db, auto_stop)
    }

    pub fn current_level_db(&self) -> f32 {
        self.last_peak_db
    }

    pub fn frames_captured(&self) -> usize {
        self.buffer.frame_count()
    }

    /// Stop capturing and take ownership of the recorded audio.
    pub fn finish(mut self) -> AudioBuffer {
        self.stopped.store(true, Ordering::SeqCst);
        // Drain any last blocks sitting in the channel.
        while let Ok(block) = self.rx.try_recv() {
            self.buffer.push_interleaved(&block);
        }
        self.buffer
    }
}

/// Try to build (but not start) an input stream for one candidate format,
/// converting the device's native sample type to f32 in the callback. Returns
/// an error if the device refuses this particular format, so the caller can
/// move on to the next candidate.
fn open_stream(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    tx: crossbeam_channel::Sender<Vec<f32>>,
) -> Result<cpal::Stream> {
    let config: cpal::StreamConfig = supported.clone().into();
    let err_fn = |e| eprintln!("capture stream error: {e}");
    let stream = match supported.sample_format() {
        SampleFormat::F32 => device.build_input_stream(
            &config,
            move |d: &[f32], _| {
                let _ = tx.try_send(d.to_vec());
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_input_stream(
            &config,
            move |d: &[i16], _| {
                let v: Vec<f32> = d.iter().map(|&s| s as f32 / 32768.0).collect();
                let _ = tx.try_send(v);
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_input_stream(
            &config,
            move |d: &[u16], _| {
                let v: Vec<f32> = d.iter().map(|&s| s as f32 / 32768.0 - 1.0).collect();
                let _ = tx.try_send(v);
            },
            err_fn,
            None,
        )?,
        other => return Err(anyhow!("unsupported sample format: {other:?}")),
    };
    Ok(stream)
}
