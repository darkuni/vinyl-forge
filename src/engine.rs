//! The non-destructive edit engine - the spine of VinylForge.
//!
//! The design goal, lifted straight from how the original works: your
//! captured recording on disk is NEVER modified. Every repair, filter, gain
//! change and cut is stored as an entry in an ordered `edits` list attached
//! to the recording. The processed audio only ever exists transiently, when
//! we `render` it - to play it, save tracks, or export. That buys:
//!   * tiny disk footprint (we store a few short repair snippets, not copies)
//!   * unlimited, exact undo/redo (we snapshot the small edit list)
//!   * the freedom to re-tune a repair months later and re-export
//!
//! Timeline model: corrections, gain and filters are expressed against the
//! ORIGINAL sample timeline. Cuts (splices) remove regions and are applied
//! last, in one pass, so earlier edits never have to chase shifting indices.

use crate::audio::AudioBuffer;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A single non-destructive edit applied at render time.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Edit {
    /// Replace a short run of samples - how a repaired click is stored.
    /// `replacement[ch]` holds the new samples for channel `ch`; its length
    /// defines the width. A channel left `None` is passed through untouched.
    ClickRepair {
        start: usize,
        replacement: Vec<Option<Vec<f32>>>,
    },
    /// Apply a gain in dB, over a frame range or the whole recording.
    Gain { range: Option<(usize, usize)>, db: f32 },
    /// Scale the whole recording so its peak hits `target_db` dBFS.
    Normalize { target_db: f32 },
    /// A parametric filter over a range (DSP implemented in `dsp`).
    Filter { range: Option<(usize, usize)>, spec: FilterSpec },
    /// Dense surface-crackle removal over the whole recording (DSP in
    /// `decrackle`). Strength 1..=5.
    Decrackle { strength: f32 },
    /// Remove a region entirely (splice). Applied after everything else.
    Cut { start: usize, len: usize },
}

/// Parametric filter definitions. The actual DSP lives in the `dsp` module
/// and is dispatched from `render`; these are just the serialisable settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum FilterSpec {
    /// Notch out mains hum at `mains_hz` and a number of its harmonics.
    Hum { mains_hz: f32, harmonics: u32, strength: f32 },
    /// High-pass to kill turntable rumble below `cutoff_hz`.
    Rumble { cutoff_hz: f32 },
    /// FFT spectral-subtraction hiss removal, `amount` in 0..1.
    Hiss { amount: f32 },
    /// A single graphic-EQ band: gain in dB at `freq_hz` with width `q`.
    EqBand { freq_hz: f32, gain_db: f32, q: f32 },
}

/// A track boundary within a recording, in frames on the ORIGINAL timeline.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackBreak {
    pub start_frame: usize,
    pub title: String,
}

/// One captured side (or whole LP) - the unit that owns a file and its edits.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recording {
    pub id: u64,
    pub source_path: PathBuf,
    pub sample_rate: u32,
    pub channel_count: usize,
    pub frame_count: usize,
    /// Ordered, non-destructive edits. Order matters for gain/filters.
    pub edits: Vec<Edit>,
    /// Track boundaries. `tracks[i]` runs from its start to the next start
    /// (or end of recording). Empty = treat the whole recording as one track.
    pub tracks: Vec<TrackBreak>,
}

impl Recording {
    pub fn new(id: u64, source_path: PathBuf, buf: &AudioBuffer) -> Self {
        Self {
            id,
            source_path,
            sample_rate: buf.sample_rate,
            channel_count: buf.channel_count(),
            frame_count: buf.frame_count(),
            edits: Vec::new(),
            tracks: Vec::new(),
        }
    }

    /// Frame range [start, end) of track `index` on the original timeline.
    pub fn track_range(&self, index: usize) -> Option<(usize, usize)> {
        if self.tracks.is_empty() {
            return if index == 0 { Some((0, self.frame_count)) } else { None };
        }
        let start = self.tracks.get(index)?.start_frame;
        let end = self
            .tracks
            .get(index + 1)
            .map_or(self.frame_count, |b| b.start_frame);
        Some((start, end))
    }

