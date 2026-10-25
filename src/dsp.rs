//! DSP primitives for the filter suite.
//!
//! Hum, rumble and EQ are second-order IIR (biquad) filters - cheap, stable,
//! and exactly what the job needs. Hiss removal is FFT spectral subtraction
//! and is scaffolded here (real implementation lands with the cleanup task).
//!
//! `apply_filter` is the single entry point the render pipeline calls.

use crate::engine::FilterSpec;
use std::f32::consts::PI;

/// A transposed-direct-form-II biquad. Coefficients are normalised so a0 = 1.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn new(b0: f32, b1: f32, b2: f32, a1: f32, a2: f32) -> Self {
        Self { b0, b1, b2, a1, a2, z1: 0.0, z2: 0.0 }
    }

    /// Second-order high-pass (rumble filter). RBJ cookbook coefficients.
    pub fn highpass(sample_rate: u32, cutoff_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * cutoff_hz / sample_rate as f32;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self::new(
            ((1.0 + cos) / 2.0) / a0,
            (-(1.0 + cos)) / a0,
            ((1.0 + cos) / 2.0) / a0,
            (-2.0 * cos) / a0,
            (1.0 - alpha) / a0,
        )
    }

    /// Narrow band-stop (notch) for mains hum and its harmonics.
    pub fn notch(sample_rate: u32, freq_hz: f32, q: f32) -> Self {
        let w0 = 2.0 * PI * freq_hz / sample_rate as f32;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self::new(1.0 / a0, (-2.0 * cos) / a0, 1.0 / a0, (-2.0 * cos) / a0, (1.0 - alpha) / a0)
    }

    /// Peaking EQ band: `gain_db` boost/cut at `freq_hz` with width `q`.
    pub fn peaking(sample_rate: u32, freq_hz: f32, gain_db: f32, q: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq_hz / sample_rate as f32;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Self::new(
            (1.0 + alpha * a) / a0,
            (-2.0 * cos) / a0,
            (1.0 - alpha * a) / a0,
            (-2.0 * cos) / a0,
            (1.0 - alpha / a) / a0,
        )
    }

    /// Process one sample through the filter, updating internal state.
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    /// Run the filter across a mutable slice in place.
    pub fn process_slice(&mut self, buf: &mut [f32]) {
        for s in buf.iter_mut() {
            *s = self.process(*s);
        }
    }
}

/// Dispatch a `FilterSpec` onto planar channels over an optional frame range.
/// Called by `engine::render` for each `Edit::Filter`.
pub fn apply_filter(
    chans: &mut [Vec<f32>],
    sample_rate: u32,
    range: Option<(usize, usize)>,
    spec: &FilterSpec,
) {
    for chan in chans.iter_mut() {
        let (start, end) = match range {
            Some((s, e)) => (s.min(chan.len()), e.min(chan.len())),
            None => (0, chan.len()),
        };
        if start >= end {
            continue;
        }
        let slice = &mut chan[start..end];
        match spec {
            FilterSpec::Rumble { cutoff_hz } => {
                // Two cascaded high-passes => 4th-order, a steeper rumble kill.
                let mut a = Biquad::highpass(sample_rate, *cutoff_hz, 0.707);
                let mut b = Biquad::highpass(sample_rate, *cutoff_hz, 0.707);
                a.process_slice(slice);
                b.process_slice(slice);
            }
            FilterSpec::Hum { mains_hz, harmonics, strength } => {
                // Notch the fundamental plus N harmonics. `strength` widens Q.
                let q = 30.0 / strength.max(0.1);
                for h in 1..=(*harmonics).max(1) {
                    let f = mains_hz * h as f32;
                    if f < sample_rate as f32 / 2.0 {
                        Biquad::notch(sample_rate, f, q).process_slice(slice);
                    }
                }
            }
            FilterSpec::EqBand { freq_hz, gain_db, q } => {
                Biquad::peaking(sample_rate, *freq_hz, *gain_db, *q).process_slice(slice);
            }
            FilterSpec::Hiss { amount } => {
                spectral_subtract(slice, *amount);
            }
        }
    }
}

