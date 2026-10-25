//! Tagged track export.
//!
//! Encodes a track to FLAC (lossless archival), MP3 (LAME, for the car/phone),
//! or 24-bit WAV, writing metadata tags - artist, album, title, track number,
//! year, and embedded cover art - so files land in a library correctly
//! labelled. FLAC/metaflac and WAV are pure Rust; MP3 is LAME compiled from
//! source and statically linked, so the exe stays self-contained.

use crate::audio::AudioBuffer;
use anyhow::{anyhow, Result};
use std::path::Path;

/// Output format for a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Flac,
    Mp3,
    Wav,
}

impl ExportFormat {
    pub fn ext(self) -> &'static str {
        match self {
            ExportFormat::Flac => "flac",
            ExportFormat::Mp3 => "mp3",
            ExportFormat::Wav => "wav",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Flac => "FLAC (lossless)",
            ExportFormat::Mp3 => "MP3 320",
            ExportFormat::Wav => "WAV 24-bit",
        }
    }
}

/// Metadata for one exported track. `art` is optional cover-art image bytes
/// (PNG/JPEG), embedded when present.
#[derive(Clone, Debug, Default)]
pub struct TrackMeta {
    pub artist: String,
    pub album: String,
    pub title: String,
    pub track_no: u32,
    pub track_total: u32,
    pub year: Option<u32>,
    pub art: Option<Vec<u8>>,
}

/// Export `buf` to `path` in the given format, tagged with `meta`.
pub fn export(path: impl AsRef<Path>, format: ExportFormat, buf: &AudioBuffer, meta: &TrackMeta) -> Result<()> {
    match format {
        ExportFormat::Flac => export_flac(path, buf, meta),
        ExportFormat::Mp3 => export_mp3(path, buf, meta),
        ExportFormat::Wav => crate::wav::write(path, buf, crate::wav::WavDepth::Int24),
    }
}

/// Encode `buf` to a 24-bit FLAC at `path`, then write `meta` as tags + art.
pub fn export_flac(path: impl AsRef<Path>, buf: &AudioBuffer, meta: &TrackMeta) -> Result<()> {
    let path = path.as_ref();
    encode_flac(path, buf)?;
    write_tags(path, meta)?;
    Ok(())
}

/// Encode `buf` to MP3 (LAME, 320 kbps) at `path` with ID3 tags + art.
pub fn export_mp3(path: impl AsRef<Path>, buf: &AudioBuffer, meta: &TrackMeta) -> Result<()> {
    use mp3lame_encoder::{Bitrate, Builder, FlushNoGap, Id3Tag, InterleavedPcm, Quality};

    let channels = buf.channel_count().clamp(1, 2);
    let mut builder = Builder::new().ok_or_else(|| anyhow!("could not create MP3 encoder"))?;
    builder.set_num_channels(channels as u8).map_err(|e| anyhow!("mp3 channels: {e:?}"))?;
    builder.set_sample_rate(buf.sample_rate).map_err(|e| anyhow!("mp3 rate: {e:?}"))?;
    builder.set_brate(Bitrate::Kbps320).map_err(|e| anyhow!("mp3 brate: {e:?}"))?;
    builder.set_quality(Quality::Best).map_err(|e| anyhow!("mp3 quality: {e:?}"))?;

    let year_s = meta.year.map(|y| y.to_string()).unwrap_or_default();
    let id3 = Id3Tag {
        title: meta.title.as_bytes(),
        artist: meta.artist.as_bytes(),
        album: meta.album.as_bytes(),
        album_art: meta.art.as_deref().unwrap_or(&[]),
        year: year_s.as_bytes(),
        comment: b"",
    };
    if id3.is_any_set() {
        builder.set_id3_tag(id3).map_err(|e| anyhow!("mp3 id3: {e:?}"))?;
    }
    let mut encoder = builder.build().map_err(|e| anyhow!("mp3 build: {e:?}"))?;

    // Interleave to i16.
    let inter_f = buf.to_interleaved();
    let samples: Vec<i16> = inter_f
        .iter()
        .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
        .collect();

    let mut out: Vec<u8> = Vec::with_capacity(samples.len());
    encoder
        .encode_to_vec(InterleavedPcm(&samples), &mut out)
        .map_err(|e| anyhow!("mp3 encode: {e:?}"))?;
    encoder
        .flush_to_vec::<FlushNoGap>(&mut out)
        .map_err(|e| anyhow!("mp3 flush: {e:?}"))?;
    std::fs::write(path, &out)?;
    Ok(())
}

