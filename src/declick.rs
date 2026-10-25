//! Declicker - detection and repair of clicks, pops and scratches.
//!
//! This is the crown jewel of a vinyl archiver and the part with real DSP in
//! it. The approach is the classic, well-proven one:
//!
//!   DETECT. A click is a sample that violates the music's own short-term
//!   predictability. We fit a short LPC model (linear predictive coding - each
//!   sample predicted from the previous few) over a block of audio and look at
//!   the prediction error (the "residual"). Music sits near zero residual;
//!   a click spikes it. We flag samples whose residual exceeds a threshold set
//!   from the local noise floor (a robust MAD estimate) scaled by sensitivity.
//!
//!   REPAIR. For each flagged gap we rebuild the missing samples by AR
//!   (autoregressive) interpolation: we solve for the sample values that, given
//!   the same LPC model and the surrounding good audio, minimise the total
//!   prediction error. This reconstructs what the groove "should" have carried
//!   through the damage, rather than drawing a dumb line across it.
//!
//! Output is a list of `engine::Edit::ClickRepair`s - so repairs slot straight
//! into the non-destructive model: the original is never touched, and every
//! repair can be undone or re-tuned later.
//!
//! Percussion/brass protection (adaptive sensitivity in transient-rich
//! passages) is the next tuning layer and is noted where it will hook in.

use crate::audio::AudioBuffer;
use crate::engine::Edit;

/// Declicker settings. `sensitivity` is the main knob (1 = cautious,
/// 5 = aggressive); everything else has sane defaults matching the detector.
#[derive(Clone, Copy, Debug)]
pub struct DeclickSettings {
    /// 1.0 ..= 5.0. Higher finds more clicks at more risk of false positives.
    pub sensitivity: f32,
    /// LPC model order used for detection and repair.
    pub order: usize,
    /// Detection block size in samples (LPC is re-fit per block).
    pub block: usize,
    /// Window (samples) for the local residual-floor estimate.
    pub local_window: usize,
    /// Longest gap (samples) we'll auto-repair; longer runs are left for
    /// manual patching (they're scratches, not clicks).
    pub max_click_len: usize,
}

impl Default for DeclickSettings {
    fn default() -> Self {
        Self {
            sensitivity: 3.0,
            order: 24,
            block: 2048,
            local_window: 1024,
            max_click_len: 256,
        }
    }
}

/// What a declick pass did, for the UI/corrections list.
#[derive(Clone, Debug, Default)]
pub struct DeclickReport {
    pub clicks_found: usize,
    pub samples_repaired: usize,
}

/// Run the declicker over every channel of a recording and return the repair
/// edits plus a summary. Does not mutate the input.
pub fn declick(buf: &AudioBuffer, s: DeclickSettings) -> (Vec<Edit>, DeclickReport) {
    let mut edits = Vec::new();
    let mut report = DeclickReport::default();

    let n_ch = buf.channel_count();
    // Detect per channel; a click is usually on one channel, so we repair each
    // independently and store a per-channel replacement in one ClickRepair.
    // Regions are keyed by start so we can merge the two channels' hits.
    use std::collections::BTreeMap;
    let mut regions_by_start: BTreeMap<usize, usize> = BTreeMap::new(); // start -> len
    let mut per_channel_regions: Vec<Vec<(usize, usize)>> = Vec::with_capacity(n_ch);

    for ch in 0..n_ch {
        let regions = detect_clicks(buf.channel(ch), &s);
        for &(start, len) in &regions {
            let entry = regions_by_start.entry(start).or_insert(len);
            *entry = (*entry).max(len);
        }
        per_channel_regions.push(regions);
    }

    // Build one ClickRepair per unique region, repairing each channel that had
    // a hit overlapping it.
    for (&start, &len) in &regions_by_start {
        let mut replacement: Vec<Option<Vec<f32>>> = vec![None; n_ch];
        let mut any = false;
        for ch in 0..n_ch {
            let hit = per_channel_regions[ch]
                .iter()
                .any(|&(rs, rl)| rs < start + len && rs + rl > start);
            if hit {
                let repaired = repair_region(buf.channel(ch), start, len, s.order);
                report.samples_repaired += repaired.len();
                replacement[ch] = Some(repaired);
                any = true;
            }
        }
        if any {
            report.clicks_found += 1;
            edits.push(Edit::ClickRepair { start, replacement });
        }
    }

    (edits, report)
}

