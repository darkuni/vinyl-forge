//! Audio import for compressed formats.
//!
//! `Open WAV...` can take more than WAV: this decodes FLAC, MP3, OGG/Vorbis,
//! AAC/M4A and AIFF into an `AudioBuffer` via symphonia (pure Rust, already
//! linked for exactly this). WAV still goes through the dedicated hound reader.

use crate::audio::AudioBuffer;
use anyhow::{anyhow, Result};
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// File extensions the open dialog should offer.
pub const IMPORT_EXTENSIONS: &[&str] =
    &["wav", "flac", "mp3", "ogg", "oga", "m4a", "aac", "aiff", "aif"];

/// Read any supported audio file into an `AudioBuffer`. WAV uses the hound
/// reader; everything else is decoded with symphonia.
pub fn read_audio(path: impl AsRef<Path>) -> Result<AudioBuffer> {
    let path = path.as_ref();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "wav" {
        crate::wav::read(path)
    } else {
        decode(path, &ext)
    }
}

fn decode(path: &Path, ext: &str) -> Result<AudioBuffer> {
    let file = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if !ext.is_empty() {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?;
    let mut format = probed.format;

    // First decodable audio track.
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| anyhow!("no decodable audio track"))?;
    let track_id = track.id;
    // True frame count from the stream header, when known. Some encoders pad
    // the final block with silence; we truncate to this so a decoded file is
    // exactly as long as its source, not rounded up to a block boundary.
    let n_frames = track.codec_params.n_frames;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;

    let mut interleaved: Vec<f32> = Vec::new();
    let mut channels = 0usize;
    let mut sample_rate = 0u32;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            // End of stream (or a reset) - stop reading.
            Err(symphonia::core::errors::Error::IoError(_)) => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                if channels == 0 {
                    channels = spec.channels.count();
                    sample_rate = spec.rate;
                }
                let mut sb = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
                sb.copy_interleaved_ref(decoded);
                interleaved.extend_from_slice(sb.samples());
            }
            // Decode errors on a single packet are non-fatal - skip it.
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(e) => return Err(e.into()),
        }
    }

    if channels == 0 || sample_rate == 0 {
        return Err(anyhow!("decoded no audio from {}", path.display()));
    }
    // Trim any encoder block-padding to the true length.
    if let Some(frames) = n_frames {
        let want = frames as usize * channels;
        if interleaved.len() > want {
            interleaved.truncate(want);
        }
    }
    AudioBuffer::from_interleaved(&interleaved, channels, sample_rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_flac_we_wrote() {
        // Encode a known buffer to FLAC via our exporter, then decode it back
        // and confirm channels / rate / length survive the round trip.
        let dir = std::env::temp_dir();
        let path = dir.join("vf_import_test.flac");
        let samples: Vec<f32> = (0..4410)
            .map(|i| 0.3 * (i as f32 * 0.05).sin())
            .collect();
        let buf = AudioBuffer::from_planar(vec![samples.clone(), samples], 44_100).unwrap();
        crate::export::export_flac(&path, &buf, &crate::export::TrackMeta::default()).unwrap();

        let back = read_audio(&path).unwrap();
        assert_eq!(back.channel_count(), 2);
        assert_eq!(back.sample_rate, 44_100);
        // FLAC is lossless but we encoded at 24-bit, so length is exact and
        // values are very close.
        assert_eq!(back.frame_count(), 4410);
        assert!((back.channel(0)[100] - buf.channel(0)[100]).abs() < 1e-3);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn wav_routes_through_hound() {
        let dir = std::env::temp_dir();
        let path = dir.join("vf_import_test.wav");
        let buf = AudioBuffer::from_planar(vec![vec![0.0, 0.5, -0.5]], 48_000).unwrap();
        crate::wav::write(&path, &buf, crate::wav::WavDepth::Int16).unwrap();
        let back = read_audio(&path).unwrap();
        assert_eq!(back.sample_rate, 48_000);
        assert_eq!(back.frame_count(), 3);
        let _ = std::fs::remove_file(&path);
    }
}



