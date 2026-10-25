//! Cover art fetch from the Cover Art Archive (the image side of MusicBrainz).
//!
//! Given a MusicBrainz release id, fetch the front cover as image bytes to
//! embed in exported tracks. The archive redirects to the actual image host;
//! ureq follows redirects. Returns the raw JPEG/PNG bytes.

use anyhow::{anyhow, Result};
use std::io::Read;

const BASE: &str = "https://coverartarchive.org";
/// Cap downloaded art so a huge scan can't blow up memory.
const MAX_BYTES: usize = 8 * 1024 * 1024;

/// Fetch front cover art, trying the specific release first and then the
/// release group. Cover art on MusicBrainz is most often filed against the
/// release GROUP, so the release-level request 404s for the majority of
/// albums - the group is where it actually lives.
pub fn fetch_front_any(release_id: &str, release_group_id: Option<&str>) -> Result<Vec<u8>> {
    let release_err = match fetch_front(release_id) {
        Ok(bytes) => return Ok(bytes),
        Err(e) => e,
    };
    if let Some(rgid) = release_group_id {
        if !rgid.trim().is_empty() {
            if let Ok(bytes) = fetch_front_release_group(rgid) {
                return Ok(bytes);
            }
        }
    }
    // Nothing anywhere - report the original (release-level) reason.
    Err(release_err)
}

/// Fetch the front cover for a release id (a ~500px version). Returns the
/// image bytes (JPEG or PNG).
pub fn fetch_front(release_id: &str) -> Result<Vec<u8>> {
    if release_id.trim().is_empty() {
        return Err(anyhow!("no release id for cover art"));
    }
    fetch_image(&format!("{BASE}/release/{release_id}/front-500"))
}

/// Fetch the front cover filed against a release group.
pub fn fetch_front_release_group(rgid: &str) -> Result<Vec<u8>> {
    if rgid.trim().is_empty() {
        return Err(anyhow!("no release-group id for cover art"));
    }
    fetch_image(&format!("{BASE}/release-group/{rgid}/front-500"))
}

/// Shared image GET + validation for both release and release-group endpoints.
fn fetch_image(url: &str) -> Result<Vec<u8>> {
    let resp = ureq::get(url)
        .set("User-Agent", "VinylForge/0.1.0 ( vinylforge archival tool )")
        .call()
        .map_err(|e| anyhow!("cover art request failed: {e}"))?;

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Err(anyhow!("no cover art found for this release"));
    }
    if bytes.len() > MAX_BYTES {
        return Err(anyhow!("cover art too large"));
    }
    if !looks_like_image(&bytes) {
        return Err(anyhow!("cover art response was not an image"));
    }
    Ok(bytes)
}

fn looks_like_image(data: &[u8]) -> bool {
    data.starts_with(&[0xFF, 0xD8, 0xFF]) // JPEG
        || data.starts_with(&[0x89, b'P', b'N', b'G']) // PNG
        || data.starts_with(b"GIF8") // GIF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_id_errors() {
        assert!(fetch_front("  ").is_err());
    }

    #[test]
    fn image_sniffing() {
        assert!(looks_like_image(&[0xFF, 0xD8, 0xFF, 0x00]));
        assert!(looks_like_image(&[0x89, b'P', b'N', b'G', 0]));
        assert!(!looks_like_image(b"<html>not found"));
    }
}