/// Detect click regions in one channel. Returns (start, len) gaps, merged and
/// length-capped.
///
/// A naive "flag any big LPC residual" detector drowns in false positives on
/// real music, because the residual still carries the music the model can't
/// perfectly predict (loud transients, complex timbres). A spike is only a
/// click if it clears THREE bars at once:
///   1. Local prominence: it towers over the *local* residual level (a sliding
///      median), so a spike is judged against its own neighbourhood, not a
///      global average that quiet passages drag down.
///   2. Global significance: it's also large versus the whole take's residual
///      scale (robust MAD), so tiny blips in near-silence aren't "repaired".
///   3. Narrow width: a click is brief; sustained elevated residual is music,
///      not damage, and is rejected by the max-length cap.
/// Sensitivity slides the first two thresholds together.
pub fn detect_clicks(x: &[f32], s: &DeclickSettings) -> Vec<(usize, usize)> {
    let n = x.len();
    if n < s.order * 4 {
        return Vec::new();
    }

    // --- compute the LPC residual, block by block ---
    let mut res = vec![0.0f32; n];
    let mut start = 0;
    while start < n {
        let end = (start + s.block).min(n);
        if end - start > s.order * 2 {
            let block = &x[start..end];
            let a = lpc(block, s.order);
            for i in s.order..block.len() {
                let mut pred = 0.0f32;
                for k in 0..s.order {
                    pred += a[k] * block[i - 1 - k];
                }
                res[start + i] = block[i] - pred;
            }
        }
        start = end;
    }

    // Global robust scale of the residual.
    let gmad = mad(&res).max(1e-7);

    // Sensitivity 1..5 -> (local ratio, global multiplier). Higher sensitivity
    // loosens both. These were calibrated against real recordings so that the
    // default leaves clean audio essentially untouched while still catching
    // genuine clicks; crank it up for damaged material.
    let sens = s.sensitivity.clamp(1.0, 5.0);
    let k_local = (46.0 - 6.0 * sens).max(8.0); // s1..5 -> 40..16
    let g_global = (98.0 - 16.0 * sens).max(6.0); // s1..5 -> 82..18
    let abs_min = 1e-4f32; // never flag dither-level blips
    let global_thresh = (g_global * gmad).max(abs_min);

    // Local floor: median |residual| over non-overlapping windows.
    let win = s.local_window.max(64);
    let mut flags = vec![false; n];
    let mut w = 0;
    while w < n {
        let we = (w + win).min(n);
        let local = median_abs(&res[w..we]).max(1e-7);
        let local_thresh = k_local * local;
        for i in w..we {
            let a = res[i].abs();
            if a > local_thresh && a > global_thresh {
                flags[i] = true;
            }
        }
        w = we;
    }

    // Merge flagged samples into regions, bridging small gaps, padding edges,
    // and dropping anything longer than max_click_len (that's a scratch, not a
    // click - left for manual patching).
    let merge_gap = 8usize;
    let pad = 2usize;
    let mut regions = Vec::new();
    let mut i = 0;
    while i < n {
        if flags[i] {
            let mut j = i;
            let mut last = i;
            while j < n {
                if flags[j] {
                    last = j;
                    j += 1;
                } else if j - last <= merge_gap {
                    j += 1;
                } else {
                    break;
                }
            }
            let rs = i.saturating_sub(pad);
            let re = (last + 1 + pad).min(n);
            let len = re - rs;
            if len <= s.max_click_len {
                regions.push((rs, len));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    regions
}

/// Median of absolute values of a slice (0 if empty).
fn median_abs(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    let mut v: Vec<f32> = x.iter().map(|s| s.abs()).collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// Repair a gap [start, start+len) by AR interpolation using LPC fit from the
/// surrounding good audio. Returns the replacement samples for that range.
pub fn repair_region(x: &[f32], start: usize, len: usize, order: usize) -> Vec<f32> {
    let n = x.len();
    let ctx = (order * 4).max(64); // context each side for the LPC fit
    let w_start = start.saturating_sub(ctx);
    let w_end = (start + len + ctx).min(n);

    // Gather the known samples of the analysis window (excluding the gap) and
    // fit an LPC model to them, so the model describes the music around the
    // damage rather than the damage itself.
    let mut known = Vec::with_capacity(w_end - w_start);
    known.extend_from_slice(&x[w_start..start]);
    known.extend_from_slice(&x[(start + len).min(n)..w_end]);
    let p = order.min(known.len().saturating_sub(1)).max(1);
    if known.len() <= p + 1 {
        // Not enough context - fall back to linear interpolation.
        return linear_fill(x, start, len);
    }
    let a = lpc(&known, p);

    // Prediction filter b = [1, -a1, ..., -ap]; its autocorrelation rb gives
    // the Toeplitz error matrix R (minimising x^T R x == minimising residual
    // energy). We solve R_uu x_u = -R_uk x_k for the unknown (gap) samples.
    let mut b = vec![0.0f64; p + 1];
    b[0] = 1.0;
    for k in 0..p {
        b[k + 1] = -(a[k] as f64);
    }
    let mut rb = vec![0.0f64; p + 1];
    for (tau, rb_tau) in rb.iter_mut().enumerate() {
        let mut sum = 0.0;
        for k in 0..(p + 1 - tau) {
            sum += b[k] * b[k + tau];
        }
        *rb_tau = sum;
    }

    // Work in local window coordinates. Known-sample values come from x; the
    // gap samples are the unknowns.
    let wlen = w_end - w_start;
    let gap_lo = start - w_start;
    let gap_hi = gap_lo + len; // exclusive
    let r = |i: isize, j: isize| -> f64 {
        let tau = (i - j).unsigned_abs();
        if tau <= p {
            rb[tau]
        } else {
            0.0
        }
    };
    let is_gap = |idx: usize| idx >= gap_lo && idx < gap_hi;

    // Assemble the dense system over the m unknowns.
    let unknown_idx: Vec<usize> = (gap_lo..gap_hi).collect();
    let m = unknown_idx.len();
    let mut mat = vec![vec![0.0f64; m]; m];
    let mut rhs = vec![0.0f64; m];
    for (row, &iu) in unknown_idx.iter().enumerate() {
        for (col, &ju) in unknown_idx.iter().enumerate() {
            mat[row][col] = r(iu as isize, ju as isize);
        }
        // RHS = -sum over known samples of R(iu, jk) * x[jk]
        let lo = iu.saturating_sub(p);
        let hi = (iu + p + 1).min(wlen);
        let mut acc = 0.0;
        for jk in lo..hi {
            if !is_gap(jk) {
                acc += r(iu as isize, jk as isize) * x[w_start + jk] as f64;
            }
        }
        rhs[row] = -acc;
    }

    match solve(mat, rhs) {
        Some(sol) => sol.into_iter().map(|v| v as f32).collect(),
        None => linear_fill(x, start, len),
    }
}

/// Straight-line fill as a fallback when the AR solve isn't possible.
fn linear_fill(x: &[f32], start: usize, len: usize) -> Vec<f32> {
    let n = x.len();
    let a = if start > 0 { x[start - 1] } else { 0.0 };
    let b = if start + len < n { x[start + len] } else { a };
    (0..len)
        .map(|i| {
            let t = (i + 1) as f32 / (len + 1) as f32;
            a + (b - a) * t
        })
        .collect()
}

/// LPC coefficients via autocorrelation + Levinson-Durbin. Returns `order`
/// coefficients a[0..order] such that x[n] ~= sum a[k] x[n-1-k].
pub fn lpc(x: &[f32], order: usize) -> Vec<f32> {
    // Autocorrelation r[0..=order].
    let mut r = vec![0.0f64; order + 1];
    for (lag, r_lag) in r.iter_mut().enumerate() {
        let mut sum = 0.0;
        for i in lag..x.len() {
            sum += x[i] as f64 * x[i - lag] as f64;
        }
        *r_lag = sum;
    }
    if r[0] <= 0.0 {
        return vec![0.0; order];
    }
    // Tiny ridge for numerical stability on near-silent/periodic input.
    r[0] *= 1.0 + 1e-9;

    let mut a = vec![0.0f64; order + 1];
    let mut err = r[0];
    a[0] = 1.0;
    for i in 1..=order {
        let mut acc = r[i];
        for j in 1..i {
            acc += a[j] * r[i - j];
        }
        let k = if err.abs() > 1e-12 { -acc / err } else { 0.0 };
        // Update coefficients symmetrically.
        let mut new_a = a.clone();
        new_a[i] = k;
        for j in 1..i {
            new_a[j] = a[j] + k * a[i - j];
        }
        a = new_a;
        err *= 1.0 - k * k;
        if err <= 0.0 {
            break;
        }
    }
    // Convert to predictor form: x[n] ~= sum_{k} pred[k] x[n-1-k] = -a[k+1].
    (0..order).map(|k| -a[k + 1] as f32).collect()
}

/// Median absolute deviation (scaled to approximate std-dev for Gaussian).
fn mad(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    let mut v: Vec<f32> = x.iter().map(|s| s.abs()).collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let med = v[v.len() / 2];
    let mut dev: Vec<f32> = x.iter().map(|s| (s.abs() - med).abs()).collect();
    dev.sort_by(|a, b| a.partial_cmp(b).unwrap());
    1.4826 * dev[dev.len() / 2]
}

/// Dense linear solve via Gaussian elimination with partial pivoting.
/// Returns None if the system is singular. Systems here are small (gap length).
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    if n == 0 {
        return Some(Vec::new());
    }
    for col in 0..n {
        // Pivot.
        let mut piv = col;
        let mut best = a[col][col].abs();
        for row in (col + 1)..n {
            if a[row][col].abs() > best {
                best = a[row][col].abs();
                piv = row;
            }
        }
        if best < 1e-12 {
            return None;
        }
        a.swap(col, piv);
        b.swap(col, piv);
        // Eliminate.
        for row in (col + 1)..n {
            let f = a[row][col] / a[col][col];
            for c in col..n {
                a[row][c] -= f * a[col][c];
            }
            b[row] -= f * b[col];
        }
    }
    // Back-substitute.
    let mut x = vec![0.0; n];
    for row in (0..n).rev() {
        let mut acc = b[row];
        for c in (row + 1)..n {
            acc -= a[row][c] * x[c];
        }
        x[row] = acc / a[row][row];
    }
    Some(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn sine(n: usize, freq: f32, sr: f32) -> Vec<f32> {
        (0..n).map(|i| (2.0 * PI * freq * i as f32 / sr).sin() * 0.5).collect()
    }

    #[test]
    fn detects_an_obvious_click() {
        let mut x = sine(8192, 440.0, 44_100.0);
        // Inject a big spike.
        x[4000] = 0.98;
        x[4001] = -0.95;
        let regions = detect_clicks(&x, &DeclickSettings::default());
        assert!(
            regions.iter().any(|&(s, l)| s <= 4000 && s + l > 4001),
            "click at 4000 not detected; regions = {regions:?}"
        );
    }

    #[test]
    fn does_not_flag_clean_sine() {
        let x = sine(8192, 440.0, 44_100.0);
        let regions = detect_clicks(&x, &DeclickSettings::default());
        // A clean tone should produce very few or no detections.
        let flagged: usize = regions.iter().map(|&(_, l)| l).sum();
        assert!(flagged < 40, "too many false positives on clean sine: {flagged}");
    }

    #[test]
    fn repair_brings_click_close_to_truth() {
        let truth = sine(8192, 440.0, 44_100.0);
        let mut x = truth.clone();
        // Damage a short run.
        for i in 4000..4006 {
            x[i] = 0.9;
        }
        let repaired = repair_region(&x, 4000, 6, 24);
        assert_eq!(repaired.len(), 6);
        // Repaired samples should be far closer to the true sine than the
        // damaged ones were.
        let err_before: f32 = (4000..4006).map(|i| (x[i] - truth[i]).powi(2)).sum();
        let err_after: f32 = (0..6).map(|i| (repaired[i] - truth[4000 + i]).powi(2)).sum();
        assert!(
            err_after < err_before * 0.1,
            "repair didn't improve enough: before={err_before}, after={err_after}"
        );
    }

    #[test]
    fn full_declick_on_buffer() {
        let truth = sine(16384, 440.0, 44_100.0);
        let mut x = truth.clone();
        for &pos in &[2000usize, 7000, 12000] {
            x[pos] = 0.95;
            x[pos + 1] = -0.9;
        }
        let buf = AudioBuffer::from_planar(vec![x], 44_100).unwrap();
        let (edits, report) = declick(&buf, DeclickSettings::default());
        assert!(report.clicks_found >= 3, "found {} clicks", report.clicks_found);
        assert!(!edits.is_empty());

        // Render the repairs and confirm overall error dropped.
        let out = crate::engine::render(&buf, &edits);
        let err: f32 = (0..truth.len())
            .map(|i| (out.channel(0)[i] - truth[i]).powi(2))
            .sum();
        let orig_err: f32 = (0..truth.len())
            .map(|i| (buf.channel(0)[i] - truth[i]).powi(2))
            .sum();
        assert!(err < orig_err * 0.2, "render error {err} vs original {orig_err}");
    }

    #[test]
    fn levinson_is_stable_on_silence() {
        let x = vec![0.0f32; 1000];
        let a = lpc(&x, 16);
        assert!(a.iter().all(|c| c.is_finite()));
    }
}
