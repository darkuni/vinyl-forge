//! Track-break detection and splitting.
//!
//! After a side is recorded and cleaned, it's one long buffer. To archive it
//! as individual songs we find the gaps - the quiet stretches between tracks -
//! and split there. Detection is RMS-based: scan the audio in short frames,
//! find runs that sit below a silence threshold for long enough to be a real
//! inter-track gap (not just a quiet passage within a song), and place a break
//! in the middle of each gap.
//!
//! The result is a set of track start frames, which the user can then adjust,
//! name, and export.

use crate::audio::AudioBuffer;

/// Settings for track-break detection.
#[derive(Clone, Copy, Debug)]
pub struct SplitSettings {
    /// How far below the music level (dB) a stretch must dip to count as a gap.
    /// This is RELATIVE, not an absolute silence floor - a record's gaps are
    /// full of surface crackle, not true silence, so we look for a dip well
    /// below the loud parts. Lower = more sensitive (catches shallower gaps).
    pub gap_drop_db: f32,
    /// A gap must be at least this long (seconds) to be an inter-track gap.
    pub min_gap_secs: f32,
    /// A track must be at least this long (seconds); shorter splits are merged.
    pub min_track_secs: f32,
}

impl Default for SplitSettings {
    fn default() -> Self {
        Self {
            gap_drop_db: 18.0,
            min_gap_secs: 1.0,
            min_track_secs: 8.0,
        }
    }
}

/// Detect track start frames. The first track starts at the first audio after
/// any leading silence; each subsequent one at the end of a qualifying gap.
///
/// The gap threshold is derived from the recording's own music level (a high
/// percentile of frame loudness), so it adapts to quiet or noisy transfers:
/// a "gap" is any stretch sitting `gap_drop_db` below the music.
pub fn detect_breaks(buf: &AudioBuffer, s: SplitSettings) -> Vec<usize> {
    let sr = buf.sample_rate as f32;
    let n = buf.frame_count();
    if n == 0 {
        return vec![];
    }
    let frame = (sr * 0.02) as usize; // 20 ms analysis frames
    let frame = frame.max(1);
    let min_gap_frames = (s.min_gap_secs * sr) as usize;
    let min_track_frames = (s.min_track_secs * sr) as usize;

    // Per-frame RMS.
    let mut levels: Vec<f32> = Vec::with_capacity(n / frame + 1);
    let mut i = 0;
    while i < n {
        let end = (i + frame).min(n);
        levels.push(buf.rms(i, end));
        i = end;
    }

    // Music level = 85th percentile of frame RMS (robust to the quiet gaps).
    let mut sorted = levels.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let music = sorted
        .get((sorted.len() as f32 * 0.85) as usize)
        .copied()
        .unwrap_or(0.0)
        .max(1e-6);
    let thresh = music * 10f32.powf(-s.gap_drop_db / 20.0);

    // Classify each frame as quiet (part of a gap) or not, relative to music.
    let quiet: Vec<bool> = levels.iter().map(|&l| l < thresh).collect();

    // Walk frames; a run of `quiet` frames spanning >= min_gap is a gap. The
    // break goes at the gap's midpoint. Audio before the first loud frame is
    // leading silence (first track starts at first audio).
    let mut starts: Vec<usize> = Vec::new();
    let mut fi = 0usize;
    // leading silence -> first track start
    while fi < quiet.len() && quiet[fi] {
        fi += 1;
    }
    starts.push(fi * frame); // first track start (0 if no leading silence)

    while fi < quiet.len() {
        if quiet[fi] {
            let gap_start = fi;
            while fi < quiet.len() && quiet[fi] {
                fi += 1;
            }
            let gap_len_frames = (fi - gap_start) * frame;
            if gap_len_frames >= min_gap_frames && fi < quiet.len() {
                // Place the break at the midpoint of the gap.
                let mid = ((gap_start + fi) / 2) * frame;
                starts.push(mid);
            }
        } else {
            fi += 1;
        }
    }

    // Enforce minimum track length by dropping starts too close together.
    let mut out: Vec<usize> = Vec::new();
    for &st in &starts {
        match out.last() {
            Some(&prev) if st - prev < min_track_frames => {} // too short, merge
            _ => out.push(st),
        }
    }
    out
}

