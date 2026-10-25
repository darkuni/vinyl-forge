//! egui desktop front end (scaffold).
//!
//! This lays out the main window and the tab structure the app will fill in:
//! Collection, Record, Split, Cleanup. The Record tab is wired to the live
//! recorder; the others are stubbed with their controls in place so the shape
//! is real and we extend from here rather than redesign.
//!
//! Only compiled when the `gui` feature is on.

use crate::audio::AudioBuffer;
use crate::declick::{declick, DeclickReport, DeclickSettings};
use crate::engine::{render, Album, Collection, Edit, FilterSpec};
use eframe::egui;
use std::path::{Path, PathBuf};

/// Graphic-EQ band centre frequencies and their short labels.
const EQ_FREQS: [f32; 5] = [60.0, 250.0, 1000.0, 4000.0, 12000.0];
const EQ_LABELS: [&str; 5] = ["60", "250", "1k", "4k", "12k"];

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Collection,
    Record,
    Split,
    Cleanup,
}

/// Payload for the "finished" modal shown after an export or save.
struct ExportDone {
    title: String,
    summary: String,
    folder: Option<PathBuf>,
}

/// Top-level application state held by eframe across frames.
pub struct App {
    tab: Tab,
    collection: Collection,
    /// Where the catalogue is persisted (SQLite). Loaded at startup, saved on
    /// every change.
    db_path: PathBuf,
    status: String,

    // --- Record tab state ---
    #[cfg(feature = "capture")]
    devices: Vec<crate::capture::InputDevice>,
    selected_device: Option<String>,
    sample_rate: u32,
    channels: u16,
    #[cfg(feature = "capture")]
    recorder: Option<crate::capture::Recorder>,
    level_db: f32,
    monitor_on: bool,

    // --- new-album form ---
    new_artist: String,
    new_title: String,

    // --- Cleanup tab state ---
    cleanup_buf: Option<AudioBuffer>,
    cleanup_path: Option<PathBuf>,
    sensitivity: f32,
    cleanup_edits: Vec<Edit>,
    cleanup_report: Option<DeclickReport>,
    rendered: Option<AudioBuffer>,
    click_marks: Vec<usize>,
    decrackle_strength: f32,
    decrackle_on: bool,
    // filters
    hum_on: bool,
    hum_hz: f32,
    rumble_on: bool,
    rumble_hz: f32,
    hiss_on: bool,
    hiss_amount: f32,
    eq_gains: [f32; 5],

    // --- Split Tracks tab state ---
    split_tracks: Vec<crate::tracks::Track>,
    album_artist: String,
    album_title: String,
    album_year: String,
    split_gap_drop_db: f32,
    split_min_gap: f32,
    // full album listing from lookup, and which contiguous block is this side
    album_tracks: Vec<crate::musicbrainz::MbTrack>,
    side_start1: usize, // 1-based index of this side's first album track
    side_count: usize,
    mb_pending: Option<crossbeam_channel::Receiver<anyhow::Result<crate::musicbrainz::AlbumLookup>>>,
    cover_pending: Option<crossbeam_channel::Receiver<anyhow::Result<Vec<u8>>>>,
    // AcoustID song identification
    acoustid_key: String,
    acoustid_pending: Option<crossbeam_channel::Receiver<anyhow::Result<Vec<crate::acoustid::SongMatch>>>>,
    acoustid_matches: Vec<crate::acoustid::SongMatch>,
    delete_original_after_export: bool,
    export_format: crate::export::ExportFormat,
    cover_art: Option<Vec<u8>>,
    /// Decoded thumbnail texture for the current cover art. Rebuilt lazily from
    /// `cover_art`; cleared (set to None) whenever the art changes.
    cover_tex: Option<egui::TextureHandle>,
    /// When set, a "done" modal is shown (export/save finished).
    export_done: Option<ExportDone>,
    /// Waveform zoom (1.0 = whole side) and scroll (0..1 left edge), shared by
    /// the Split and Cleanup waveforms.
    wave_zoom: f32,
    wave_scroll: f32,
    /// Cleanup tab: when on, clicking the waveform repairs a pop at that spot.
    repair_mode: bool,
    #[cfg(feature = "capture")]
    player: Option<crate::playback::Player>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            tab: Tab::Collection,
            collection: Collection::default(),
            db_path: crate::db::default_path(),
            status: "Ready.".into(),
            #[cfg(feature = "capture")]
            devices: crate::capture::list_input_devices().unwrap_or_default(),
            selected_device: None,
            sample_rate: 48_000,
            channels: 2,
            #[cfg(feature = "capture")]
            recorder: None,
            level_db: -120.0,
            monitor_on: false,
            new_artist: String::new(),
            new_title: String::new(),
            cleanup_buf: None,
            cleanup_path: None,
            sensitivity: 3.0,
            cleanup_edits: Vec::new(),
            cleanup_report: None,
            rendered: None,
            click_marks: Vec::new(),
            decrackle_strength: 4.0, // tester's preferred sweet spot
            decrackle_on: false,
            hum_on: false,
            hum_hz: 60.0,
            rumble_on: false,
            rumble_hz: 30.0,
            hiss_on: false,
            hiss_amount: 0.5,
            eq_gains: [0.0; 5],
            split_tracks: Vec::new(),
            album_artist: String::new(),
            album_title: String::new(),
            album_year: String::new(),
            split_gap_drop_db: 18.0,
            split_min_gap: 1.0,
            album_tracks: Vec::new(),
            side_start1: 1,
            side_count: 1,
            mb_pending: None,
            cover_pending: None,
            acoustid_key: String::new(),
            acoustid_pending: None,
            acoustid_matches: Vec::new(),
            delete_original_after_export: false,
            export_format: crate::export::ExportFormat::Flac,
            cover_art: None,
            cover_tex: None,
            export_done: None,
            wave_zoom: 1.0,
            wave_scroll: 0.0,
            repair_mode: false,
            #[cfg(feature = "capture")]
            player: None,
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Keep the UI repainting while recording (meter) or playing (progress).
        #[cfg(feature = "capture")]
        if self.recorder.is_some() || self.player.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
        // Drop a finished player so the button flips back to "Play".
        #[cfg(feature = "capture")]
        if self.player.as_ref().map(|p| p.is_finished()).unwrap_or(false) {
            self.player = None;
        }