/// Encode an AudioBuffer to FLAC (24-bit) using flacenc.
fn encode_flac(path: &Path, buf: &AudioBuffer) -> Result<()> {
    use flacenc::component::BitRepr; // for Stream::write
    use flacenc::error::Verify; // for Encoder::into_verified

    let channels = buf.channel_count();
    let bits = 24usize;
    let full_scale = ((1i64 << (bits - 1)) - 1) as f32;

    // Interleave to i32 at the target bit depth.
    let interleaved_f = buf.to_interleaved();
    let samples: Vec<i32> = interleaved_f
        .iter()
        .map(|&s| (s.clamp(-1.0, 1.0) * full_scale).round() as i32)
        .collect();

    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|e| anyhow!("flac config invalid: {e:?}"))?;
    let source = flacenc::source::MemSource::from_samples(
        &samples,
        channels,
        bits,
        buf.sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| anyhow!("flac encode failed: {e:?}"))?;

    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| anyhow!("flac write failed: {e:?}"))?;
    std::fs::write(path, sink.as_slice())?;
    Ok(())
}

/// Write Vorbis-comment tags into the FLAC file with metaflac (purpose-built
/// for FLAC, reliable across encoders).
fn write_tags(path: &Path, meta: &TrackMeta) -> Result<()> {
    let mut tag = metaflac::Tag::read_from_path(path)?;
    if !meta.artist.is_empty() {
        tag.set_vorbis("ARTIST", vec![meta.artist.clone()]);
    }
    if !meta.album.is_empty() {
        tag.set_vorbis("ALBUM", vec![meta.album.clone()]);
    }
    if !meta.title.is_empty() {
        tag.set_vorbis("TITLE", vec![meta.title.clone()]);
    }
    if meta.track_no > 0 {
        tag.set_vorbis("TRACKNUMBER", vec![meta.track_no.to_string()]);
    }
    if meta.track_total > 0 {
        tag.set_vorbis("TRACKTOTAL", vec![meta.track_total.to_string()]);
    }
    if let Some(y) = meta.year {
        tag.set_vorbis("DATE", vec![y.to_string()]);
    }
    if let Some(art) = &meta.art {
        let mime = image_mime(art);
        tag.add_picture(mime, metaflac::block::PictureType::CoverFront, art.clone());
    }
    tag.save()?;
    Ok(())
}

/// Sniff an image's MIME type from its magic bytes (for the FLAC picture block).
fn image_mime(data: &[u8]) -> &'static str {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else {
        "image/jpeg"
    }
}

/// Build a CUE sheet for a single-file image: one audio file with per-track
/// INDEX points. `tracks` is (title, start_frame) on the file's own timeline.
/// Times are MM:SS:FF with 75 CD frames per second, as the format requires.
pub fn build_cue(
    audio_file_name: &str,
    format: ExportFormat,
    album_artist: &str,
    album_title: &str,
    tracks: &[(String, usize)],
    sample_rate: u32,
) -> String {
    let file_type = match format {
        ExportFormat::Mp3 => "MP3",
        _ => "WAVE", // FLAC/WAV both conventionally declared WAVE
    };
    let mut s = String::new();
    if !album_artist.is_empty() {
        s.push_str(&format!("PERFORMER \"{}\"\n", cue_escape(album_artist)));
    }
    if !album_title.is_empty() {
        s.push_str(&format!("TITLE \"{}\"\n", cue_escape(album_title)));
    }
    s.push_str(&format!("FILE \"{}\" {}\n", cue_escape(audio_file_name), file_type));
    for (i, (title, start)) in tracks.iter().enumerate() {
        s.push_str(&format!("  TRACK {:02} AUDIO\n", i + 1));
        s.push_str(&format!("    TITLE \"{}\"\n", cue_escape(title)));
        if !album_artist.is_empty() {
            s.push_str(&format!("    PERFORMER \"{}\"\n", cue_escape(album_artist)));
        }
        s.push_str(&format!("    INDEX 01 {}\n", frame_to_msf(*start, sample_rate)));
    }
    s
}

/// Convert a sample index to CUE MM:SS:FF (75 frames/second).
fn frame_to_msf(sample: usize, sample_rate: u32) -> String {
    let sr = sample_rate.max(1) as u64;
    let cd_frames = (sample as u64) * 75 / sr;
    let ff = cd_frames % 75;
    let total_secs = cd_frames / 75;
    let ss = total_secs % 60;
    let mm = total_secs / 60;
    format!("{mm:02}:{ss:02}:{ff:02}")
}

/// Quote-escape a string for a CUE field (drop embedded quotes).
fn cue_escape(s: &str) -> String {
    s.replace('"', "'")
}

