//! Decrackle - removal of dense surface crackle (continuous high-frequency
//! impulsive noise), as distinct from the isolated pops the declicker handles.
//!
//! Approach (the "surgical" method, chosen by ear over broadband denoising):
//! isolate the high-frequency band, find the samples that spike above their
//! LOCAL high-frequency level, and interpolate ONLY those back across their
//! good neighbours. Sustained high-end (cymbals, air, sibilance) lives in the
//! same band but isn't spiky, so it's left alone - that's what keeps the music
//! from going dull while the crackle comes out.
//!
//! Runs at render time like a filter, so it's non-destructive and re-tunable:
//! the original is never changed, only the rendered output.

use crate::dsp::Biquad;

/// Strength 1..=5. Higher removes more crackle at more risk to the high end.
/// Maps to the spike-detection threshold (lower threshold = more aggressive).
pub fn apply(chans: &mut [Vec<f32>], sample_rate: u32, strength: f32) {
    let s = strength.clamp(1.0, 5.0);
    let k = 7.0 - s; // s1..5 -> k 6..2
    let win = 256usize;
    let hf_cut = 6000.0f32;

    for chan in chans.iter_mut() {
        let n = chan.len();
        if n < 64 {
            continue;
        }

        // 1. Isolate the HF band with a 4th-order high-pass (two cascaded
        //    biquads). This is the detection signal only - we repair the
        //    full-band samples, not this.
        let mut hf: Vec<f32> = chan.clone();
        Biquad::highpass(sample_rate, hf_cut, 0.707).process_slice(&mut hf);
        Biquad::highpass(sample_rate, hf_cut, 0.707).process_slice(&mut hf);

        // 2. Flag samples whose HF magnitude towers over the local HF level.
        let mut flag = vec![false; n];
        let mut w = 0;
        while w < n {
            let we = (w + win).min(n);
            let floor = local_median_abs(&hf[w..we]).max(1e-7);
            let thresh = k * floor;
            for i in w..we {
                if hf[i].abs() > thresh {
                    flag[i] = true;
                }
            }
            w = we;
        }
        // Grow each flag by +/-1 so the whole little transient is covered.
        let grown = grow(&flag);

        // 3. Interpolate the full-band signal across each flagged run, using
        //    the nearest unflagged samples on each side.
        let mut i = 0;
        while i < n {
            if grown[i] {
                let start = i;
                let mut end = i;
                while end < n && grown[end] {
                    end += 1;
                }
                // good anchors
                let left_val = if start > 0 { chan[start - 1] } else { 0.0 };
                let right_val = if end < n { chan[end] } else { left_val };
                let span = (end - start + 1) as f32;
                for (j, idx) in (start..end).enumerate() {
                    let t = (j as f32 + 1.0) / span;
                    chan[idx] = left_val + (right_val - left_val) * t;
                }
                i = end;
            } else {
                i += 1;
            }
        }
    }
}

fn grow(flag: &[bool]) -> Vec<bool> {
    let n = flag.len();
    let mut out = vec![false; n];
    for i in 0..n {
        if flag[i] {
            out[i] = true;
            if i > 0 {
                out[i - 1] = true;
            }
            if i + 1 < n {
                out[i + 1] = true;
            }
        }
    }
    out
}

fn local_median_abs(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    let mut v: Vec<f32> = x.iter().map(|s| s.abs()).collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn removes_hf_spikes_keeps_tone() {
        let sr = 44_100u32;
        // 1 kHz tone (below the HF cut) + injected HF spikes.
        let mut x: Vec<f32> = (0..20_000)
            .map(|i| 0.4 * (2.0 * PI * 1000.0 * i as f32 / sr as f32).sin())
            .collect();
        let clean = x.clone();
        for &p in &[2000usize, 5000, 9000, 13000, 17000] {
            x[p] += 0.5; // sharp spike = broadband, lands in HF band
        }
        let mut chans = vec![x];
        apply(&mut chans, sr, 3.0);
        let out = &chans[0];
        // The 1 kHz tone should be largely preserved.
        let err: f32 = clean.iter().zip(out).map(|(a, b)| (a - b).powi(2)).sum::<f32>()
            / clean.len() as f32;
        assert!(err < 1e-3, "tone not preserved, mse={err}");
        // The spikes should be knocked down.
        for &p in &[2000usize, 5000, 9000, 13000, 17000] {
            assert!(out[p].abs() < 0.45, "spike at {p} not reduced: {}", out[p]);
        }
    }

    #[test]
    fn silence_stays_silent() {
        let mut chans = vec![vec![0.0f32; 5000]];
        apply(&mut chans, 44_100, 5.0);
        assert!(chans[0].iter().all(|&s| s.abs() < 1e-6));
    }
}