        // Poll a pending MusicBrainz lookup. When it returns, use the track
        // lengths to place the breaks (snapped to detected gaps) and set the
        // titles - count and positions come from the known release.
        if let Some(rx) = &self.mb_pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.mb_pending = None;
                    match result {
                        Ok(tracks) => self.apply_lookup(tracks),
                        Err(e) => self.status = format!("Lookup failed: {e}"),
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.mb_pending = None;
                    self.status = "Lookup thread ended unexpectedly.".into();
                }
            }
        }

        // Poll a pending cover-art fetch.
        if let Some(rx) = &self.cover_pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.cover_pending = None;
                    match result {
                        Ok(bytes) => {
                            self.status = format!("Cover art loaded ({} KB).", bytes.len() / 1024);
                            self.cover_art = Some(bytes);
                            self.cover_tex = None; // force thumbnail rebuild
                        }
                        Err(_) => {
                            // Make the miss visible so it's clear it's "no art
                            // on MusicBrainz for this album", not a broken fetch.
                            self.status =
                                "No cover art found online - use Load from file to add your own."
                                    .into();
                        }
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(150));
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => self.cover_pending = None,
            }
        }

        // Poll a pending AcoustID identification.
        if let Some(rx) = &self.acoustid_pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.acoustid_pending = None;
                    match result {
                        Ok(matches) => {
                            if matches.is_empty() {
                                self.status = "No AcoustID match found for that clip.".into();
                            } else {
                                self.status = format!("Found {} match(es) - pick the album.", matches.len());
                            }
                            self.acoustid_matches = matches;
                        }
                        Err(e) => self.status = format!("Identify failed: {e}"),
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.acoustid_pending = None;
                    self.status = "Identify thread ended unexpectedly.".into();
                }
            }
        }

        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("VinylForge");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Collection, "Collection");
                ui.selectable_value(&mut self.tab, Tab::Record, "Record");
                ui.selectable_value(&mut self.tab, Tab::Split, "Split Tracks");
                ui.selectable_value(&mut self.tab, Tab::Cleanup, "Cleanup Audio");
            });
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Collection => self.collection_tab(ui),
            Tab::Record => self.record_tab(ui),
            Tab::Split => self.split_tab(ui),
            Tab::Cleanup => self.cleanup_tab(ui),
        });

        self.show_export_done(ctx);
    }
}