/// Broadband hiss removal by STFT spectral subtraction.
///
/// This is the real thing, not an EQ cut. We take overlapping windowed frames,
/// FFT each, estimate the per-frequency noise floor from the quietest moments
/// of the recording (hiss is stationary, so the gaps between notes reveal it),
/// subtract that floor from every frame's magnitude spectrum, keep the original
/// phase, and overlap-add back to the time domain.
///
/// Two guards keep it from sounding worse than the hiss: an OVERSUBTRACTION
/// factor removes a bit more than the estimate (so residual hiss doesn't peek
/// through), and a SPECTRAL FLOOR leaves a small fraction of each bin in place,
/// which masks the "musical noise" (warbling tones) that aggressive subtraction
/// otherwise creates. `amount` (0..1) trades hiss reduction against artifacts.
fn spectral_subtract(slice: &mut [f32], amount: f32) {
    const N: usize = 2048; // frame size
    let hop = N / 4; // 75% overlap
    if slice.len() < N {
        return; // too short to analyse meaningfully
    }
    let amount = amount.clamp(0.0, 1.0);

    // Periodic Hann window (used for both analysis and synthesis -> WOLA).
    let win: Vec<f32> = (0..N)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / N as f32).cos())
        .collect();

    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let r2c = planner.plan_fft_forward(N);
    let c2r = planner.plan_fft_inverse(N);
    let bins = N / 2 + 1;

    let starts: Vec<usize> = (0..)
        .map(|k| k * hop)
        .take_while(|&s| s + N <= slice.len())
        .collect();

    let mut indata = r2c.make_input_vec();
    let mut spec = r2c.make_output_vec();

    // --- Pass 1: total energy of every frame, so we can find the quiet ones. ---
    let mut frame_energy: Vec<f32> = Vec::with_capacity(starts.len());
    for &s in &starts {
        for i in 0..N {
            indata[i] = slice[s + i] * win[i];
        }
        r2c.process(&mut indata, &mut spec).expect("fft forward");
        frame_energy.push(spec.iter().map(|c| c.norm_sqr()).sum());
    }

    // Threshold at the 10th percentile: the quietest tenth of the recording
    // (lead-in, run-out, gaps, note decays) is where hiss sits uncovered by
    // music. Kept low so steady-loud passages don't contaminate the profile.
    let mut sorted = frame_energy.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let thresh = sorted[(sorted.len() as f32 * 0.10) as usize];

    // --- Pass 2: average the magnitude spectrum over those quiet frames ->
    // the expected per-bin noise floor E[|N|], the correct thing to subtract. ---
    let mut noise = vec![0.0f32; bins];
    let mut quiet = 0usize;
    for (fi, &s) in starts.iter().enumerate() {
        if frame_energy[fi] > thresh {
            continue;
        }
        for i in 0..N {
            indata[i] = slice[s + i] * win[i];
        }
        r2c.process(&mut indata, &mut spec).expect("fft forward");
        for b in 0..bins {
            noise[b] += spec[b].norm();
        }
        quiet += 1;
    }
    if quiet == 0 {
        return; // nothing quiet enough to profile
    }
    for b in 0..bins {
        noise[b] /= quiet as f32;
    }
    let noise = smooth3(&noise); // de-spike the profile across frequency

    let over = 1.0 + 1.5 * amount; // oversubtraction: 1.0 .. 2.5
    let floor_gain = 0.10 - 0.05 * amount; // spectral floor: 0.10 .. 0.05

    // --- Pass 3: subtract and overlap-add back. ---
    let mut out = vec![0.0f32; slice.len()];
    let mut wsum = vec![0.0f32; slice.len()];
    let mut timeout = c2r.make_output_vec();
    let norm = 1.0 / N as f32; // realfft inverse is unnormalised
    for &s in &starts {
        for i in 0..N {
            indata[i] = slice[s + i] * win[i];
        }
        r2c.process(&mut indata, &mut spec).expect("fft forward");
        for b in 0..bins {
            let m = spec[b].norm();
            if m > 1e-12 {
                let reduced = (m - over * noise[b]).max(floor_gain * m);
                let g = reduced / m;
                spec[b].re *= g;
                spec[b].im *= g;
            }
        }
        // DC and Nyquist must stay purely real for the inverse transform.
        spec[0].im = 0.0;
        spec[bins - 1].im = 0.0;
        c2r.process(&mut spec, &mut timeout).expect("fft inverse");
        for i in 0..N {
            out[s + i] += timeout[i] * norm * win[i];
            wsum[s + i] += win[i] * win[i];
        }
    }
    // Normalise by the summed window energy (weighted overlap-add). Samples no
    // frame fully covered (the very edges) keep their original value.
    for i in 0..slice.len() {
        if wsum[i] > 1e-6 {
            slice[i] = out[i] / wsum[i];
        }
    }
}

