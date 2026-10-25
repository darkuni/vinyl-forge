//! MusicBrainz lookup - fetch a release's track listing by artist + album, so
//! track titles fill in automatically instead of being typed by hand.
//!
//! Two calls against the free MusicBrainz web service:
//!   1. search releases matching "artist" + "album" -> pick the best match
//!   2. fetch that release with its recordings -> ordered track titles
//!
//! MusicBrainz requires a descriptive User-Agent and asks for <=1 request/sec;
//! the two calls here are sequential and network-paced, so we stay well under.
//! The HTTP lives in `lookup_track_titles`; the JSON parsing is split out into
//! pure functions so it can be unit-tested without touching the network.

use anyhow::{anyhow, Result};
use serde::Deserialize;

const UA: &str = "VinylForge/0.1.0 ( vinylforge archival tool )";
const BASE: &str = "https://musicbrainz.org/ws/2";

/// A candidate release from a search.
#[derive(Clone, Debug)]
pub struct ReleaseMatch {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub date: Option<String>,
    pub track_count: Option<u32>,
}

/// One track from a release: title and length (ms, when known).
#[derive(Clone, Debug)]
pub struct MbTrack {
    pub title: String,
    pub length_ms: Option<u32>,
}

/// Result of an album lookup: the tracks plus the MusicBrainz release id
/// (used to fetch cover art).
#[derive(Clone, Debug)]
pub struct AlbumLookup {
    pub tracks: Vec<MbTrack>,
    pub release_id: String,
    /// The release-group id. Cover art is usually filed here, not on the
    /// individual release, so it's the fallback target for art lookup.
    pub release_group_id: Option<String>,
}

/// High-level: look up the best-matching release's tracks + its release id.
pub fn lookup_album(artist: &str, album: &str) -> Result<AlbumLookup> {
    let matches = search_releases(artist, album)?;
    let best = matches
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no releases found for '{artist}' / '{album}'"))?;
    let (tracks, release_group_id) = fetch_release(&best.id)?;
    Ok(AlbumLookup { tracks, release_id: best.id, release_group_id })
}

/// Search releases by artist + album. Returns matches best-first.
pub fn search_releases(artist: &str, album: &str) -> Result<Vec<ReleaseMatch>> {
    let query = format!("artist:\"{artist}\" AND release:\"{album}\"");
    let body = ureq::get(&format!("{BASE}/release"))
        .set("User-Agent", UA)
        .query("query", &query)
        .query("fmt", "json")
        .query("limit", "5")
        .call()?
        .into_string()?;
    parse_release_search(&body)
}

/// Fetch a release by MBID: its tracks (title + length) in order, plus the
/// release-group id (for cover-art fallback).
pub fn fetch_release(mbid: &str) -> Result<(Vec<MbTrack>, Option<String>)> {
    let body = ureq::get(&format!("{BASE}/release/{mbid}"))
        .set("User-Agent", UA)
        .query("inc", "recordings+release-groups")
        .query("fmt", "json")
        .call()?
        .into_string()?;
    let tracks = parse_release_tracks(&body)?;
    let rg = parse_release_group_id(&body);
    Ok((tracks, rg))
}

// --- pure parsing (unit-tested) ---

#[derive(Deserialize)]
struct SearchResponse {
    releases: Vec<SearchRelease>,
}
#[derive(Deserialize)]
struct SearchRelease {
    id: String,
    title: String,
    #[serde(default)]
    date: Option<String>,
    #[serde(rename = "track-count", default)]
    track_count: Option<u32>,
    #[serde(rename = "artist-credit", default)]
    artist_credit: Vec<ArtistCredit>,
}
#[derive(Deserialize)]
struct ArtistCredit {
    name: String,
}

fn parse_release_search(json: &str) -> Result<Vec<ReleaseMatch>> {
    let r: SearchResponse = serde_json::from_str(json)?;
    Ok(r
        .releases
        .into_iter()
        .map(|rel| ReleaseMatch {
            id: rel.id,
            title: rel.title,
            artist: rel
                .artist_credit
                .first()
                .map(|a| a.name.clone())
                .unwrap_or_default(),
            date: rel.date,
            track_count: rel.track_count,
        })
        .collect())
}

#[derive(Deserialize)]
struct ReleaseResponse {
    #[serde(default)]
    media: Vec<Medium>,
    #[serde(rename = "release-group", default)]
    release_group: Option<ReleaseGroup>,
}
#[derive(Deserialize)]
struct ReleaseGroup {
    id: String,
}
#[derive(Deserialize)]
struct Medium {
    #[serde(default)]
    tracks: Vec<TrackEntry>,
}
#[derive(Deserialize)]
struct TrackEntry {
    title: String,
    #[serde(default)]
    length: Option<u32>,
}

fn parse_release_tracks(json: &str) -> Result<Vec<MbTrack>> {
    let r: ReleaseResponse = serde_json::from_str(json)?;
    let tracks: Vec<MbTrack> = r
        .media
        .into_iter()
        .flat_map(|m| m.tracks.into_iter())
        .map(|t| MbTrack { title: t.title, length_ms: t.length })
        .collect();
    if tracks.is_empty() {
        Err(anyhow!("release has no tracks"))
    } else {
        Ok(tracks)
    }
}

/// Pull the release-group id out of a release lookup (None if absent).
fn parse_release_group_id(json: &str) -> Option<String> {
    let r: ReleaseResponse = serde_json::from_str(json).ok()?;
    r.release_group.map(|rg| rg.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_search() {
        let json = r#"{
          "releases": [
            {"id":"abc-123","title":"Rumours","date":"1977","track-count":11,
             "artist-credit":[{"name":"Fleetwood Mac"}]},
            {"id":"def-456","title":"Rumours (Deluxe)","artist-credit":[{"name":"Fleetwood Mac"}]}
          ]
        }"#;
        let m = parse_release_search(json).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].id, "abc-123");
        assert_eq!(m[0].title, "Rumours");
        assert_eq!(m[0].artist, "Fleetwood Mac");
        assert_eq!(m[0].track_count, Some(11));
        assert_eq!(m[0].date.as_deref(), Some("1977"));
    }

    #[test]
    fn parses_tracks_across_media() {
        let json = r#"{
          "media": [
            {"tracks":[{"title":"Second Hand News","length":174000},{"title":"Dreams","length":257000}]},
            {"tracks":[{"title":"The Chain"}]}
          ]
        }"#;
        let t = parse_release_tracks(json).unwrap();
        let titles: Vec<&str> = t.iter().map(|x| x.title.as_str()).collect();
        assert_eq!(titles, vec!["Second Hand News", "Dreams", "The Chain"]);
        assert_eq!(t[0].length_ms, Some(174000));
        assert_eq!(t[2].length_ms, None);
    }

    #[test]
    fn empty_release_errors() {
        assert!(parse_release_tracks(r#"{"media":[]}"#).is_err());
    }

    #[test]
    fn parses_release_group_id() {
        let json = r#"{"media":[{"tracks":[{"title":"X"}]}],"release-group":{"id":"rg-789"}}"#;
        assert_eq!(parse_release_group_id(json).as_deref(), Some("rg-789"));
        // Absent is fine.
        assert_eq!(parse_release_group_id(r#"{"media":[]}"#), None);
    }
}
