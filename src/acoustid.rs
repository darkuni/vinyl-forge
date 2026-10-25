//! AcoustID lookup - identify a track from its Chromaprint fingerprint.
//!
//! Sends the fingerprint + duration to the AcoustID web service and gets back
//! matching recordings: song title, artist, and the release-groups (albums)
//! each appears on. The caller then picks an album, which feeds the existing
//! MusicBrainz track placement.
//!
//! Needs a free AcoustID application API key (acoustid.org). The HTTP lives in
//! `lookup`; the JSON parsing is a pure function, unit-tested offline.

use anyhow::{anyhow, Result};
use serde::Deserialize;

const ENDPOINT: &str = "https://api.acoustid.org/v2/lookup";

/// Compile-time app key. Usually left empty - prefer `acoustid.key` (see
/// `app_key()`), which survives source updates.
pub const APP_KEY: &str = "";

/// Key compiled into the binary at build time from the VINYLFORGE_ACOUSTID_KEY
/// environment variable. This bakes the key into the exe (not a loose file) and
/// keeps it out of the committed source. Set the env var before `cargo build`.
const BUILD_KEY: Option<&str> = option_env!("VINYLFORGE_ACOUSTID_KEY");

/// The effective AcoustID key, in priority order:
///   1. compiled-in `BUILD_KEY` (set VINYLFORGE_ACOUSTID_KEY at build) - the
///      recommended way: embedded in the exe, never in source or a loose file;
///   2. the `APP_KEY` constant, if hand-edited;
///   3. the `ACOUSTID_KEY` environment variable at run time;
///   4. a file named `acoustid.key` next to the exe.
/// Empty if none are set, in which case the UI shows a paste field.
pub fn app_key() -> String {
    if let Some(k) = BUILD_KEY {
        if !k.is_empty() {
            return k.to_string();
        }
    }
    if !APP_KEY.is_empty() {
        return APP_KEY.to_string();
    }
    if let Ok(k) = std::env::var("ACOUSTID_KEY") {
        if !k.trim().is_empty() {
            return k.trim().to_string();
        }
    }
    if let Ok(k) = std::fs::read_to_string("acoustid.key") {
        if !k.trim().is_empty() {
            return k.trim().to_string();
        }
    }
    String::new()
}

/// One identified song and the albums it appears on.
#[derive(Clone, Debug)]
pub struct SongMatch {
    pub title: String,
    pub artist: String,
    pub albums: Vec<String>,
    pub score: f32,
}

/// Identify a fingerprint. `client_key` is the AcoustID application key.
pub fn lookup(client_key: &str, fingerprint: &str, duration: u32) -> Result<Vec<SongMatch>> {
    if client_key.trim().is_empty() {
        return Err(anyhow!("no AcoustID API key set"));
    }
    // POST, not GET: fingerprints are several KB and must not go in the URL
    // (AcoustID recommends POST; a long GET URL gets truncated or rejected).
    let body = ureq::post(ENDPOINT)
        .send_form(&[
            ("client", client_key),
            ("duration", &duration.to_string()),
            ("fingerprint", fingerprint),
            ("meta", "recordings releasegroups"),
            ("format", "json"),
        ])?
        .into_string()?;
    parse_lookup(&body)
}

#[derive(Deserialize)]
struct LookupResponse {
    status: String,
    #[serde(default)]
    error: Option<AcoustError>,
    #[serde(default)]
    results: Vec<ResultEntry>,
}
#[derive(Deserialize)]
struct AcoustError {
    message: String,
}
#[derive(Deserialize)]
struct ResultEntry {
    #[serde(default)]
    score: f32,
    #[serde(default)]
    recordings: Vec<Recording>,
}
#[derive(Deserialize)]
struct Recording {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artists: Vec<Named>,
    #[serde(default)]
    releasegroups: Vec<Named>,
}
#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

fn parse_lookup(json: &str) -> Result<Vec<SongMatch>> {
    let r: LookupResponse = serde_json::from_str(json)?;
    if r.status != "ok" {
        let msg = r.error.map(|e| e.message).unwrap_or_else(|| "unknown error".into());
        return Err(anyhow!("AcoustID error: {msg}"));
    }
    let mut out = Vec::new();
    for entry in r.results {
        for rec in entry.recordings {
            let title = rec.title.unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let artist = rec
                .artists
                .iter()
                .filter_map(|a| a.name.clone())
                .collect::<Vec<_>>()
                .join(", ");
            let albums: Vec<String> = rec
                .releasegroups
                .iter()
                .filter_map(|g| g.title.clone())
                .collect();
            out.push(SongMatch { title, artist, albums, score: entry.score });
        }
    }
    // Best score first.
    out.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_matches() {
        let json = r#"{
          "status": "ok",
          "results": [
            {"score": 0.98, "recordings": [
              {"title": "I Want a New Drug",
               "artists": [{"name": "Huey Lewis & the News"}],
               "releasegroups": [
                 {"title": "Sports"},
                 {"title": "Greatest Hits"}
               ]}
            ]}
          ]
        }"#;
        let m = parse_lookup(json).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].title, "I Want a New Drug");
        assert_eq!(m[0].artist, "Huey Lewis & the News");
        assert_eq!(m[0].albums, vec!["Sports", "Greatest Hits"]);
        assert!((m[0].score - 0.98).abs() < 1e-6);
    }

    #[test]
    fn surfaces_api_error() {
        let json = r#"{"status":"error","error":{"message":"invalid API key"}}"#;
        let e = parse_lookup(json).unwrap_err();
        assert!(e.to_string().contains("invalid API key"));
    }
}