    pub fn track_count(&self) -> usize {
        if self.tracks.is_empty() { 1 } else { self.tracks.len() }
    }
}

/// An album: artist, title, cover art, and its recordings (usually 2 sides).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Album {
    pub id: u64,
    pub artist: String,
    pub title: String,
    pub year: Option<u32>,
    pub is_single: bool,
    pub cover_art: Option<PathBuf>,
    pub recording_ids: Vec<u64>,
}

/// The whole catalogue. Persisted via the `db` module (SQLite); this in-memory
/// form is what the UI and render pipeline work against.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Collection {
    pub albums: Vec<Album>,
    pub recordings: Vec<Recording>,
    next_id: u64,
}

impl Collection {
    pub fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn recording(&self, id: u64) -> Option<&Recording> {
        self.recordings.iter().find(|r| r.id == id)
    }

    pub fn recording_mut(&mut self, id: u64) -> Option<&mut Recording> {
        self.recordings.iter_mut().find(|r| r.id == id)
    }

    /// Highest id handed out so far. Persisted so ids stay unique across
    /// restarts (the `db` module reads it back on load).
    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Restore the id counter (used by `db::load`). Never let it slip below
    /// an id already in use.
    pub fn set_next_id(&mut self, v: u64) {
        self.next_id = v;
    }
}

/// Render an original buffer through an edit list into processed audio.
///
/// This is the heart of the non-destructive model. `original` is the
/// untouched capture; the returned buffer is what you hear/export. Filters
/// are dispatched to `crate::dsp`; corrections and gain are applied here.
pub fn render(original: &AudioBuffer, edits: &[Edit]) -> AudioBuffer {
    // Work on a planar clone; the input is never mutated.
    let mut chans: Vec<Vec<f32>> = original.channels().to_vec();
    let sample_rate = original.sample_rate;
    let mut cuts: Vec<(usize, usize)> = Vec::new();

    for edit in edits {
        match edit {
            Edit::ClickRepair { start, replacement } => {
                for (ch_idx, repl) in replacement.iter().enumerate() {
                    if let (Some(repl), Some(chan)) = (repl, chans.get_mut(ch_idx)) {
                        for (i, &s) in repl.iter().enumerate() {
                            if let Some(slot) = chan.get_mut(start + i) {
                                *slot = s;
                            }
                        }
                    }
                }
            }
            Edit::Gain { range, db } => {
                let factor = 10f32.powf(db / 20.0);
                apply_range(&mut chans, *range, |s| s * factor);
            }
            Edit::Normalize { target_db } => {
                let target = 10f32.powf(target_db / 20.0);
                let peak = chans
                    .iter()
                    .flat_map(|c| c.iter())
                    .fold(0.0f32, |m, &s| m.max(s.abs()));
                if peak > 1e-9 {
                    let factor = target / peak;
                    for c in &mut chans {
                        for s in c.iter_mut() {
                            *s *= factor;
                        }
                    }
                }
            }
            Edit::Filter { range, spec } => {
                crate::dsp::apply_filter(&mut chans, sample_rate, *range, spec);
            }
            Edit::Decrackle { strength } => {
                crate::decrackle::apply(&mut chans, sample_rate, *strength);
            }
            Edit::Cut { start, len } => {
                cuts.push((*start, *len));
            }
        }
    }

    // Apply cuts last, descending by start so earlier indices stay valid.
    cuts.sort_by(|a, b| b.0.cmp(&a.0));
    for (start, len) in cuts {
        for c in &mut chans {
            let end = (start + len).min(c.len());
            if start < c.len() {
                c.drain(start..end);
            }
        }
    }

    AudioBuffer::from_planar(chans, sample_rate)
        .expect("render preserves equal channel lengths")
}

/// Apply a per-sample function over an optional frame range on all channels.
fn apply_range(chans: &mut [Vec<f32>], range: Option<(usize, usize)>, f: impl Fn(f32) -> f32) {
    for c in chans.iter_mut() {
        let (start, end) = match range {
            Some((s, e)) => (s.min(c.len()), e.min(c.len())),
            None => (0, c.len()),
        };
        for s in &mut c[start..end] {
            *s = f(*s);
        }
    }
}