/// Find the music-content region [start, end) in frames, trimming leading and
/// trailing silence / dead-wax run-out. All the split timing math works on
/// this region so that dead air at the ends (e.g. not lifting the needle right
/// away) doesn't inflate the runtime and skew side-matching or placement.
pub fn content_bounds(buf: &AudioBuffer, s: SplitSettings) -> (usize, usize) {
    let sr = buf.sample_rate as f32;
    let n = buf.frame_count();
    if n == 0 {
        return (0, 0);
    }
    let frame = ((sr * 0.02) as usize).max(1);
    let mut levels: Vec<f32> = Vec::new();
    let mut i = 0;
    while i < n {
        let end = (i + frame).min(n);
        levels.push(buf.rms(i, end));
        i = end;
    }
    let mut sorted = levels.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let music = sorted
        .get((sorted.len() as f32 * 0.85) as usize)
        .copied()
        .unwrap_or(0.0)
        .max(1e-6);
    let thresh = music * 10f32.powf(-s.gap_drop_db / 20.0);

    let first = levels.iter().position(|&l| l >= thresh);
    let last = levels.iter().rposition(|&l| l >= thresh);
    match (first, last) {
        (Some(f), Some(l)) => (f * frame, ((l + 1) * frame).min(n)),
        _ => (0, n),
    }
}

/// Return the midpoints of all qualifying gaps (quiet stretches) - candidate
/// break points, without the track-count/length filtering that detect_breaks
/// applies. Used to snap duration-placed breaks onto real gaps.
pub fn candidate_gaps(buf: &AudioBuffer, s: SplitSettings) -> Vec<usize> {
    let sr = buf.sample_rate as f32;
    let n = buf.frame_count();
    if n == 0 {
        return vec![];
    }
    let frame = ((sr * 0.02) as usize).max(1);
    let min_gap_frames = (s.min_gap_secs * sr) as usize;

    let mut levels: Vec<f32> = Vec::new();
    let mut i = 0;
    while i < n {
        let end = (i + frame).min(n);
        levels.push(buf.rms(i, end));
        i = end;
    }
    let mut sorted = levels.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let music = sorted
        .get((sorted.len() as f32 * 0.85) as usize)
        .copied()
        .unwrap_or(0.0)
        .max(1e-6);
    let thresh = music * 10f32.powf(-s.gap_drop_db / 20.0);
    let quiet: Vec<bool> = levels.iter().map(|&l| l < thresh).collect();

    let mut gaps = Vec::new();
    let mut fi = 0usize;
    while fi < quiet.len() {
        if quiet[fi] {
            let gs = fi;
            while fi < quiet.len() && quiet[fi] {
                fi += 1;
            }
            if (fi - gs) * frame >= min_gap_frames && fi < quiet.len() && gs > 0 {
                gaps.push(((gs + fi) / 2) * frame);
            }
        } else {
            fi += 1;
        }
    }
    gaps
}

/// Guess which contiguous block of album tracks is on this recorded side, by
/// matching the recording's duration against the track lengths.
///
/// A side holds a contiguous run of the album's tracks; their lengths sum to
/// a bit less than the recording (which also has lead-in, gaps and lead-out).
/// We pick the contiguous run whose summed length best fits the recording -
/// close to it but not over by much. Returns (start_index, count), 0-based.
pub fn best_side(lengths_ms: &[u32], rec_ms: f64) -> (usize, usize) {
    let n = lengths_ms.len();
    if n == 0 {
        return (0, 0);
    }
    // Prefix sums for O(1) range sums.
    let mut prefix = vec![0f64; n + 1];
    for i in 0..n {
        prefix[i + 1] = prefix[i] + lengths_ms[i] as f64;
    }
    // A vinyl side is a contiguous block at an album boundary: side 1 is a
    // PREFIX (tracks 1..k), the last side a SUFFIX (tracks k..end). We only
    // consider those, never an interior slice - that's what kept it from
    // dropping track 1 and anchoring in the middle.
    let score = |sum: f64| -> f64 {
        // Music must fit within the recording; overshoot penalised hard (a side
        // can't exceed its own capture), undershoot gently (lead-in + gaps +
        // lead-out make the recording a bit longer than the music).
        let diff = rec_ms - sum;
        if diff >= 0.0 {
            diff
        } else {
            -diff * 4.0
        }
    };
    let mut best = (0usize, n);
    let mut best_score = f64::INFINITY;
    // Prefixes [0..=j] (side 1). Checked first so they win ties.
    for j in 0..n {
        let s = score(prefix[j + 1]);
        if s < best_score {
            best_score = s;
            best = (0, j + 1);
        }
    }
    // Suffixes [i..n-1] (last side).
    for i in 0..n {
        let s = score(prefix[n] - prefix[i]);
        if s < best_score {
            best_score = s;
            best = (i, n - i);
        }
    }
    best
}