impl App {
    /// The "finished" modal: a centered window over a dimmed backdrop with the
    /// result, an Open folder button, and OK to dismiss.
    fn show_export_done(&mut self, ctx: &egui::Context) {
        let Some(done) = &self.export_done else { return };
        // Dim the rest of the UI so the dialog reads as modal.
        let screen = ctx.screen_rect();
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::new("export_done_dim"),
        ))
        .rect_filled(screen, 0.0, egui::Color32::from_black_alpha(130));

        let mut dismiss = false;
        let mut open_folder: Option<PathBuf> = None;
        egui::Window::new(&done.title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(&done.summary);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if let Some(folder) = &done.folder {
                        if ui.button("Open folder").clicked() {
                            open_folder = Some(folder.clone());
                        }
                    }
                    if ui.button("OK").clicked() {
                        dismiss = true;
                    }
                });
            });

        if let Some(folder) = open_folder {
            open_in_file_manager(&folder);
            dismiss = true;
        }
        if dismiss {
            self.export_done = None;
        }
    }

    /// Load the saved catalogue from SQLite at startup. A missing or empty
    /// database just yields an empty collection; a read error is reported but
    /// never fatal.
    fn load_from_disk(&mut self) {
        match crate::db::open(&self.db_path).and_then(|conn| crate::db::load(&conn)) {
            Ok(coll) => {
                let n = coll.albums.len();
                self.collection = coll;
                if n > 0 {
                    self.status = format!("Loaded {n} album(s) from your collection.");
                }
            }
            Err(e) => {
                self.status = format!("Couldn't load collection: {e}");
            }
        }
    }

    /// Write the whole catalogue back to SQLite. Called after every change so
    /// nothing is lost on exit.
    fn persist(&mut self) {
        match crate::db::open(&self.db_path) {
            Ok(mut conn) => {
                if let Err(e) = crate::db::save(&mut conn, &self.collection) {
                    self.status = format!("Save failed: {e}");
                }
            }
            Err(e) => {
                self.status = format!("Save failed: {e}");
            }
        }
    }

    /// Decode `cover_art` bytes into an egui texture for preview, once. A decode
    /// failure leaves `cover_tex` None (the art still exports fine as raw bytes).
    fn ensure_cover_tex(&mut self, ctx: &egui::Context) {
        if self.cover_tex.is_some() {
            return;
        }
        let Some(bytes) = &self.cover_art else { return };
        if let Ok(img) = image::load_from_memory(bytes) {
            let rgba = img.to_rgba8();
            let (w, h) = (rgba.width() as usize, rgba.height() as usize);
            let color = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
            let tex = ctx.load_texture("cover_art", color, egui::TextureOptions::LINEAR);
            self.cover_tex = Some(tex);
        }
    }

    /// Capture the current cleanup + split state as a Recording and file it
    /// under its album (matched by artist+title, else created). Non-destructive:
    /// stores the edit list and track breaks, not a second copy of the audio.
    fn save_to_collection(&mut self) {
        let (Some(path), Some(buf)) = (self.cleanup_path.clone(), self.cleanup_buf.clone()) else {
            self.status = "Load a recording in the Cleanup tab first.".into();
            return;
        };
        let edits = self.composed_edits();
        let tracks: Vec<crate::engine::TrackBreak> = self
            .split_tracks
            .iter()
            .map(|t| crate::engine::TrackBreak { start_frame: t.start, title: t.title.clone() })
            .collect();

        let artist = self.album_artist.trim().to_string();
        let title = self.album_title.trim().to_string();
        let year = self.album_year.trim().parse::<u32>().ok();

        // Find or create the album (only match when there's a real title).
        let existing_album = self
            .collection
            .albums
            .iter()
            .find(|a| {
                !title.is_empty()
                    && a.artist.eq_ignore_ascii_case(&artist)
                    && a.title.eq_ignore_ascii_case(&title)
            })
            .map(|a| a.id);
        let album_id = match existing_album {
            Some(id) => id,
            None => {
                let id = self.collection.alloc_id();
                self.collection.albums.push(Album {
                    id,
                    artist: artist.clone(),
                    title: title.clone(),
                    year,
                    is_single: false,
                    cover_art: None,
                    recording_ids: Vec::new(),
                });
                id
            }
        };

        // Reuse the recording for this source file if we already have one.
        let rec_pos = self.collection.recordings.iter().position(|r| r.source_path == path);
        let rec_id = match rec_pos {
            Some(i) => {
                let r = &mut self.collection.recordings[i];
                r.edits = edits;
                r.tracks = tracks;
                r.sample_rate = buf.sample_rate;
                r.channel_count = buf.channel_count();
                r.frame_count = buf.frame_count();
                r.id
            }
            None => {
                let id = self.collection.alloc_id();
                let mut rec = crate::engine::Recording::new(id, path.clone(), &buf);
                rec.edits = edits;
                rec.tracks = tracks;
                self.collection.recordings.push(rec);
                id
            }
        };

        if let Some(a) = self.collection.albums.iter_mut().find(|a| a.id == album_id) {
            if !a.recording_ids.contains(&rec_id) {
                a.recording_ids.push(rec_id);
            }
        }
        self.persist();
        let label = if title.is_empty() { "(untitled album)".into() } else { format!("{artist} - {title}") };
        self.status = format!("Saved to collection: {label} ({} track breaks).", self.split_tracks.len());
    }

    /// Reopen a saved recording: load its source audio, restore its edits and
    /// track breaks, and jump to the Split tab ready to re-export.
    fn open_recording(&mut self, rec_id: u64) {
        let Some(rec) = self.collection.recording(rec_id).cloned() else {
            return;
        };
        let buf = match crate::import::read_audio(&rec.source_path) {
            Ok(b) => b,
            Err(e) => {
                self.status = format!(
                    "Couldn't open {} - the file may have moved or been deleted. ({e})",
                    rec.source_path.display()
                );
                return;
            }
        };

        // Restore track breaks (with their titles) over the loaded audio.
        let mut starts: Vec<usize> = rec.tracks.iter().map(|t| t.start_frame).collect();
        starts.sort_unstable();
        starts.dedup();
        if starts.first() != Some(&0) {
            starts.insert(0, 0);
        }
        let titles: std::collections::HashMap<usize, String> =
            rec.tracks.iter().map(|t| (t.start_frame, t.title.clone())).collect();
        let mut built = crate::tracks::starts_to_tracks(&starts, buf.frame_count());
        for (i, tr) in built.iter_mut().enumerate() {
            tr.title = titles
                .get(&tr.start)
                .cloned()
                .unwrap_or_else(|| format!("Track {:02}", i + 1));
        }
        self.split_tracks = built;

        // Restore edits as the committed list; clear the live toggles so they
        // don't double-apply on top of the baked-in edits.
        self.cleanup_edits = rec.edits.clone();
        self.hum_on = false;
        self.rumble_on = false;
        self.hiss_on = false;
        self.decrackle_on = false;
        self.eq_gains = [0.0; 5];

        self.cleanup_path = Some(rec.source_path.clone());
        self.rebuild_render(&buf);
        self.cleanup_buf = Some(buf);

        // Pull the album metadata back into the form.
        if let Some(a) = self.collection.albums.iter().find(|a| a.recording_ids.contains(&rec_id)) {
            self.album_artist = a.artist.clone();
            self.album_title = a.title.clone();
            self.album_year = a.year.map(|y| y.to_string()).unwrap_or_default();
        }

        self.tab = Tab::Split;
        self.status = format!("Opened {} - edits and track breaks restored.", rec.source_path.display());
    }

    /// The visible frame window [start, end) for the split waveform, from the
    /// current zoom and scroll.
    fn wave_view(&self, frames: usize) -> (usize, usize) {
        if frames == 0 {
            return (0, 0);
        }
        let zoom = self.wave_zoom.max(1.0);
        let view_len = ((frames as f32 / zoom).round() as usize).max(1).min(frames);
        let max_start = frames - view_len;
        let start = (self.wave_scroll.clamp(0.0, 1.0) * max_start as f32).round() as usize;
        (start, start + view_len)
    }

    /// Shared zoom/scroll row for a waveform (Fit resets).
    fn wave_zoom_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Zoom:");
            ui.add(
                egui::Slider::new(&mut self.wave_zoom, 1.0..=64.0)
                    .logarithmic(true)
                    .suffix("x"),
            );
            if self.wave_zoom > 1.0 {
                ui.label("scroll:");
                ui.add(egui::Slider::new(&mut self.wave_scroll, 0.0..=1.0).show_value(false));
            }
            if ui.small_button("Fit").clicked() {
                self.wave_zoom = 1.0;
                self.wave_scroll = 0.0;
            }
        });
    }

    /// Repair a pop near `center` by AR interpolation, stored as a
    /// non-destructive ClickRepair edit. Finds the sharpest local spike within
    /// a small search window and interpolates a short span over it.
    fn manual_repair_at(&mut self, center: usize) {
        let Some(buf) = self.cleanup_buf.clone() else { return };
        let sr = buf.sample_rate as f32;
        let search = ((0.002 * sr) as usize).max(16); // +/- 2 ms
        let len = ((0.0015 * sr) as usize).max(8); // ~1.5 ms span
        let ch0 = buf.channel(0);
        let lo = center.saturating_sub(search);
        let hi = (center + search).min(ch0.len());
        if hi <= lo + 2 {
            return;
        }
        // Sharpest sample = largest deviation from the line through its neighbours.
        let mut peak = center.min(ch0.len().saturating_sub(2)).max(1);
        let mut best = -1.0f32;
        for i in lo.max(1)..hi.min(ch0.len() - 1) {
            let d = (ch0[i] - 0.5 * (ch0[i - 1] + ch0[i + 1])).abs();
            if d > best {
                best = d;
                peak = i;
            }
        }
        let start = peak.saturating_sub(len / 2);
        let n_ch = buf.channel_count();
        let mut replacement: Vec<Option<Vec<f32>>> = vec![None; n_ch];
        for ch in 0..n_ch {
            let x = buf.channel(ch);
            if start + len <= x.len() {
                replacement[ch] = Some(crate::declick::repair_region(x, start, len, 16));
            }
        }
        self.cleanup_edits.push(Edit::ClickRepair { start, replacement });
        self.click_marks.push(start);
        self.rebuild_render(&buf);
        self.status = format!("Repaired a pop near {:.2}s.", start as f32 / sr);
    }

    fn collection_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Collection");
        let mut dirty = false;
        ui.horizontal(|ui| {
            ui.label("Artist:");
            ui.text_edit_singleline(&mut self.new_artist);
            ui.label("Title:");
            ui.text_edit_singleline(&mut self.new_title);
            if ui.button("Add album").clicked() && !self.new_title.is_empty() {
                let id = self.collection.alloc_id();
                self.collection.albums.push(Album {
                    id,
                    artist: std::mem::take(&mut self.new_artist),
                    title: std::mem::take(&mut self.new_title),
                    year: None,
                    is_single: false,
                    cover_art: None,
                    recording_ids: Vec::new(),
                });
                self.status = format!("Added album (id {id}).");
                dirty = true;
            }
        });
        ui.separator();
        let mut remove: Option<u64> = None;
        let mut open: Option<u64> = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            if self.collection.albums.is_empty() {
                ui.label("No albums yet. Add one above, or save a rip from the Split tab and it lands here.");
            }
            for album in &self.collection.albums {
                ui.horizontal(|ui| {
                    let year = album.year.map(|y| format!(" ({y})")).unwrap_or_default();
                    ui.strong(format!("{} - {}{year}", album.artist, album.title));
                    if ui.small_button("Remove").clicked() {
                        remove = Some(album.id);
                    }
                });
                // The recordings (sides) filed under this album, each reopenable.
                for &rid in &album.recording_ids {
                    if let Some(rec) = self.collection.recording(rid) {
                        ui.horizontal(|ui| {
                            ui.add_space(16.0);
                            let name = rec
                                .source_path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| format!("recording {rid}"));
                            let secs = rec.frame_count as f32 / rec.sample_rate.max(1) as f32;
                            let n_tracks = rec.tracks.len().max(1);
                            ui.label(format!(
                                "{name}  ·  {:.0}:{:02}  ·  {n_tracks} track(s)",
                                (secs as u32) / 60,
                                (secs as u32) % 60
                            ));
                            if ui.small_button("Open").clicked() {
                                open = Some(rid);
                            }
                        });
                    }
                }
                ui.add_space(4.0);
            }
        });
        if let Some(id) = remove {
            // Drop the album and any recordings only it referenced.
            self.collection.albums.retain(|a| a.id != id);
            let still_used: std::collections::HashSet<u64> = self
                .collection
                .albums
                .iter()
                .flat_map(|a| a.recording_ids.iter().copied())
                .collect();
            self.collection.recordings.retain(|r| still_used.contains(&r.id));
            self.status = "Removed album.".into();
            dirty = true;
        }
        ui.separator();
        ui.weak(format!("Saved to {}", self.db_path.display()));

        if dirty {
            self.persist();
        }
        // Do the reopen after the UI borrow of the collection is released.
        if let Some(rid) = open {
            self.open_recording(rid);
        }
    }

    fn record_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Record");

        #[cfg(feature = "capture")]
        {
            egui::ComboBox::from_label("Input device")
                .selected_text(
                    self.selected_device
                        .clone()
                        .unwrap_or_else(|| "System default".into()),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.selected_device, None, "System default");
                    for d in &self.devices {
                        ui.selectable_value(
                            &mut self.selected_device,
                            Some(d.name.clone()),
                            &d.name,
                        );
                    }
                });

            ui.horizontal(|ui| {
                ui.label("Sample rate:");
                for sr in [44_100u32, 48_000, 96_000] {
                    ui.selectable_value(&mut self.sample_rate, sr, format!("{sr}"));
                }
            });
            ui.horizontal(|ui| {
                ui.label("Channels:");
                ui.selectable_value(&mut self.channels, 1, "Mono");
                ui.selectable_value(&mut self.channels, 2, "Stereo");
            });

            ui.separator();

            // Level meter: map -60..0 dBFS to a 0..1 bar.
            let frac = ((self.level_db + 60.0) / 60.0).clamp(0.0, 1.0);
            ui.add(egui::ProgressBar::new(frac).text(format!("{:>6.1} dBFS", self.level_db)));

            ui.horizontal(|ui| {
                ui.checkbox(&mut self.monitor_on, "Monitor input");
                ui.label("(hear it while recording - slight latency; set before pressing Record)");
            });

            ui.horizontal(|ui| {
                if self.recorder.is_none() {
                    if ui.button("Record").clicked() {
                        let cfg = crate::capture::RecordConfig {
                            device_name: self.selected_device.clone(),
                            sample_rate: self.sample_rate,
                            channels: self.channels,
                            monitor: self.monitor_on,
                            ..Default::default()
                        };
                        match crate::capture::Recorder::start(cfg) {
                            Ok(r) => {
                                self.recorder = Some(r);
                                self.status = "Recording...".into();
                            }
                            Err(e) => self.status = format!("Record failed: {e}"),
                        }
                    }
                } else if ui.button("Stop").clicked() {
                    if let Some(r) = self.recorder.take() {
                        let buf = r.finish();
                        self.status = save_capture(&buf);
                    }
                }
            });

            // Pump the recorder each frame for level + auto-stop.
            if let Some(r) = self.recorder.as_mut() {
                let (db, auto_stop) = r.poll();
                self.level_db = db;
                if auto_stop {
                    if let Some(r) = self.recorder.take() {
                        let buf = r.finish();
                        self.status = format!("Needle lifted. {}", save_capture(&buf));
                    }
                }
            }
        }

        #[cfg(not(feature = "capture"))]
        {
            ui.label("(built without the capture feature)");
        }
    }

    /// Build the full non-destructive edit list for the loaded recording from
    /// the current cleanup settings: click repairs, then filters (hum, rumble,
    /// EQ, hiss), then decrackle. Rendered on demand for play/save.
    fn composed_edits(&self) -> Vec<Edit> {
        let mut v = self.cleanup_edits.clone();
        if self.hum_on {
            v.push(Edit::Filter {
                range: None,
                spec: FilterSpec::Hum { mains_hz: self.hum_hz, harmonics: 4, strength: 1.0 },
            });
        }
        if self.rumble_on {
            v.push(Edit::Filter {
                range: None,
                spec: FilterSpec::Rumble { cutoff_hz: self.rumble_hz },
            });
        }
        for (i, &g) in self.eq_gains.iter().enumerate() {
            if g.abs() > 0.05 {
                v.push(Edit::Filter {
                    range: None,
                    spec: FilterSpec::EqBand { freq_hz: EQ_FREQS[i], gain_db: g, q: 1.0 },
                });
            }
        }
        if self.hiss_on {
            v.push(Edit::Filter {
                range: None,
                spec: FilterSpec::Hiss { amount: self.hiss_amount },
            });
        }
        if self.decrackle_on {
            v.push(Edit::Decrackle { strength: self.decrackle_strength });
        }
        v
    }

    /// Re-render the cleaned output from the current settings (if a file is
    /// loaded), for Play cleaned / Save.
    fn rebuild_render(&mut self, buf: &AudioBuffer) {
        let edits = self.composed_edits();
        self.rendered = Some(render(buf, &edits));
    }

    fn cleanup_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Cleanup Audio");

        // --- load a recording ---
        ui.horizontal(|ui| {
            if ui.button("Open audio...").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Audio", crate::import::IMPORT_EXTENSIONS)
                    .set_directory("recordings")
                    .pick_file()
                {
                    match crate::import::read_audio(&path) {
                        Ok(buf) => {
                            self.status = format!(
                                "Loaded {} ({:.1}s, {} Hz, {} ch)",
                                path.display(),
                                buf.duration_secs(),
                                buf.sample_rate,
                                buf.channel_count()
                            );
                            self.cleanup_buf = Some(buf);
                            self.cleanup_path = Some(path);
                            self.cleanup_edits.clear();
                            self.cleanup_report = None;
                            self.rendered = None;
                            self.click_marks.clear();
                        }
                        Err(e) => self.status = format!("Open failed: {e}"),
                    }
                }
            }
            if let Some(p) = &self.cleanup_path {
                ui.label(
                    p.file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
            } else {
                ui.label("No file loaded.");
            }
        });

        let Some(buf) = self.cleanup_buf.clone() else {
            ui.separator();
            ui.label("Open a recorded WAV to scan and clean it.");
            return;
        };

        ui.separator();

        // --- waveform ---
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.repair_mode, "Manual repair");
            ui.weak("when on, click a pop on the waveform to fix it (zoom in first for accuracy)");
        });
        self.wave_zoom_controls(ui);
        let (vstart, vend) = self.wave_view(buf.frame_count());
        let marks = self.click_marks.clone();
        let wave = draw_waveform(ui, &buf, &marks, false, Some((vstart, vend)));
        if self.repair_mode && wave.clicked() {
            if let Some(pos) = wave.interact_pointer_pos() {
                let frac = ((pos.x - wave.rect.left()) / wave.rect.width()).clamp(0.0, 1.0);
                let frame = vstart + (frac * (vend - vstart) as f32) as usize;
                self.manual_repair_at(frame);
            }
        }

        ui.separator();

        // --- scan controls ---
        ui.horizontal(|ui| {
            ui.label("Sensitivity:");
            ui.add(egui::Slider::new(&mut self.sensitivity, 1.0..=5.0).step_by(0.5));
            if ui.button("Scan for clicks").clicked() {
                let settings = DeclickSettings { sensitivity: self.sensitivity, ..Default::default() };
                let (edits, report) = declick(&buf, settings);
                self.click_marks = edits
                    .iter()
                    .filter_map(|e| match e {
                        Edit::ClickRepair { start, .. } => Some(*start),
                        _ => None,
                    })
                    .collect();
                self.status = format!(
                    "Scan: {} clicks, {} samples repaired.",
                    report.clicks_found, report.samples_repaired
                );
                self.cleanup_edits = edits;
                self.cleanup_report = Some(report);
                self.rebuild_render(&buf);
            }
            if let Some(r) = &self.cleanup_report {
                ui.label(format!("{} clicks found", r.clicks_found));
            }
        });

        // --- decrackle (dense surface noise) ---
        ui.horizontal(|ui| {
            let mut changed = ui.checkbox(&mut self.decrackle_on, "Decrackle").changed();
            changed |= ui
                .add_enabled(
                    self.decrackle_on,
                    egui::Slider::new(&mut self.decrackle_strength, 1.0..=5.0)
                        .step_by(0.5)
                        .text("strength"),
                )
                .changed();
            if changed {
                self.rebuild_render(&buf);
                self.status = if self.decrackle_on {
                    format!("Decrackle on (strength {}).", self.decrackle_strength)
                } else {
                    "Decrackle off.".into()
                };
            }
            ui.label("- removes dense surface crackle (keeps the high end)");
        });

        // --- filters: hum, rumble, EQ, hiss ---
        egui::CollapsingHeader::new("Filters").show(ui, |ui| {
            let mut changed = false;
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.hum_on, "Hum notch").changed();
                changed |= ui.selectable_value(&mut self.hum_hz, 60.0, "60 Hz").clicked();
                changed |= ui.selectable_value(&mut self.hum_hz, 50.0, "50 Hz").clicked();
                ui.label("(mains frequency)");
            });
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.rumble_on, "Rumble HP").changed();
                changed |= ui
                    .add_enabled(
                        self.rumble_on,
                        egui::Slider::new(&mut self.rumble_hz, 10.0..=80.0).text("Hz cutoff"),
                    )
                    .changed();
            });
            ui.separator();
            ui.label("EQ (dB)");
            ui.horizontal(|ui| {
                for i in 0..EQ_FREQS.len() {
                    ui.vertical(|ui| {
                        changed |= ui
                            .add(
                                egui::Slider::new(&mut self.eq_gains[i], -12.0..=12.0)
                                    .vertical()
                                    .show_value(false),
                            )
                            .changed();
                        ui.label(EQ_LABELS[i]);
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut self.hiss_on, "Hiss reduction").changed();
                changed |= ui
                    .add_enabled(
                        self.hiss_on,
                        egui::Slider::new(&mut self.hiss_amount, 0.0..=1.0).text("amount"),
                    )
                    .changed();
            });
            if changed {
                self.rebuild_render(&buf);
                self.status = "Filters updated.".into();
            }
        });

        // --- monitor + save ---
        #[cfg(feature = "capture")]
        ui.horizontal(|ui| {
            let playing = self.player.is_some();
            if playing {
                if ui.button("Stop").clicked() {
                    self.player = None;
                }
                if let Some(p) = &self.player {
                    ui.add(egui::ProgressBar::new(p.progress()).desired_width(120.0));
                }
            } else {
                if ui.button("Play original").clicked() {
                    match crate::playback::Player::play(&buf) {
                        Ok(p) => self.player = Some(p),
                        Err(e) => self.status = format!("Play failed: {e}"),
                    }
                }
                let can_play_clean = self.rendered.is_some();
                if ui
                    .add_enabled(can_play_clean, egui::Button::new("Play cleaned"))
                    .clicked()
                {
                    if let Some(rendered) = &self.rendered {
                        match crate::playback::Player::play(rendered) {
                            Ok(p) => self.player = Some(p),
                            Err(e) => self.status = format!("Play failed: {e}"),
                        }
                    }
                }
            }

            let can_save = self.rendered.is_some();
            if ui
                .add_enabled(can_save, egui::Button::new("Save cleaned WAV..."))
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("WAV audio", &["wav"])
                    .set_file_name("cleaned.wav")
                    .save_file()
                {
                    if let Some(rendered) = &self.rendered {
                        match crate::wav::write(&path, rendered, crate::wav::WavDepth::Int24) {
                            Ok(()) => self.status = format!("Saved {}", path.display()),
                            Err(e) => self.status = format!("Save failed: {e}"),
                        }
                    }
                }
            }
        });
    }

    /// Apply a MusicBrainz lookup result: place breaks from track lengths
    /// (snapped to detected gaps) and set titles. Falls back to positional
    /// title-fill when the release has no length data.
    fn apply_lookup(&mut self, album: crate::musicbrainz::AlbumLookup) {
        let source = self.rendered.clone().or_else(|| self.cleanup_buf.clone());
        let Some(buf) = source else {
            self.status = "Load a recording in Cleanup first.".into();
            return;
        };
        // Kick off a cover-art fetch in the background. Try the specific
        // release, then fall back to its release group (where art usually lives).
        if !album.release_id.is_empty() && self.cover_pending.is_none() {
            let (tx, rx) = crossbeam_channel::bounded(1);
            let id = album.release_id.clone();
            let rgid = album.release_group_id.clone();
            std::thread::spawn(move || {
                let _ = tx.send(crate::coverart::fetch_front_any(&id, rgid.as_deref()));
            });
            self.cover_pending = Some(rx);
        }
        let tracks = album.tracks;
        let have_lengths = !tracks.is_empty() && tracks.iter().all(|t| t.length_ms.is_some());
        self.album_tracks = tracks;
        if have_lengths {
            // Guess which contiguous block of album tracks is on this side by
            // matching the recording's length.
            let lengths: Vec<u32> =
                self.album_tracks.iter().map(|t| t.length_ms.unwrap()).collect();
            // Match against the MUSIC duration (dead air trimmed), not the raw
            // recording length.
            let settings = crate::tracks::SplitSettings {
                gap_drop_db: self.split_gap_drop_db,
                min_gap_secs: self.split_min_gap,
                ..crate::tracks::SplitSettings::default()
            };
            let (cs, ce) = crate::tracks::content_bounds(&buf, settings);
            let rec_ms = (ce - cs) as f64 / buf.sample_rate as f64 * 1000.0;
            let (start, count) = crate::tracks::best_side(&lengths, rec_ms);
            self.side_start1 = start + 1;
            self.side_count = count.max(1);
            self.place_side(&buf);
            self.status = format!(
                "Album has {} tracks; this side looks like tracks {}-{}. Adjust start/count if wrong; click waveform to add a break, ✕ to remove.",
                self.album_tracks.len(),
                self.side_start1,
                self.side_start1 + self.side_count - 1
            );
        } else {
            let mut filled = 0;
            for (tr, mb) in self.split_tracks.iter_mut().zip(self.album_tracks.iter()) {
                tr.title = mb.title.clone();
                filled += 1;
            }
            self.status = format!(
                "Looked up {} titles (no length data); filled {} of {} detected tracks.",
                self.album_tracks.len(),
                filled,
                self.split_tracks.len()
            );
        }
    }

    /// Place the breaks for the currently-selected side (album_tracks subset
    /// [side_start1-1 .. +side_count]) by their durations, titling each.
    fn place_side(&mut self, buf: &AudioBuffer) {
        use crate::tracks::{
            candidate_gaps, content_bounds, place_by_durations, starts_to_tracks, SplitSettings,
        };
        let n = self.album_tracks.len();
        if n == 0 {
            return;
        }
        let start = (self.side_start1.saturating_sub(1)).min(n - 1);
        let count = self.side_count.clamp(1, n - start);
        let subset = &self.album_tracks[start..start + count];
        let lengths: Vec<u32> = subset.iter().map(|t| t.length_ms.unwrap_or(0)).collect();
        let settings = SplitSettings {
            gap_drop_db: self.split_gap_drop_db,
            min_gap_secs: self.split_min_gap,
            ..SplitSettings::default()
        };
        // Trim leading/trailing silence so dead air doesn't skew placement, and
        // so the first/last tracks don't carry it.
        let (cs, ce) = content_bounds(buf, settings);
        let gaps = candidate_gaps(buf, settings);
        let starts = place_by_durations(buf, &lengths, &gaps, cs, ce);
        let mut built = starts_to_tracks(&starts, ce);
        for (i, tr) in built.iter_mut().enumerate() {
            if let Some(mb) = subset.get(i) {
                tr.title = mb.title.clone();
            }
        }
        self.split_tracks = built;
    }

    /// Rebuild the track list from a set of start frames, preserving existing
    /// titles where a start is unchanged. Used by manual break add/remove.
    fn rebuild_tracks(&mut self, mut starts: Vec<usize>, total: usize) {
        starts.sort_unstable();
        starts.dedup();
        if starts.first() != Some(&0) {
            starts.insert(0, 0);
        }
        let old: std::collections::HashMap<usize, String> = self
            .split_tracks
            .iter()
            .map(|t| (t.start, t.title.clone()))
            .collect();
        let mut built = crate::tracks::starts_to_tracks(&starts, total);
        for (i, tr) in built.iter_mut().enumerate() {
            if let Some(title) = old.get(&tr.start) {
                tr.title = title.clone();
            } else {
                tr.title = format!("Track {:02}", i + 1);
            }
        }
        self.split_tracks = built;
    }

    fn split_tab(&mut self, ui: &mut egui::Ui) {
        use crate::tracks::{detect_breaks, slice_track, starts_to_tracks, SplitSettings};
        ui.heading("Split Tracks");

        // Operate on the cleaned result if there is one, else the loaded file.
        let source = self.rendered.clone().or_else(|| self.cleanup_buf.clone());
        let Some(buf) = source else {
            ui.label("Load a recording in the Cleanup Audio tab first.");
            return;
        };

        // Resolve the AcoustID key once for all identify actions this frame.
        let configured_key = crate::acoustid::app_key();
        let effective_key = if !configured_key.is_empty() {
            configured_key.clone()
        } else {
            self.acoustid_key.clone()
        };

        // Album-level metadata applied to every track.
        ui.horizontal(|ui| {
            ui.label("Artist:");
            ui.text_edit_singleline(&mut self.album_artist);
            ui.label("Album:");
            ui.text_edit_singleline(&mut self.album_title);
            ui.label("Year:");
            ui.add(egui::TextEdit::singleline(&mut self.album_year).desired_width(50.0));
        });

        // Cover art: auto-fetched on lookup, or load your own. Embedded on export.
        ui.horizontal(|ui| {
            ui.label("Cover art:");
            match &self.cover_art {
                Some(b) => {
                    ui.label(format!("✓ {} KB", b.len() / 1024));
                    if ui.small_button("Clear").clicked() {
                        self.cover_art = None;
                        self.cover_tex = None;
                    }
                }
                None if self.cover_pending.is_some() => {
                    ui.label("fetching...");
                    ui.spinner();
                }
                None => {
                    ui.label("none");
                }
            }
            if ui.button("Load from file...").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Image", &["jpg", "jpeg", "png"])
                    .pick_file()
                {
                    match std::fs::read(&path) {
                        Ok(b) => {
                            self.status = format!("Cover art set ({} KB).", b.len() / 1024);
                            self.cover_art = Some(b);
                            self.cover_tex = None;
                        }
                        Err(e) => self.status = format!("Couldn't read image: {e}"),
                    }
                }
            }
        });

        // (Cover thumbnail is shown beside the track list further down.)
        self.ensure_cover_tex(ui.ctx());

        // Detection tuning: gap depth (how far below the music a dip must go)
        // and the minimum gap length. Real records need these adjustable.
        ui.horizontal(|ui| {
            ui.add(
                egui::Slider::new(&mut self.split_gap_drop_db, 6.0..=40.0)
                    .text("gap depth (dB below music)"),
            );
            ui.add(egui::Slider::new(&mut self.split_min_gap, 0.3..=5.0).text("min gap (s)"));
        });

        ui.horizontal(|ui| {
            if ui.button("Detect tracks").clicked() {
                let settings = SplitSettings {
                    gap_drop_db: self.split_gap_drop_db,
                    min_gap_secs: self.split_min_gap,
                    ..SplitSettings::default()
                };
                // Trim leading/trailing dead air, then keep only breaks inside
                // the music content so the run-out doesn't become fake tracks.
                let (cs, ce) = crate::tracks::content_bounds(&buf, settings);
                let mut starts: Vec<usize> = detect_breaks(&buf, settings)
                    .into_iter()
                    .filter(|&s| s > cs && s < ce)
                    .collect();
                starts.insert(0, cs);
                self.split_tracks = starts_to_tracks(&starts, ce);
                self.status = if self.split_tracks.len() <= 1 {
                    "Detected 1 track - lower the gap depth if the record has more songs."
                        .into()
                } else {
                    format!("Detected {} tracks.", self.split_tracks.len())
                };
            }
            if ui.button("One track (whole side)").clicked() {
                let (cs, ce) = crate::tracks::content_bounds(&buf, SplitSettings::default());
                self.split_tracks = starts_to_tracks(&[cs], ce);
            }
            // Online lookup (MusicBrainz) on a background thread: fetches the
            // track listing + lengths and places the breaks from them.
            let can_lookup = !self.album_artist.trim().is_empty()
                && !self.album_title.trim().is_empty()
                && self.mb_pending.is_none();
            if ui
                .add_enabled(can_lookup, egui::Button::new("Lookup & place tracks"))
                .clicked()
            {
                let (tx, rx) = crossbeam_channel::bounded(1);
                let artist = self.album_artist.clone();
                let album = self.album_title.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(crate::musicbrainz::lookup_album(&artist, &album));
                });
                self.mb_pending = Some(rx);
                self.status = "Looking up track listing...".into();
            }
            if self.mb_pending.is_some() {
                ui.spinner();
            }
        });

        // Identify the side by sound (AcoustID). Fingerprints the first ~2 min
        // (track 1) and returns the song + the albums it's on, to pick from.
        ui.horizontal(|ui| {
            // Only show the paste field if no key is configured (const/env/file).
            if configured_key.is_empty() {
                ui.label("AcoustID key:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.acoustid_key)
                        .desired_width(180.0)
                        .hint_text("paste your key"),
                );
            }
            let can = !effective_key.trim().is_empty() && self.acoustid_pending.is_none();
            if ui
                .add_enabled(can, egui::Button::new("Identify by sound"))
                .clicked()
            {
                // Identify the first track if the side is already split (so we
                // send one song's duration); otherwise the whole loaded audio
                // (right for a single-song file).
                let clip = match self.split_tracks.first() {
                    Some(t) => crate::tracks::slice_track(&buf, t),
                    None => buf.clone(),
                };
                match crate::fingerprint::acoustid_fingerprint(&clip, 120.0) {
                    Ok((fp, dur)) => {
                        let (tx, rx) = crossbeam_channel::bounded(1);
                        let key = effective_key.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::acoustid::lookup(&key, &fp, dur));
                        });
                        self.acoustid_pending = Some(rx);
                        self.status = "Identifying by sound...".into();
                    }
                    Err(e) => self.status = format!("Fingerprint failed: {e}"),
                }
            }
            if self.acoustid_pending.is_some() {
                ui.spinner();
            }
        });

        // AcoustID results: pick the album to fill artist/album.
        if !self.acoustid_matches.is_empty() {
            let matches = self.acoustid_matches.clone();
            let mut pick: Option<(String, String)> = None;
            egui::ScrollArea::vertical().max_height(110.0).id_source("acoustid").show(ui, |ui| {
                for m in &matches {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{} — {}:", m.title, m.artist));
                        for album in &m.albums {
                            if ui.small_button(album).clicked() {
                                pick = Some((m.artist.clone(), album.clone()));
                            }
                        }
                    });
                }
            });
            if let Some((artist, album)) = pick {
                self.album_artist = artist;
                self.album_title = album;
                self.acoustid_matches.clear();
                self.status = format!("Set to \"{}\". Now click Lookup & place tracks.", self.album_title);
            }
        }

        // Side selector: which contiguous block of the looked-up album is on
        // this recorded side (a vinyl side is only part of the album).
        if !self.album_tracks.is_empty() {
            let n = self.album_tracks.len();
            ui.horizontal(|ui| {
                ui.label(format!("Album: {n} tracks. This side ="));
                let mut changed = false;
                ui.label("start #");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.side_start1).clamp_range(1..=n))
                    .changed();
                ui.label("count");
                let max_count = n - (self.side_start1.saturating_sub(1)).min(n - 1);
                changed |= ui
                    .add(egui::DragValue::new(&mut self.side_count).clamp_range(1..=max_count))
                    .changed();
                if changed {
                    self.place_side(&buf);
                    self.status =
                        format!("Using tracks {}-{}.", self.side_start1, self.side_start1 + self.side_count - 1);
                }
            });
        }

        // Zoom / scroll controls for precise break placement.
        self.wave_zoom_controls(ui);

        // Waveform with track-break lines. Click it to add a break.
        let (vstart, vend) = self.wave_view(buf.frame_count());
        let marks: Vec<usize> = self.split_tracks.iter().map(|t| t.start).collect();
        let wave = draw_waveform(ui, &buf, &marks, true, Some((vstart, vend)));
        if wave.clicked() {
            if let Some(pos) = wave.interact_pointer_pos() {
                let frac = ((pos.x - wave.rect.left()) / wave.rect.width()).clamp(0.0, 1.0);
                // Map the click into the visible window, not the whole side.
                let frame = vstart + (frac * (vend - vstart) as f32) as usize;
                let mut starts: Vec<usize> = self.split_tracks.iter().map(|t| t.start).collect();
                starts.push(frame);
                self.rebuild_tracks(starts, buf.frame_count());
                self.status = "Added a break - click the waveform again to add more.".into();
            }
        }
        ui.label("Click the waveform to add a break; use ✕ to remove one. Zoom in for precise placement.");

        ui.separator();

        // Editable track list. ✕ removes that break (merges into the previous
        // track). Collect the removal and apply it after the loop.
        let sr = buf.sample_rate as f32;
        let mut remove_start: Option<usize> = None;
        let mut identify_index: Option<usize> = None;
        let identify_enabled = !effective_key.trim().is_empty() && self.acoustid_pending.is_none();
        // Cheap handle clone so the cover can render beside the track list
        // without tangling with the mutable borrow of split_tracks.
        let cover_tex = self.cover_tex.clone();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                    for (i, t) in self.split_tracks.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{:02}", i + 1));
                            ui.add(egui::TextEdit::singleline(&mut t.title).desired_width(220.0));
                            let dur = (t.end.saturating_sub(t.start)) as f32 / sr;
                            ui.label(format!("{:>2}:{:02}", (dur as u32) / 60, (dur as u32) % 60));
                            // Identify this one track by sound.
                            if ui
                                .add_enabled(identify_enabled, egui::Button::new("🔎").small())
                                .on_hover_text("Identify this track by sound")
                                .clicked()
                            {
                                identify_index = Some(i);
                            }
                            // Can't remove the very first break (track 1 starts at 0).
                            if i > 0 && ui.small_button("✕").clicked() {
                                remove_start = Some(t.start);
                            }
                        });
                    }
                });
            });
            // Cover thumbnail, pushed to the right edge - confirm it's correct
            // without pushing the list down.
            if let Some(tex) = &cover_tex {
                let size = tex.size_vec2();
                let scale = 150.0 / size.x.max(size.y).max(1.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                    ui.add(egui::Image::new(tex).fit_to_exact_size(size * scale));
                });
            }
        });
        if let Some(i) = identify_index {
            if let Some(t) = self.split_tracks.get(i) {
                let clip = slice_track(&buf, t);
                match crate::fingerprint::acoustid_fingerprint(&clip, 120.0) {
                    Ok((fp, dur)) => {
                        let (tx, rx) = crossbeam_channel::bounded(1);
                        let key = effective_key.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(crate::acoustid::lookup(&key, &fp, dur));
                        });
                        self.acoustid_pending = Some(rx);
                        self.status = format!("Identifying track {}...", i + 1);
                    }
                    Err(e) => self.status = format!("Fingerprint failed: {e}"),
                }
            }
        }
        if let Some(s) = remove_start {
            let starts: Vec<usize> = self
                .split_tracks
                .iter()
                .map(|t| t.start)
                .filter(|&st| st != s)
                .collect();
            self.rebuild_tracks(starts, buf.frame_count());
            self.status = "Removed a break.".into();
        }

        ui.separator();

        // Export all tracks into a chosen folder, in the chosen format.
        ui.horizontal(|ui| {
            use crate::export::ExportFormat;
            egui::ComboBox::from_id_source("exportfmt")
                .selected_text(self.export_format.label())
                .show_ui(ui, |ui| {
                    for f in [ExportFormat::Flac, ExportFormat::Mp3, ExportFormat::Wav] {
                        ui.selectable_value(&mut self.export_format, f, f.label());
                    }
                });
            if ui
                .add_enabled(!self.split_tracks.is_empty(), egui::Button::new("Export all..."))
                .clicked()
            {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    let year = self.album_year.trim().parse::<u32>().ok();
                    let total = self.split_tracks.len() as u32;
                    let fmt = self.export_format;
                    let mut ok = 0u32;
                    let mut err = String::new();
                    for (i, t) in self.split_tracks.iter().enumerate() {
                        let track = slice_track(&buf, t);
                        let meta = crate::export::TrackMeta {
                            artist: self.album_artist.clone(),
                            album: self.album_title.clone(),
                            title: t.title.clone(),
                            track_no: (i + 1) as u32,
                            track_total: total,
                            year,
                            art: self.cover_art.clone(),
                        };
                        let fname = format!(
                            "{:02} - {}.{}",
                            i + 1,
                            crate::export::safe_filename(&t.title),
                            fmt.ext()
                        );
                        match crate::export::export(dir.join(&fname), fmt, &track, &meta) {
                            Ok(()) => ok += 1,
                            Err(e) => err = format!(" (last error: {e})"),
                        }
                    }
                    // Only delete the source if EVERY track exported cleanly.
                    let mut extra = String::new();
                    if ok == total && self.delete_original_after_export {
                        if let Some(path) = self.cleanup_path.clone() {
                            match std::fs::remove_file(&path) {
                                Ok(()) => {
                                    extra = " Deleted the original.".into();
                                    self.cleanup_buf = None;
                                    self.cleanup_path = None;
                                    self.rendered = None;
                                }
                                Err(e) => extra = format!(" (could not delete original: {e})"),
                            }
                        }
                    }
                    let summary = format!(
                        "Exported {ok} of {total} tracks as {}.{err}{extra}\n\n{}",
                        fmt.ext().to_uppercase(),
                        dir.display()
                    );
                    self.status = format!("Exported {ok}/{total} {} tracks.", fmt.ext().to_uppercase());
                    self.export_done = Some(ExportDone {
                        title: if ok == total { "Export complete".into() } else { "Export finished with errors".into() },
                        summary,
                        folder: Some(dir),
                    });
                }
            }
            ui.checkbox(
                &mut self.delete_original_after_export,
                "Delete original after export",
            );
        });
        // Single-file image + CUE sheet (for the archival crowd who keep one
        // file per side with a cue of track indices).
        ui.horizontal(|ui| {
            use crate::export::ExportFormat;
            let cue_fmt = match self.export_format {
                ExportFormat::Mp3 => ExportFormat::Mp3,
                _ => self.export_format,
            };
            if ui
                .add_enabled(!self.split_tracks.is_empty(), egui::Button::new("Export side + .cue"))
                .on_hover_text("Write the whole side as one file plus a .cue listing the track start points")
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name(format!(
                        "{}.{}",
                        crate::export::safe_filename(if self.album_title.is_empty() { "side" } else { &self.album_title }),
                        cue_fmt.ext()
                    ))
                    .save_file()
                {
                    let year = self.album_year.trim().parse::<u32>().ok();
                    let meta = crate::export::TrackMeta {
                        artist: self.album_artist.clone(),
                        album: self.album_title.clone(),
                        title: self.album_title.clone(),
                        track_no: 0,
                        track_total: 0,
                        year,
                        art: self.cover_art.clone(),
                    };
                    match crate::export::export(&path, cue_fmt, &buf, &meta) {
                        Ok(()) => {
                            let audio_name = path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            let tracks: Vec<(String, usize)> =
                                self.split_tracks.iter().map(|t| (t.title.clone(), t.start)).collect();
                            let cue = crate::export::build_cue(
                                &audio_name,
                                cue_fmt,
                                &self.album_artist,
                                &self.album_title,
                                &tracks,
                                buf.sample_rate,
                            );
                            let cue_path = path.with_extension("cue");
                            let folder = path.parent().map(|p| p.to_path_buf());
                            match std::fs::write(&cue_path, cue) {
                                Ok(()) => {
                                    self.status = format!("Wrote {} + .cue", audio_name);
                                    self.export_done = Some(ExportDone {
                                        title: "Side + cue exported".into(),
                                        summary: format!(
                                            "Wrote {audio_name} and {} track points in {}",
                                            self.split_tracks.len(),
                                            cue_path.display()
                                        ),
                                        folder,
                                    });
                                }
                                Err(e) => self.status = format!("Audio written, but cue failed: {e}"),
                            }
                        }
                        Err(e) => self.status = format!("Side export failed: {e}"),
                    }
                }
            }
            ui.weak("One file per side + a .cue of track start points.");
        });
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.cleanup_path.is_some(), egui::Button::new("Save to Collection"))
                .on_hover_text("File this rip (edits + track breaks) in your collection so you can reopen and re-export it later")
                .clicked()
            {
                self.save_to_collection();
            }
            ui.weak("Saves edits + track breaks (not a copy of the audio).");
        });
        ui.label("Exports tagged NN - Title files (FLAC/MP3/WAV) with artist/album/track tags + cover art.");
    }
}


