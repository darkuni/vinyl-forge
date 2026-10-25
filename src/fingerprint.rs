//! Acoustic fingerprinting for song identification (Chromaprint / AcoustID).
//!
//! Generates the same fingerprint format AcoustID expects (algorithm TEST2,
//! compressed and base64url-encoded), so a snippet of captured audio can be
//! identified by sound - no typing the artist/album. Pure Rust via
//! rusty-chromaprint, so the single-exe promise holds.

use crate::audio::AudioBuffer;
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rusty_chromaprint::{Configuration, FingerprintCompressor, Fingerprinter};

/// Fingerprint up to `max_secs` of a buffer (from the start). Returns the
/// AcoustID submission string and the fingerprinted duration in whole seconds.
pub fn acoustid_fingerprint(buf: &AudioBuffer, max_secs: f32) -> Result<(String, u32)> {
    let config = Configuration::preset_test2();
    let mut fp = Fingerprinter::new(&config);
    fp.start(buf.sample_rate, buf.channel_count() as u32)
        .map_err(|e| anyhow!("fingerprinter start failed: {e:?}"))?;

    // Interleave to i16, limited to the requested span.
    let max_frames = (max_secs * buf.sample_rate as f32) as usize;
    let frames = buf.frame_count().min(max_frames);
    let chans = buf.channels();
    let mut inter: Vec<i16> = Vec::with_capacity(frames * chans.len());
    for f in 0..frames {
        for c in chans {
            inter.push((c[f].clamp(-1.0, 1.0) * 32767.0) as i16);
        }
    }
    fp.consume(&inter);
    fp.finish();

    let raw = fp.fingerprint();
    if raw.is_empty() {
        return Err(anyhow!("fingerprint came out empty (clip too short?)"));
    }
    let compressed = FingerprintCompressor::from(&config).compress(raw);
    let encoded = URL_SAFE_NO_PAD.encode(&compressed);
    // AcoustID wants the FULL recording duration (it uses it to match), even
    // when only a portion was fingerprinted - mirror fpcalc's behaviour.
    let dur = buf.duration_secs().round() as u32;
    Ok((encoded, dur))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn fingerprints_a_clip() {
        let sr = 44_100u32;
        // ~15 s of a couple of tones - enough for a fingerprint.
        let samples: Vec<f32> = (0..sr as usize * 15)
            .map(|i| {
                let t = i as f32 / sr as f32;
                0.3 * (2.0 * PI * 440.0 * t).sin() + 0.2 * (2.0 * PI * 660.0 * t).sin()
            })
            .collect();
        let buf = AudioBuffer::from_planar(vec![samples.clone(), samples], sr).unwrap();
        let (fp, dur) = acoustid_fingerprint(&buf, 120.0).unwrap();
        assert!(!fp.is_empty(), "empty fingerprint");
        assert!(dur >= 14 && dur <= 16, "duration {dur}");
        // base64url: no '+', '/', or '=' padding.
        assert!(!fp.contains('+') && !fp.contains('/') && !fp.contains('='));
    }
}

/// Raw (uncompressed) fingerprint for debugging/comparison with fpcalc -raw.
pub fn raw_fingerprint(buf: &AudioBuffer, max_secs: f32) -> anyhow::Result<Vec<u32>> {
    let config = Configuration::preset_test2();
    let mut fp = Fingerprinter::new(&config);
    fp.start(buf.sample_rate, buf.channel_count() as u32)
        .map_err(|e| anyhow!("start: {e:?}"))?;
    let max_frames = (max_secs * buf.sample_rate as f32) as usize;
    let frames = buf.frame_count().min(max_frames);
    let chans = buf.channels();
    let mut inter: Vec<i16> = Vec::with_capacity(frames * chans.len());
    for f in 0..frames {
        for c in chans {
            inter.push((c[f].clamp(-1.0, 1.0) * 32767.0) as i16);
        }
    }
    fp.consume(&inter);
    fp.finish();
    Ok(fp.fingerprint().to_vec())
}
