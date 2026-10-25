//! Core audio types.
//!
//! Everything in VinylForge moves audio around as `AudioBuffer`: 32-bit
//! float samples, stored planar (one `Vec<f32>` per channel) so DSP can
//! work a channel at a time without deinterleaving on every pass. Vinyl is
//! two channels in practice, but nothing here assumes that.

use anyhow::{bail, Result};

/// A block of PCM audio held in memory as planar f32, one vec per channel.
///
/// Sample values are nominally in [-1.0, 1.0]; DSP may transiently exceed
/// that and we clamp only at the point of writing to an integer format.
#[derive(Clone, Debug)]
pub struct AudioBuffer {
    /// One sample vector per channel. All channels share the same length.
    channels: Vec<Vec<f32>>,
    /// Sample rate in Hz (e.g. 44_100, 48_000, 96_000).
    pub sample_rate: u32,
}

impl AudioBuffer {
    /// An empty buffer with the given channel count and sample rate.
    pub fn new(channel_count: usize, sample_rate: u32) -> Self {
        assert!(channel_count >= 1, "need at least one channel");
        Self {
            channels: vec![Vec::new(); channel_count],
            sample_rate,
        }
    }

    /// Build from already-planar data. All channel vecs must be equal length.
    pub fn from_planar(channels: Vec<Vec<f32>>, sample_rate: u32) -> Result<Self> {
        if channels.is_empty() {
            bail!("audio buffer needs at least one channel");
        }
        let len = channels[0].len();
        if channels.iter().any(|c| c.len() != len) {
            bail!("all channels must have the same number of samples");
        }
        Ok(Self { channels, sample_rate })
    }

    /// Build from interleaved samples (the layout cpal and WAV hand us).
    pub fn from_interleaved(interleaved: &[f32], channel_count: usize, sample_rate: u32) -> Result<Self> {
        if channel_count == 0 {
            bail!("channel_count must be >= 1");
        }
        if interleaved.len() % channel_count != 0 {
            bail!("interleaved length {} not divisible by {} channels", interleaved.len(), channel_count);
        }
        let frames = interleaved.len() / channel_count;
        let mut channels = vec![Vec::with_capacity(frames); channel_count];
        for frame in interleaved.chunks_exact(channel_count) {
            for (ch, &s) in frame.iter().enumerate() {
                channels[ch].push(s);
            }
        }
        Ok(Self { channels, sample_rate })
    }

    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Number of sample frames (per-channel length).
    pub fn frame_count(&self) -> usize {
        self.channels.first().map_or(0, |c| c.len())
    }

    /// Length in seconds.
    pub fn duration_secs(&self) -> f64 {
        self.frame_count() as f64 / self.sample_rate as f64
    }

    /// Immutable view of one channel's samples.
    pub fn channel(&self, index: usize) -> &[f32] {
        &self.channels[index]
    }

    /// Mutable view of one channel's samples (for in-place DSP).
    pub fn channel_mut(&mut self, index: usize) -> &mut [f32] {
        &mut self.channels[index]
    }

    pub fn channels(&self) -> &[Vec<f32>] {
        &self.channels
    }

    /// Append an interleaved block (used while recording).
    pub fn push_interleaved(&mut self, interleaved: &[f32]) {
        let n = self.channels.len();
        for (i, &s) in interleaved.iter().enumerate() {
            self.channels[i % n].push(s);
        }
    }

    /// Re-interleave for playback / integer encoding.
    pub fn to_interleaved(&self) -> Vec<f32> {
        let frames = self.frame_count();
        let n = self.channels.len();
        let mut out = Vec::with_capacity(frames * n);
        for f in 0..frames {
            for ch in &self.channels {
                out.push(ch[f]);
            }
        }
        out
    }

    /// Peak absolute sample across all channels in a frame range. Used by the
    /// level meter and the clip scanner. `end` is exclusive and clamped.
    pub fn peak(&self, start: usize, end: usize) -> f32 {
        let end = end.min(self.frame_count());
        let mut peak = 0.0f32;
        for ch in &self.channels {
            for &s in &ch[start..end] {
                let a = s.abs();
                if a > peak {
                    peak = a;
                }
            }
        }
        peak
    }

    /// RMS over a frame range, averaged across channels. For level display.
    pub fn rms(&self, start: usize, end: usize) -> f32 {
        let end = end.min(self.frame_count());
        if end <= start {
            return 0.0;
        }
        let frames = (end - start) as f32;
        let mut sum = 0.0f64;
        for ch in &self.channels {
            for &s in &ch[start..end] {
                sum += (s as f64) * (s as f64);
            }
        }
        let denom = frames * self.channels.len() as f32;
        ((sum as f32) / denom).sqrt()
    }
}

/// Convert a linear amplitude (0..1) to dBFS. Floors at -120 dB so a silent
/// buffer doesn't report negative infinity to the meter.
pub fn lin_to_db(amp: f32) -> f32 {
    if amp <= 1e-6 {
        -120.0
    } else {
        20.0 * amp.log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaved_roundtrip() {
        let inter = vec![0.1, -0.1, 0.2, -0.2, 0.3, -0.3]; // 3 frames, 2 ch
        let buf = AudioBuffer::from_interleaved(&inter, 2, 44_100).unwrap();
        assert_eq!(buf.channel_count(), 2);
        assert_eq!(buf.frame_count(), 3);
        assert_eq!(buf.channel(0), &[0.1, 0.2, 0.3]);
        assert_eq!(buf.channel(1), &[-0.1, -0.2, -0.3]);
        assert_eq!(buf.to_interleaved(), inter);
    }

    #[test]
    fn rejects_ragged_planar() {
        let r = AudioBuffer::from_planar(vec![vec![0.0, 1.0], vec![0.0]], 44_100);
        assert!(r.is_err());
    }

    #[test]
    fn peak_and_duration() {
        let buf = AudioBuffer::from_planar(vec![vec![0.0, 0.5, -0.9, 0.2]], 4).unwrap();
        assert_eq!(buf.peak(0, 4), 0.9);
        assert_eq!(buf.duration_secs(), 1.0);
    }

    #[test]
    fn db_floor() {
        assert_eq!(lin_to_db(0.0), -120.0);
        assert!((lin_to_db(1.0)).abs() < 1e-4);
    }
}