/// Paint a waveform (min/max per pixel column) with optional red marks.
///
/// `view` is the visible frame window [start, end); `None` shows the whole
/// buffer. Only the window is drawn, so zooming in shows fine detail.
fn draw_waveform(
    ui: &mut egui::Ui,
    buf: &AudioBuffer,
    marks: &[usize],
    tall_marks: bool,
    view: Option<(usize, usize)>,
) -> egui::Response {
    let desired = egui::vec2(ui.available_width(), 160.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, egui::Color32::from_gray(20));

    let frames = buf.frame_count();
    if frames == 0 {
        return resp;
    }
    let (vstart, vend) = match view {
        Some((a, b)) => {
            let a = a.min(frames.saturating_sub(1));
            let b = b.min(frames).max(a + 1);
            (a, b)
        }
        None => (0, frames),
    };
    let vlen = vend - vstart;
    let cols = rect.width().max(1.0) as usize;
    let mid = rect.center().y;
    let half = rect.height() / 2.0 - 2.0;
    let ch0 = buf.channel(0);

    // Min/max envelope per column across channel 0, over the visible window.
    let line_col = egui::Color32::from_rgb(90, 180, 230);
    for c in 0..cols {
        let s0 = vstart + c * vlen / cols;
        let s1 = (vstart + ((c + 1) * vlen / cols)).max(s0 + 1).min(frames);
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &s in &ch0[s0..s1] {
            lo = lo.min(s);
            hi = hi.max(s);
        }
        if lo.is_finite() {
            let x = rect.left() + c as f32;
            let y0 = mid - hi.clamp(-1.0, 1.0) * half;
            let y1 = mid - lo.clamp(-1.0, 1.0) * half;
            painter.line_segment(
                [egui::pos2(x, y0), egui::pos2(x, y1)],
                egui::Stroke::new(1.0_f32, line_col),
            );
        }
    }

    // Marks: full-height lines for track breaks, short ticks otherwise. Only
    // those inside the visible window are drawn, positioned within it.
    let mark_col = egui::Color32::from_rgb(230, 80, 80);
    let bottom = if tall_marks { rect.bottom() } else { rect.top() + 10.0 };
    for &m in marks {
        if m >= vstart && m < vend {
            let x = rect.left() + ((m - vstart) as f32 / vlen as f32) * rect.width();
            painter.line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, bottom)],
                egui::Stroke::new(1.5_f32, mark_col),
            );
        }
    }
    resp
}

