//! SQLite persistence for the collection.
//!
//! The in-memory `Collection` (engine.rs) is the working form; this module
//! saves and loads it so a catalogue survives restarts. Design choices:
//!
//!   * One row per album and per recording, in real tables - so the file is
//!     inspectable in any SQLite browser and leaves room to query later.
//!   * The variable, nested parts (a recording's edit list and track breaks,
//!     an album's recording-id list) are stored as JSON text columns. Those
//!     already derive serde; normalising the non-destructive `Edit` enum into
//!     columns would buy nothing and fight the model.
//!   * Save is a full rewrite inside a transaction. A home record catalogue is
//!     small, so correctness beats incremental diffing, and a crash mid-save
//!     rolls back to the last good state.
//!
//! rusqlite is compiled in ("bundled"), so there is no system SQLite to find -
//! the exe stays self-contained.

use crate::engine::{Album, Collection, Edit, Recording, TrackBreak};
use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// Where the catalogue lives by default: a per-user data directory so it
/// survives even if the exe moves, falling back to a file beside the working
/// directory if no data dir is known.
pub fn default_path() -> PathBuf {
    if let Some(dir) = data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        return dir.join("collection.db");
    }
    PathBuf::from("vinylforge.db")
}

fn data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("VinylForge"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".vinylforge"))
    }
}

/// Open (creating if needed) the database at `path` and ensure the schema.
pub fn open(path: impl AsRef<Path>) -> Result<Connection> {
    let conn = Connection::open(path.as_ref())
        .with_context(|| format!("opening collection db at {}", path.as_ref().display()))?;
    init_schema(&conn)?;
    Ok(conn)
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS meta (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS recordings (
            id            INTEGER PRIMARY KEY,
            source_path   TEXT    NOT NULL,
            sample_rate   INTEGER NOT NULL,
            channel_count INTEGER NOT NULL,
            frame_count   INTEGER NOT NULL,
            edits         TEXT    NOT NULL,
            tracks        TEXT    NOT NULL
        );
        CREATE TABLE IF NOT EXISTS albums (
            id            INTEGER PRIMARY KEY,
            artist        TEXT    NOT NULL,
            title         TEXT    NOT NULL,
            year          INTEGER,
            is_single     INTEGER NOT NULL,
            cover_art     TEXT,
            recording_ids TEXT    NOT NULL
        );
        "#,
    )?;
    Ok(())
}

/// Persist the whole collection, replacing whatever was there, atomically.
pub fn save(conn: &mut Connection, coll: &Collection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM recordings", [])?;
    tx.execute("DELETE FROM albums", [])?;

    for r in &coll.recordings {
        let edits = serde_json::to_string(&r.edits)?;
        let tracks = serde_json::to_string(&r.tracks)?;
        tx.execute(
            "INSERT INTO recordings (id, source_path, sample_rate, channel_count, frame_count, edits, tracks)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                r.id,
                r.source_path.to_string_lossy(),
                r.sample_rate,
                r.channel_count as i64,
                r.frame_count as i64,
                edits,
                tracks,
            ],
        )?;
    }

    for a in &coll.albums {
        let rec_ids = serde_json::to_string(&a.recording_ids)?;
        tx.execute(
            "INSERT INTO albums (id, artist, title, year, is_single, cover_art, recording_ids)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                a.id,
                a.artist,
                a.title,
                a.year,
                a.is_single as i64,
                a.cover_art.as_ref().map(|p| p.to_string_lossy().into_owned()),
                rec_ids,
            ],
        )?;
    }

    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('next_id', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        rusqlite::params![coll.next_id().to_string()],
    )?;

    tx.commit()?;
    Ok(())
}