/// Snapshot-based undo/redo over a recording's edit list. Edit lists are small
/// (repairs store only short snippets), so cloning them is cheap and exact.
#[derive(Default)]
pub struct History {
    past: Vec<Vec<Edit>>,
    future: Vec<Vec<Edit>>,
}

impl History {
    /// Record the current state before a change. Clears the redo stack.
    pub fn push(&mut self, current: &[Edit]) {
        self.past.push(current.to_vec());
        self.future.clear();
    }

    /// Undo: returns the previous edit list, given the current one to stash.
    pub fn undo(&mut self, current: &[Edit]) -> Option<Vec<Edit>> {
        let prev = self.past.pop()?;
        self.future.push(current.to_vec());
        Some(prev)
    }

    pub fn redo(&mut self, current: &[Edit]) -> Option<Vec<Edit>> {
        let next = self.future.pop()?;
        self.past.push(current.to_vec());
        Some(next)
    }

    pub fn can_undo(&self) -> bool { !self.past.is_empty() }
    pub fn can_redo(&self) -> bool { !self.future.is_empty() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono(samples: &[f32]) -> AudioBuffer {
        AudioBuffer::from_planar(vec![samples.to_vec()], 44_100).unwrap()
    }

    #[test]
    fn render_is_nondestructive() {
        let orig = mono(&[0.2, 0.4, 0.6, 0.8]);
        let edits = vec![Edit::Gain { range: None, db: 6.0206 }]; // ~2x
        let out = render(&orig, &edits);
        // original untouched
        assert_eq!(orig.channel(0), &[0.2, 0.4, 0.6, 0.8]);
        // rendered ~ doubled
        assert!((out.channel(0)[0] - 0.4).abs() < 1e-3);
        assert!((out.channel(0)[3] - 1.6).abs() < 1e-3);
    }

    #[test]
    fn click_repair_overlay() {
        let orig = mono(&[0.0, 0.9, -0.9, 0.0]); // spike at 1..3
        let edits = vec![Edit::ClickRepair {
            start: 1,
            replacement: vec![Some(vec![0.1, -0.1])],
        }];
        let out = render(&orig, &edits);
        assert_eq!(out.channel(0), &[0.0, 0.1, -0.1, 0.0]);
    }

    #[test]
    fn cut_removes_region() {
        let orig = mono(&[0.0, 1.0, 2.0, 3.0, 4.0]);
        let out = render(&orig, &[Edit::Cut { start: 1, len: 2 }]);
        assert_eq!(out.channel(0), &[0.0, 3.0, 4.0]);
    }

    #[test]
    fn normalize_hits_target() {
        let orig = mono(&[0.1, -0.25, 0.2]);
        let out = render(&orig, &[Edit::Normalize { target_db: 0.0 }]);
        let peak = out.channel(0).iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        assert!((peak - 1.0).abs() < 1e-5);
    }

    #[test]
    fn track_ranges() {
        let mut rec = Recording::new(1, "x.wav".into(), &mono(&[0.0; 1000]));
        rec.tracks = vec![
            TrackBreak { start_frame: 0, title: "A".into() },
            TrackBreak { start_frame: 400, title: "B".into() },
        ];
        assert_eq!(rec.track_count(), 2);
        assert_eq!(rec.track_range(0), Some((0, 400)));
        assert_eq!(rec.track_range(1), Some((400, 1000)));
    }

    #[test]
    fn undo_redo_roundtrip() {
        let mut h = History::default();
        let s0: Vec<Edit> = vec![];
        let s1 = vec![Edit::Gain { range: None, db: 3.0 }];
        h.push(&s0);
        assert!(h.can_undo());
        let back = h.undo(&s1).unwrap();
        assert_eq!(back.len(), 0);
        let fwd = h.redo(&s0).unwrap();
        assert_eq!(fwd.len(), 1);
    }
}