/// A filesystem-safe version of a track title for use in filenames.
pub fn safe_filename(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() {
        "untitled".into()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac_roundtrip_with_tags() {
        let dir = std::env::temp_dir();
        let path = dir.join("vf_export_test.flac");
        let buf = AudioBuffer::from_planar(
            vec![vec![0.0, 0.5, -0.5, 0.25], vec![0.1, -0.1, 0.2, -0.2]],
            44_100,
        )
        .unwrap();
        let meta = TrackMeta {
            artist: "Fleetwood Mac".into(),
            album: "Rumours".into(),
            title: "Dreams".into(),
            track_no: 2,
            track_total: 11,
            year: Some(1977),
            art: None,
        };
        export_flac(&path, &buf, &meta).unwrap();

        // Read it back and confirm the tags.
        let tag = metaflac::Tag::read_from_path(&path).unwrap();
        let get = |k: &str| tag.get_vorbis(k).and_then(|mut v| v.next()).map(|s| s.to_string());
        assert_eq!(get("ARTIST").as_deref(), Some("Fleetwood Mac"));
        assert_eq!(get("TITLE").as_deref(), Some("Dreams"));
        assert_eq!(get("ALBUM").as_deref(), Some("Rumours"));
        assert_eq!(get("TRACKNUMBER").as_deref(), Some("2"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn filename_sanitised() {
        assert_eq!(safe_filename("A/B: C?"), "A_B_ C_");
        assert_eq!(safe_filename("   "), "untitled");
    }

    #[test]
    fn cue_sheet_timings_and_structure() {
        // 44100 Hz: track 2 starts at exactly 1 second, track 3 at 90.5 s.
        let tracks = vec![
            ("Opener".to_string(), 0usize),
            ("One Second In".to_string(), 44_100),
            ("Later".to_string(), (90.5 * 44_100.0) as usize),
        ];
        let cue = build_cue("side_a.wav", ExportFormat::Wav, "The Band", "The Album", &tracks, 44_100);
        assert!(cue.contains("PERFORMER \"The Band\""));
        assert!(cue.contains("TITLE \"The Album\""));
        assert!(cue.contains("FILE \"side_a.wav\" WAVE"));
        assert!(cue.contains("TRACK 01 AUDIO"));
        assert!(cue.contains("INDEX 01 00:00:00")); // t1 at 0
        assert!(cue.contains("INDEX 01 00:01:00")); // t2 at 1.000 s -> 00:01:00
        assert!(cue.contains("INDEX 01 01:30:37")); // 90.5s -> 90s + 0.5*75=37.5->37 frames
        assert!(cue.contains("TRACK 03 AUDIO"));
    }

    #[test]
    fn cue_mp3_filetype() {
        let cue = build_cue("x.mp3", ExportFormat::Mp3, "", "", &[("A".into(), 0)], 44_100);
        assert!(cue.contains("FILE \"x.mp3\" MP3"));
        // No performer/title lines when album fields are empty.
        assert!(!cue.contains("PERFORMER"));
    }
}


#[cfg(test)]
mod fmt_tests {
    use super::*;
    use std::f32::consts::PI;
    fn tone(n: usize, sr: u32) -> AudioBuffer {
        let s: Vec<f32> = (0..n).map(|i| 0.3*(2.0*PI*440.0*i as f32/sr as f32).sin()).collect();
        AudioBuffer::from_planar(vec![s.clone(), s], sr).unwrap()
    }
    #[test]
    fn mp3_and_wav_export() {
        let dir = std::env::temp_dir();
        let buf = tone(44100, 44100); // 1s stereo
        let meta = TrackMeta { artist:"A".into(), album:"B".into(), title:"C".into(), track_no:1, track_total:2, year:Some(1999), art:None };
        // MP3
        let mp3 = dir.join("vf_fmt.mp3");
        export(&mp3, ExportFormat::Mp3, &buf, &meta).unwrap();
        assert!(std::fs::metadata(&mp3).unwrap().len() > 1000, "mp3 too small");
        let back = crate::import::read_audio(&mp3).unwrap(); // symphonia decodes it
        assert_eq!(back.channel_count(), 2);
        assert!(back.frame_count() > 40000, "mp3 decoded {} frames", back.frame_count());
        // WAV
        let wav = dir.join("vf_fmt.wav");
        export(&wav, ExportFormat::Wav, &buf, &meta).unwrap();
        assert_eq!(crate::import::read_audio(&wav).unwrap().frame_count(), 44100);
        let _ = std::fs::remove_file(&mp3); let _ = std::fs::remove_file(&wav);
    }
}