/// Load the whole collection back from the database.
pub fn load(conn: &Connection) -> Result<Collection> {
    let mut coll = Collection::default();

    let mut rec_stmt = conn.prepare(
        "SELECT id, source_path, sample_rate, channel_count, frame_count, edits, tracks
         FROM recordings ORDER BY id",
    )?;
    let recs = rec_stmt.query_map([], |row| {
        let edits_json: String = row.get(5)?;
        let tracks_json: String = row.get(6)?;
        Ok(RawRec {
            id: row.get(0)?,
            source_path: row.get::<_, String>(1)?,
            sample_rate: row.get(2)?,
            channel_count: row.get::<_, i64>(3)? as usize,
            frame_count: row.get::<_, i64>(4)? as usize,
            edits_json,
            tracks_json,
        })
    })?;
    for r in recs {
        let r = r?;
        let edits: Vec<Edit> = serde_json::from_str(&r.edits_json)?;
        let tracks: Vec<TrackBreak> = serde_json::from_str(&r.tracks_json)?;
        coll.recordings.push(Recording {
            id: r.id,
            source_path: PathBuf::from(r.source_path),
            sample_rate: r.sample_rate,
            channel_count: r.channel_count,
            frame_count: r.frame_count,
            edits,
            tracks,
        });
    }

    let mut alb_stmt = conn.prepare(
        "SELECT id, artist, title, year, is_single, cover_art, recording_ids
         FROM albums ORDER BY id",
    )?;
    let albs = alb_stmt.query_map([], |row| {
        let rec_ids_json: String = row.get(6)?;
        Ok(RawAlbum {
            id: row.get(0)?,
            artist: row.get(1)?,
            title: row.get(2)?,
            year: row.get(3)?,
            is_single: row.get::<_, i64>(4)? != 0,
            cover_art: row.get::<_, Option<String>>(5)?,
            rec_ids_json,
        })
    })?;
    for a in albs {
        let a = a?;
        let recording_ids: Vec<u64> = serde_json::from_str(&a.rec_ids_json)?;
        coll.albums.push(Album {
            id: a.id,
            artist: a.artist,
            title: a.title,
            year: a.year,
            is_single: a.is_single,
            cover_art: a.cover_art.map(PathBuf::from),
            recording_ids,
        });
    }

    // Restore the id counter; never below the highest id actually in use.
    let stored: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = 'next_id'", [], |r| r.get(0))
        .ok();
    let highest = coll
        .albums
        .iter()
        .map(|a| a.id)
        .chain(coll.recordings.iter().map(|r| r.id))
        .max()
        .unwrap_or(0);
    let next = stored
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
        .max(highest);
    coll.set_next_id(next);

    Ok(coll)
}

struct RawRec {
    id: u64,
    source_path: String,
    sample_rate: u32,
    channel_count: usize,
    frame_count: usize,
    edits_json: String,
    tracks_json: String,
}

struct RawAlbum {
    id: u64,
    artist: String,
    title: String,
    year: Option<u32>,
    is_single: bool,
    cover_art: Option<String>,
    rec_ids_json: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Edit, FilterSpec};

    fn sample_collection() -> Collection {
        let mut c = Collection::default();
        let rid = c.alloc_id();
        let mut rec = Recording {
            id: rid,
            source_path: PathBuf::from("H:/rips/side_a.wav"),
            sample_rate: 48_000,
            channel_count: 2,
            frame_count: 1_000_000,
            edits: vec![
                Edit::Gain { range: None, db: 3.0 },
                Edit::Filter { range: None, spec: FilterSpec::Rumble { cutoff_hz: 30.0 } },
                Edit::Decrackle { strength: 4.0 },
            ],
            tracks: vec![
                TrackBreak { start_frame: 0, title: "The Chain".into() },
                TrackBreak { start_frame: 500_000, title: "Dreams".into() },
            ],
        };
        rec.tracks[1].title = "Dreams".into();
        c.recordings.push(rec);
        let aid = c.alloc_id();
        c.albums.push(Album {
            id: aid,
            artist: "Fleetwood Mac".into(),
            title: "Rumours".into(),
            year: Some(1977),
            is_single: false,
            cover_art: Some(PathBuf::from("H:/art/rumours.jpg")),
            recording_ids: vec![rid],
        });
        c
    }

    #[test]
    fn roundtrip_through_sqlite() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("vf_db_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let original = sample_collection();
        {
            let mut conn = open(&path).unwrap();
            save(&mut conn, &original).unwrap();
        }
        // Reopen from scratch to prove it survives a "restart".
        let conn = open(&path).unwrap();
        let loaded = load(&conn).unwrap();

        assert_eq!(loaded.recordings.len(), 1);
        assert_eq!(loaded.albums.len(), 1);
        let r = &loaded.recordings[0];
        assert_eq!(r.source_path, PathBuf::from("H:/rips/side_a.wav"));
        assert_eq!(r.sample_rate, 48_000);
        assert_eq!(r.edits.len(), 3);
        assert_eq!(r.tracks.len(), 2);
        assert_eq!(r.tracks[1].title, "Dreams");
        let a = &loaded.albums[0];
        assert_eq!(a.artist, "Fleetwood Mac");
        assert_eq!(a.year, Some(1977));
        assert_eq!(a.recording_ids, vec![r.id]);
        assert_eq!(a.cover_art, Some(PathBuf::from("H:/art/rumours.jpg")));
        // next_id must stay ahead of every id in use.
        assert!(loaded.next_id() >= a.id.max(r.id));

        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn save_replaces_not_appends() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("vf_db_replace_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let mut conn = open(&path).unwrap();
        save(&mut conn, &sample_collection()).unwrap();
        save(&mut conn, &sample_collection()).unwrap(); // save twice
        let loaded = load(&conn).unwrap();
        // Still one album / one recording, not duplicated.
        assert_eq!(loaded.albums.len(), 1);
        assert_eq!(loaded.recordings.len(), 1);

        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn load_from_empty_db_is_empty() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("vf_db_empty_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let conn = open(&path).unwrap();
        let loaded = load(&conn).unwrap();
        assert!(loaded.albums.is_empty());
        assert!(loaded.recordings.is_empty());
        assert_eq!(loaded.next_id(), 0);
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }
}