/// Open a folder in the OS file manager (Explorer on Windows, Finder on macOS,
/// xdg-open elsewhere). Best-effort - failure is silent.
fn open_in_file_manager(path: &Path) {
    #[cfg(target_os = "windows")]
    let cmd = ("explorer", path.as_os_str().to_owned());
    #[cfg(target_os = "macos")]
    let cmd = ("open", path.as_os_str().to_owned());
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let cmd = ("xdg-open", path.as_os_str().to_owned());
    let _ = std::process::Command::new(cmd.0).arg(cmd.1).spawn();
}

/// Save a freshly captured buffer to recordings/rec_<epoch>.wav (24-bit) and
/// return a status line with the path. Used by both manual and auto-stop.
#[cfg(feature = "capture")]
fn save_capture(buf: &crate::audio::AudioBuffer) -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = std::path::Path::new("recordings");
    if let Err(e) = std::fs::create_dir_all(dir) {
        return format!("Captured {:.1}s but couldn't make recordings dir: {e}", buf.duration_secs());
    }
    let path = dir.join(format!("rec_{secs}.wav"));
    match crate::wav::write(&path, buf, crate::wav::WavDepth::Int24) {
        Ok(()) => format!(
            "Captured {:.1}s -> {} ({} Hz, {} ch)",
            buf.duration_secs(),
            path.display(),
            buf.sample_rate,
            buf.channel_count()
        ),
        Err(e) => format!("Captured {:.1}s but save failed: {e}", buf.duration_secs()),
    }
}

/// Launch the desktop app.
pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions::default();
    eframe::run_native(
        "VinylForge",
        options,
        Box::new(|_cc| {
            let mut app = App::default();
            app.load_from_disk();
            Box::new(app)
        }),
    )
}
