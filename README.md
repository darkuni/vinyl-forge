# VinylForge

A vinyl/tape archival suite for Windows - record, clean, split, tag, and
export your records to a tagged digital library. One self-contained `.exe`:
no runtime, no installer, no dependencies to chase. Written in Rust.

## Features

**Record**
- Captures from any WASAPI input (USB phono preamp, interface, line-in)
- Live input monitoring and a level meter; manual or silence-based auto-stop
- Saves 24-bit WAV

**Clean up** (all non-destructive)
- Declicker - LPC/autoregressive interpolation that repairs pops without
  dulling the music; adjustable sensitivity
- Decrackle - removes dense surface crackle
- Real FFT spectral-subtraction hiss removal (profiles the noise floor from
  the quiet passages, not a blunt treble cut)
- Rumble high-pass, mains-hum notch, and a 5-band graphic EQ
- Manual click repair - zoom in and click a pop the auto pass missed
- A/B playback (original vs cleaned) before you commit

**Split into tracks**
- Automatic gap detection, or look up the album on MusicBrainz and let it
  place the breaks to fit the known track lengths
- Per-side handling (a side is only part of an album)
- Identify a track by sound with AcoustID (Chromaprint fingerprinting)
- Waveform zoom/scroll for precise break placement

**Tag & export**
- FLAC (lossless), MP3 320, or 24-bit WAV, tagged with
  artist/album/title/track/year
- Cover art fetched from the Cover Art Archive (or load your own), embedded
  in every track
- Single-file-per-side export with a `.cue` sheet
- Optional "delete original after export"

**Collection**
- Your catalogue persists in SQLite; reopen a saved rip to re-edit or
  re-export it later (the whole point of the non-destructive model)

## Build

1. Install Rust (one time): https://rustup.rs
2. On Windows you also need the MSVC C++ build tools (the "Desktop development
   with C++" workload from the Visual Studio Build Tools installer) for the
   linker.
3. In this folder:

   ```
   cargo run --release
   ```

The first build pulls dependencies and takes a few minutes. To produce the
shippable binary:

```
cargo build --release
```

It lands at `target\release\vinylforge.exe` - that one file is the whole app.

## AcoustID key (optional, for "identify by sound")

Song identification uses the free [AcoustID](https://acoustid.org) service,
which needs an application API key. Three ways to supply one, in order of
precedence:

1. Compile it in: set `VINYLFORGE_ACOUSTID_KEY` before building, e.g.
   `set VINYLFORGE_ACOUSTID_KEY=yourkey && cargo build --release`
2. Put it in a file named `acoustid.key` next to the exe
3. Set the `ACOUSTID_KEY` environment variable at run time

The key is never committed - `acoustid.key` is git-ignored. Everything else
(record, clean, split, tag, export) works without a key.

## Test the core (no audio or display needed)

```
cargo test --no-default-features
```

The core (audio, WAV, engine, DSP, splitting, export, cue, DB) is pure Rust
and builds on any platform; capture and the GUI are optional Cargo features.

## Design note: why "non-destructive"

Your captured WAV is never modified. Every repair, filter, gain change, and
cut is stored as an entry in an ordered list on the `Recording`. The
processed audio only exists when you render it - to play, save tracks, or
export. That keeps disk use tiny, makes undo/redo exact, and lets you
re-tune a repair months later and re-export. See the module comment in
`src/engine.rs`.