/// Place track breaks using known track lengths (from an online lookup),
/// snapping each expected boundary onto the nearest detected gap.
///
/// Track lengths tell us the count and the proportions; the recording also
/// contains lead-in, inter-track gaps and lead-out, so we map each boundary
/// proportionally into the recording and then snap it to the closest real gap
/// within a window. Returns N track start frames (first = 0).
pub fn place_by_durations(
    buf: &AudioBuffer,
    lengths_ms: &[u32],
    gaps: &[usize],
    content_start: usize,
    content_end: usize,
) -> Vec<usize> {
    let n_tracks = lengths_ms.len();
    if n_tracks == 0 || content_end <= content_start {
        return vec![content_start];
    }
    let sr = buf.sample_rate as f32;
    let span = (content_end - content_start) as f64;
    let total_ms: f64 = lengths_ms.iter().map(|&m| m as f64).sum();
    let snap_window = (20.0 * sr) as usize; // snap within +/-20 s

    // First track starts where the music starts (leading silence trimmed).
    let mut starts = vec![content_start];
    let mut cum_ms = 0f64;
    for k in 0..n_tracks - 1 {
        cum_ms += lengths_ms[k] as f64;
        let proportion = if total_ms > 0.0 {
            cum_ms / total_ms
        } else {
            (k + 1) as f64 / n_tracks as f64
        };
        let expected = content_start + (proportion * span) as usize;
        let snapped = gaps
            .iter()
            .filter(|&&g| g.abs_diff(expected) <= snap_window)
            .min_by_key(|&&g| g.abs_diff(expected))
            .copied()
            .unwrap_or(expected);
        if snapped > *starts.last().unwrap() {
            starts.push(snapped);
        } else {
            starts.push((*starts.last().unwrap() + 1).min(content_end));
        }
    }
    starts
}

/// A split track: its frame range in the source and a title.
#[derive(Clone, Debug)]
pub struct Track {
    pub start: usize,
    pub end: usize, // exclusive
    pub title: String,
}

/// Turn a list of start frames into named tracks spanning the whole buffer.
pub fn starts_to_tracks(starts: &[usize], total_frames: usize) -> Vec<Track> {
    let mut tracks = Vec::new();
    for (i, &st) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(total_frames);
        tracks.push(Track {
            start: st,
            end,
            title: format!("Track {:02}", i + 1),
        });
    }
    tracks
}

/// Extract one track's audio as its own buffer.
pub fn slice_track(buf: &AudioBuffer, t: &Track) -> AudioBuffer {
    let end = t.end.min(buf.frame_count());
    let start = t.start.min(end);
    let chans: Vec<Vec<f32>> = buf
        .channels()
        .iter()
        .map(|c| c[start..end].to_vec())
        .collect();
    AudioBuffer::from_planar(chans, buf.sample_rate).expect("equal-length channel slices")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    /// Build: tone - silence(gap) - tone, and confirm one break is found.
    #[test]
    fn finds_gap_between_two_tracks() {
        let sr = 44_100u32;
        let tone = |len: usize| -> Vec<f32> {
            (0..len).map(|i| 0.4 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin()).collect()
        };
        let mut x = Vec::new();
        x.extend(tone(sr as usize * 10)); // 10 s track 1
        x.extend(vec![0.0; sr as usize * 2]); // 2 s gap
        x.extend(tone(sr as usize * 10)); // 10 s track 2
        let buf = AudioBuffer::from_planar(vec![x], sr).unwrap();
        let starts = detect_breaks(&buf, SplitSettings::default());
        assert_eq!(starts.len(), 2, "expected 2 tracks, got {starts:?}");
        // Second start should land near the 11 s mark (middle of the gap).
        let mid = starts[1] as f32 / sr as f32;
        assert!((mid - 11.0).abs() < 0.5, "break at {mid}s, expected ~11s");
    }

    #[test]
    fn ignores_short_gaps() {
        let sr = 44_100u32;
        let tone = |len: usize| -> Vec<f32> {
            (0..len).map(|i| 0.4 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin()).collect()
        };
        let mut x = Vec::new();
        x.extend(tone(sr as usize * 10));
        x.extend(vec![0.0; sr as usize / 2]); // 0.5 s gap - too short
        x.extend(tone(sr as usize * 10));
        let buf = AudioBuffer::from_planar(vec![x], sr).unwrap();
        let starts = detect_breaks(&buf, SplitSettings::default());
        assert_eq!(starts.len(), 1, "short gap should not split: {starts:?}");
    }

    #[test]
    fn slice_and_tracks() {
        let buf = AudioBuffer::from_planar(vec![vec![0.5; 1000], vec![0.5; 1000]], 44_100).unwrap();
        let tracks = starts_to_tracks(&[0, 400], 1000);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].end, 400);
        let t = slice_track(&buf, &tracks[1]);
        assert_eq!(t.frame_count(), 600);
        assert_eq!(t.channel_count(), 2);
    }
}

