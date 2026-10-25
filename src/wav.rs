//! WAV read/write via `hound`.
//!
//! Recordings are captured and stored as WAV (or later FLAC) at the chosen
//! bit depth. We always work internally in f32; this module converts to and
//! from the on-disk integer/float representation.

use crate::audio::AudioBuffer;
use anyhow::{bail, Result};
use std::path::Path;

/// Bit depth / sample format for writing. 16-bit for CD-equivalent, 24-bit
/// for archival headroom, 32-bit float for lossless intermediate copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavDepth {
    Int16,
    Int24,
    Float32,
}

impl WavDepth {
    fn spec(self, channels: u16, sample_rate: u32) -> hound::WavSpec {
        match self {
            WavDepth::Int16 => hound::WavSpec {
                channels,
                sample_rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
            WavDepth::Int24 => hound::WavSpec {
                channels,
                sample_rate,
                bits_per_sample: 24,
                sample_format: hound::SampleFormat::Int,
            },
            WavDepth::Float32 => hound::WavSpec {
                channels,
                sample_rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        }
    }
}

/// Read a WAV file into an `AudioBuffer`, converting any supported depth to f32.
pub fn read(path: impl AsRef<Path>) -> Result<AudioBuffer> {
    let mut reader = hound::WavReader::open(path)?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    if channels == 0 {
        bail!("wav reports zero channels");
    }

    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Int => {
            // Normalise integer samples to [-1, 1) by the full-scale value for
            // the actual bit depth.
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / max))
                .collect::<Result<Vec<_>, _>>()?
        }
    };

    AudioBuffer::from_interleaved(&interleaved, channels, spec.sample_rate)
}

/// Write an `AudioBuffer` to a WAV file at the given depth.
pub fn write(path: impl AsRef<Path>, buf: &AudioBuffer, depth: WavDepth) -> Result<()> {
    let spec = depth.spec(buf.channel_count() as u16, buf.sample_rate);
    let mut writer = hound::WavWriter::create(path, spec)?;
    let frames = buf.frame_count();
    let chans = buf.channels();

    match depth {
        WavDepth::Float32 => {
            for f in 0..frames {
                for ch in chans {
                    writer.write_sample(ch[f])?;
                }
            }
        }
        WavDepth::Int16 => {
            for f in 0..frames {
                for ch in chans {
                    writer.write_sample(to_int(ch[f], 16) as i16)?;
                }
            }
        }
        WavDepth::Int24 => {
            // hound writes 24-bit from i32 values when spec says 24 bits.
            for f in 0..frames {
                for ch in chans {
                    writer.write_sample(to_int(ch[f], 24))?;
                }
            }
        }
    }
    writer.finalize()?;
    Ok(())
}

/// Clamp a float sample to [-1, 1] and scale to a signed integer of `bits`.
fn to_int(sample: f32, bits: u32) -> i32 {
    let clamped = sample.clamp(-1.0, 1.0);
    let max = ((1i64 << (bits - 1)) - 1) as f32;
    (clamped * max).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_float32() {
        let dir = std::env::temp_dir();
        let path = dir.join("vf_test_f32.wav");
        let buf = AudioBuffer::from_planar(
            vec![vec![0.0, 0.5, -0.5, 0.99], vec![0.1, -0.1, 0.2, -0.2]],
            44_100,
        )
        .unwrap();
        write(&path, &buf, WavDepth::Float32).unwrap();
        let back = read(&path).unwrap();
        assert_eq!(back.channel_count(), 2);
        assert_eq!(back.frame_count(), 4);
        assert!((back.channel(0)[3] - 0.99).abs() < 1e-6);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn roundtrip_int16_is_close() {
        let dir = std::env::temp_dir();
        let path = dir.join("vf_test_i16.wav");
        let buf = AudioBuffer::from_planar(vec![vec![0.0, 0.5, -0.5]], 44_100).unwrap();
        write(&path, &buf, WavDepth::Int16).unwrap();
        let back = read(&path).unwrap();
        // 16-bit quantisation error is tiny but nonzero.
        assert!((back.channel(0)[1] - 0.5).abs() < 1e-3);
        let _ = std::fs::remove_file(&path);
    }
}
