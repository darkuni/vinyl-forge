//! Audio playback for monitoring in the Cleanup tab.
//!
//! Opens the default output device at its native format and streams an
//! `AudioBuffer` through it. The source is resampled (linear - fine for
//! monitoring; exports use the original rate untouched) to the device rate
//! once up front, and mapped to the device's channel count. A shared atomic
//! cursor lets the UI show progress and know when playback finishes.
//!
//! Only compiled with the `capture` feature (shares cpal with recording).

use crate::audio::AudioBuffer;
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

/// A playing (or finished) sound. Drop it to stop and free the device.
pub struct Player {
    _stream: cpal::Stream,
    cursor: Arc<AtomicUsize>, // frame index into the interleaved data
    frames: usize,
    done: Arc<AtomicBool>,
}

impl Player {
    /// Start playing `buf` on the default output device.
    pub fn play(buf: &AudioBuffer) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no default output device"))?;
        let supported = device.default_output_config()?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let out_rate = config.sample_rate.0;
        let out_ch = config.channels as usize;

        // Resample each channel to the device rate, then interleave to the
        // device channel count.
        let resampled = resample_planar(buf, out_rate);
        let src_ch = resampled.len();
        let src_frames = resampled.first().map_or(0, |c| c.len());
        let mut interleaved = Vec::with_capacity(src_frames * out_ch);
        for f in 0..src_frames {
            for dc in 0..out_ch {
                // Map device channel -> source channel (duplicate mono, etc).
                let sc = dc.min(src_ch - 1);
                interleaved.push(resampled[sc][f]);
            }
        }
        let data = Arc::new(interleaved);
        let frames = src_frames;

        let cursor = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let err_fn = |e| eprintln!("playback stream error: {e}");

        let stream = {
            let data = data.clone();
            let cursor = cursor.clone();
            let done = done.clone();
            // Fill `out` (interleaved, out_ch) from `data` starting at cursor.
            let fill = move |out_len: usize| -> (Vec<f32>, bool) {
                let start = cursor.load(Ordering::Relaxed) * out_ch;
                let avail = data.len().saturating_sub(start);
                let n = out_len.min(avail);
                let mut v = vec![0.0f32; out_len];
                v[..n].copy_from_slice(&data[start..start + n]);
                cursor.fetch_add(n / out_ch, Ordering::Relaxed);
                let finished = n < out_len;
                (v, finished)
            };

            match sample_format {
                SampleFormat::F32 => device.build_output_stream(
                    &config,
                    move |out: &mut [f32], _| {
                        let (v, finished) = fill(out.len());
                        out.copy_from_slice(&v);
                        if finished {
                            done.store(true, Ordering::Relaxed);
                        }
                    },
                    err_fn,
                    None,
                )?,
                SampleFormat::I16 => device.build_output_stream(
                    &config,
                    move |out: &mut [i16], _| {
                        let (v, finished) = fill(out.len());
                        for (o, s) in out.iter_mut().zip(v) {
                            *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                        if finished {
                            done.store(true, Ordering::Relaxed);
                        }
                    },
                    err_fn,
                    None,
                )?,
                SampleFormat::U16 => device.build_output_stream(
                    &config,
                    move |out: &mut [u16], _| {
                        let (v, finished) = fill(out.len());
                        for (o, s) in out.iter_mut().zip(v) {
                            *o = ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0) as u16;
                        }
                        if finished {
                            done.store(true, Ordering::Relaxed);
                        }
                    },
                    err_fn,
                    None,
                )?,
                other => return Err(anyhow!("unsupported output format: {other:?}")),
            }
        };
        stream.play()?;

        Ok(Self { _stream: stream, cursor, frames, done })
    }

    pub fn is_finished(&self) -> bool {
        self.done.load(Ordering::Relaxed)
    }

    /// Playback progress in 0..1.
    pub fn progress(&self) -> f32 {
        if self.frames == 0 {
            return 0.0;
        }
        (self.cursor.load(Ordering::Relaxed) as f32 / self.frames as f32).clamp(0.0, 1.0)
    }
}

/// Linear-resample every channel of `buf` to `dst_rate`. Returns planar data.
fn resample_planar(buf: &AudioBuffer, dst_rate: u32) -> Vec<Vec<f32>> {
    let src_rate = buf.sample_rate;
    if src_rate == dst_rate {
        return buf.channels().to_vec();
    }
    let ratio = dst_rate as f64 / src_rate as f64;
    let src_frames = buf.frame_count();
    let dst_frames = (src_frames as f64 * ratio).round() as usize;
    let mut out = Vec::with_capacity(buf.channel_count());
    for ch in buf.channels() {
        let mut v = Vec::with_capacity(dst_frames);
        for i in 0..dst_frames {
            let src_pos = i as f64 / ratio;
            let i0 = src_pos.floor() as usize;
            let frac = (src_pos - i0 as f64) as f32;
            let a = ch.get(i0).copied().unwrap_or(0.0);
            let b = ch.get(i0 + 1).copied().unwrap_or(a);
            v.push(a + (b - a) * frac);
        }
        out.push(v);
    }
    out
}