#[cfg(test)]
mod place_tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn places_two_tracks_snapping_to_gap() {
        let sr = 44_100u32;
        let tone = |len: usize| -> Vec<f32> {
            (0..len).map(|i| 0.4 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin()).collect()
        };
        // 10s tone, 2s gap, 10s tone. Two "tracks" of ~10s each in MB terms.
        let mut x = Vec::new();
        x.extend(tone(sr as usize * 10));
        x.extend(vec![0.0; sr as usize * 2]);
        x.extend(tone(sr as usize * 10));
        let buf = AudioBuffer::from_planar(vec![x], sr).unwrap();
        let gaps = candidate_gaps(&buf, SplitSettings::default());
        assert!(!gaps.is_empty(), "no candidate gaps found");
        let (cs, ce) = content_bounds(&buf, SplitSettings::default());
        // Two tracks, 10s each.
        let starts = place_by_durations(&buf, &[10_000, 10_000], &gaps, cs, ce);
        assert_eq!(starts.len(), 2);
        assert_eq!(starts[0], cs);
        // Break should snap into the gap around 11s.
        let t = starts[1] as f32 / sr as f32;
        assert!((t - 11.0).abs() < 1.5, "break at {t}s, expected ~11s");
    }
}

#[cfg(test)]
mod side_tests {
    use super::*;
    #[test]
    fn guesses_side_one_from_duration() {
        // Album: 9 tracks, ~4 min each (240_000 ms). Side 1 = first 4.
        let lengths = vec![240_000u32; 9];
        // Recording of side 1 = 4 tracks of music + gaps/lead ~ 4*240 + 60s.
        let rec_ms = 4.0 * 240_000.0 + 60_000.0;
        let (start, count) = best_side(&lengths, rec_ms);
        assert_eq!(start, 0);
        assert_eq!(count, 4, "guessed {count} tracks");
    }
    #[test]
    fn guess_fits_recording_length() {
        // The guarantee isn't exact indices (ambiguous when lengths are
        // similar) but that the chosen block's duration fits the recording:
        // close to it and not over.
        let lengths = vec![200_000u32, 300_000, 250_000, 220_000, 180_000, 210_000, 240_000, 260_000, 190_000];
        let rec_ms = 1_130_000.0;
        let (start, count) = best_side(&lengths, rec_ms);
        let sum: f64 = lengths[start..start + count].iter().map(|&m| m as f64).sum();
        assert!(sum <= rec_ms + 1.0, "chose a block longer than the recording");
        assert!(rec_ms - sum < 0.12 * rec_ms, "chosen block too short: {sum} vs {rec_ms}");
    }
}

#[cfg(test)]
mod content_tests {
    use super::*;
    use std::f32::consts::PI;
    #[test]
    fn trims_trailing_silence() {
        let sr = 44_100u32;
        let tone: Vec<f32> = (0..sr as usize * 10)
            .map(|i| 0.4 * (2.0 * PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let mut x = Vec::new();
        x.extend(vec![0.0; sr as usize]); // 1s leading silence
        x.extend(tone);                    // 10s music
        x.extend(vec![0.0; sr as usize * 8]); // 8s trailing dead air
        let buf = AudioBuffer::from_planar(vec![x], sr).unwrap();
        let (cs, ce) = content_bounds(&buf, SplitSettings::default());
        let start_s = cs as f32 / sr as f32;
        let end_s = ce as f32 / sr as f32;
        assert!((start_s - 1.0).abs() < 0.3, "content start {start_s}s, expected ~1s");
        assert!((end_s - 11.0).abs() < 0.3, "content end {end_s}s, expected ~11s (not 19)");
    }
}