/// 3-tap moving average across frequency bins (edges clamped).
fn smooth3(v: &[f32]) -> Vec<f32> {
    let n = v.len();
    (0..n)
        .map(|i| {
            let lo = i.saturating_sub(1);
            let hi = (i + 1).min(n - 1);
            (v[lo] + v[i] + v[hi]) / 3.0
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highpass_kills_dc() {
        // A constant (DC) signal should be driven toward zero by a high-pass.
        let mut buf = vec![1.0f32; 2000];
        let mut hp = Biquad::highpass(44_100, 100.0, 0.707);
        hp.process_slice(&mut buf);
        assert!(buf[1999].abs() < 0.05, "DC not removed: {}", buf[1999]);
    }

    #[test]
    fn peaking_boost_changes_signal() {
        let mut buf: Vec<f32> = (0..1000)
            .map(|i| (2.0 * PI * 1000.0 * i as f32 / 44_100.0).sin())
            .collect();
        let before = buf[500];
        Biquad::peaking(44_100, 1000.0, 12.0, 1.0).process_slice(&mut buf);
        assert!(buf[500] != before);
    }

    #[test]
    fn notch_runs_clean() {
        let mut buf = vec![0.5f32; 500];
        Biquad::notch(44_100, 60.0, 30.0).process_slice(&mut buf);
        assert!(buf.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn spectral_subtraction_reduces_hiss_keeps_tone() {
        // Build a 440 Hz tone + broadband white-ish hiss, with quiet gaps so the
        // noise floor is observable.
        let sr = 44_100.0f32;
        let len = sr as usize * 2; // 2 seconds
        // Deterministic pseudo-noise (no rand dependency).
        let mut seed = 0x1234_5678u32;
        let mut rng = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0 // -1..1
        };
        let noise: Vec<f32> = (0..len).map(|_| 0.03 * rng()).collect();
        // Realistic layout: a quiet needle-drop lead-in (pure hiss), then the
        // music (tone + hiss). The estimator should profile the lead-in.
        let lead = sr as usize / 2; // 0.5 s
        let mut sig: Vec<f32> = (0..len)
            .map(|i| {
                if i < lead {
                    noise[i]
                } else {
                    0.3 * (2.0 * PI * 440.0 * i as f32 / sr).sin() + noise[i]
                }
            })
            .collect();

        // Measure hiss in the lead-in, tone in the music.
        let gap = 4096..lead - 4096;
        let before_rms = rms(&sig[gap.clone()]);
        let orig = sig.clone();
        spectral_subtract(&mut sig, 0.8);
        let after_rms = rms(&sig[gap.clone()]);

        // Hiss in the silent gap should drop appreciably.
        assert!(
            after_rms < before_rms * 0.6,
            "hiss not reduced: {before_rms} -> {after_rms}"
        );
        // The tone region should survive (not be gutted). Compare energy in a
        // music stretch well clear of the lead-in.
        let tone_region = lead + 10_000..lead + 30_000;
        let e_in = rms(&orig[tone_region.clone()]);
        let e_out = rms(&sig[tone_region.clone()]);
        assert!(
            e_out > e_in * 0.7,
            "tone over-attenuated: {e_in} -> {e_out}"
        );
        assert!(sig.iter().all(|s| s.is_finite()));
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|&s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }
}