/// Live input monitoring: plays captured audio through the default output
/// device while recording, so you can hear the source. Fed from the recorder's
/// poll loop; resamples the input to the output device's rate and maps channel
/// count. There is inherent latency (input -> PC -> output), so it's for
/// hearing that signal is getting through, not for performing to.
pub struct Monitor {
    _stream: cpal::Stream,
    ring: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<f32>>>,
    out_rate: u32,
    out_ch: usize,
    max_samples: usize,
    // linear-resample carry state
    carry: f64,
    prev: Vec<f32>, // last input frame per input channel
}

impl Monitor {
    /// Open the default output device and start an (initially silent) stream.
    pub fn start() -> Result<Self> {
        use std::collections::VecDeque;
        use std::sync::{Arc, Mutex};
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no default output device for monitoring"))?;
        let supported = device.default_output_config()?;
        let fmt = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let out_rate = config.sample_rate.0;
        let out_ch = config.channels as usize;

        let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
        let err_fn = |e| eprintln!("monitor stream error: {e}");

        let build_ring = ring.clone();
        let stream = match fmt {
            SampleFormat::F32 => device.build_output_stream(
                &config,
                move |out: &mut [f32], _| {
                    let mut r = build_ring.lock().unwrap();
                    for s in out.iter_mut() {
                        *s = r.pop_front().unwrap_or(0.0);
                    }
                },
                err_fn,
                None,
            )?,
            SampleFormat::I16 => device.build_output_stream(
                &config,
                move |out: &mut [i16], _| {
                    let mut r = build_ring.lock().unwrap();
                    for s in out.iter_mut() {
                        *s = (r.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                err_fn,
                None,
            )?,
            SampleFormat::U16 => device.build_output_stream(
                &config,
                move |out: &mut [u16], _| {
                    let mut r = build_ring.lock().unwrap();
                    for s in out.iter_mut() {
                        let v = r.pop_front().unwrap_or(0.0).clamp(-1.0, 1.0);
                        *s = ((v * 0.5 + 0.5) * 65535.0) as u16;
                    }
                },
                err_fn,
                None,
            )?,
            other => return Err(anyhow!("unsupported monitor output format: {other:?}")),
        };
        stream.play()?;

        // Cap the ring at ~250 ms so latency stays bounded if feeding outpaces
        // draining.
        let max_samples = (out_rate as usize * out_ch) / 4;
        Ok(Self { _stream: stream, ring, out_rate, out_ch, max_samples, carry: 0.0, prev: Vec::new() })
    }

    /// Feed a block of freshly captured interleaved input samples. Resamples to
    /// the output rate, maps to the output channel count, and queues it.
    pub fn feed(&mut self, interleaved: &[f32], in_ch: usize, in_rate: u32) {
        if in_ch == 0 || interleaved.is_empty() {
            return;
        }
        let frames = interleaved.len() / in_ch;
        if frames == 0 {
            return;
        }
        // Deinterleave to planar input.
        let mut planar = vec![Vec::with_capacity(frames); in_ch];
        for f in 0..frames {
            for c in 0..in_ch {
                planar[c].push(interleaved[f * in_ch + c]);
            }
        }
        if self.prev.len() != in_ch {
            self.prev = vec![0.0; in_ch];
            // Align the first output sample to the first input sample.
            self.carry = 0.0;
            for c in 0..in_ch {
                self.prev[c] = planar[c][0];
            }
        }

        let step = in_rate as f64 / self.out_rate as f64; // input frames per output frame
        let l = frames as isize;
        let mut out = Vec::new();
        let mut pos = self.carry;
        // Generate output frames while we can interpolate within this block.
        while (pos.floor() as isize) < l - 1 {
            let i = pos.floor() as isize;
            let frac = (pos - i as f64) as f32;
            for dc in 0..self.out_ch {
                let sc = dc.min(in_ch - 1);
                let s_i = if i < 0 { self.prev[sc] } else { planar[sc][i as usize] };
                let s_i1 = if i + 1 < 0 { self.prev[sc] } else { planar[sc][(i + 1) as usize] };
                out.push(s_i + (s_i1 - s_i) * frac);
            }
            pos += step;
        }
        // Carry fractional position into the next block; remember last frame.
        self.carry = pos - frames as f64;
        for c in 0..in_ch {
            self.prev[c] = planar[c][frames - 1];
        }

        // Queue, trimming the front if we exceed the latency cap.
        if let Ok(mut r) = self.ring.lock() {
            r.extend(out);
            while r.len() > self.max_samples {
                r.pop_front();
            }
        }
    }
}
