//! VinylForge entry point.
//!
//! No arguments  -> opens the desktop app (gui build) or a core smoke test.
//! `declick IN OUT [sensitivity]` -> offline: read a WAV, declick it, write the
//!   result, and print how many clicks were repaired. Lets you A/B a real rip
//!   before the Cleanup tab UI is wired up. Works in any build.

// In release builds, mark the exe as a GUI ("windows") app so Windows does not
// pop a console window before the UI. Debug builds keep the console so `cargo
// run` and the CLI subcommands still show output.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.len() >= 2 && args[1] == "declick" {
        std::process::exit(match run_declick(&args[2..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("declick failed: {e}");
                1
            }
        });
    }

    if args.len() >= 2 && args[1] == "decrackle" {
        std::process::exit(match run_decrackle(&args[2..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("decrackle failed: {e}");
                1
            }
        });
    }

    if args.len() >= 2 && args[1] == "fingerprint" {
        std::process::exit(match run_fingerprint(&args[2..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("fingerprint failed: {e}");
                1
            }
        });
    }

    #[cfg(feature = "gui")]
    {
        if let Err(e) = vinylforge::ui::run() {
            eprintln!("ui error: {e}");
            std::process::exit(1);
        }
    }

    #[cfg(not(feature = "gui"))]
    {
        println!("VinylForge core build. Usage: vinylforge declick IN.wav OUT.wav [sensitivity]");
    }
}

/// Offline declick: `declick IN.wav OUT.wav [sensitivity 1..5]`.
fn run_declick(args: &[String]) -> anyhow::Result<()> {
    use vinylforge::declick::{declick, DeclickSettings};
    use vinylforge::engine::render;
    use vinylforge::wav::{self, WavDepth};

    if args.len() < 2 {
        anyhow::bail!("usage: vinylforge declick IN.wav OUT.wav [sensitivity 1..5]");
    }
    let input = &args[0];
    let output = &args[1];
    let sensitivity: f32 = args.get(2).map(|s| s.parse().unwrap_or(3.0)).unwrap_or(3.0);

    println!("reading {input} ...");
    let buf = vinylforge::import::read_audio(input)?;
    println!(
        "  {:.1}s, {} Hz, {} ch",
        buf.duration_secs(),
        buf.sample_rate,
        buf.channel_count()
    );

    let settings = DeclickSettings { sensitivity, ..Default::default() };
    println!("scanning (sensitivity {sensitivity}) ...");
    let (edits, report) = declick(&buf, settings);
    println!(
        "  repaired {} clicks ({} samples)",
        report.clicks_found, report.samples_repaired
    );

    let out = render(&buf, &edits);
    wav::write(output, &out, WavDepth::Int24)?;
    println!("wrote {output}");
    Ok(())
}

/// Print the AcoustID fingerprint for a file: `fingerprint IN [seconds]`.
fn run_fingerprint(args: &[String]) -> anyhow::Result<()> {
    if args.is_empty() {
        anyhow::bail!("usage: vinylforge fingerprint IN.wav [seconds]");
    }
    let secs: f32 = args.get(1).map(|s| s.parse().unwrap_or(120.0)).unwrap_or(120.0);
    let buf = vinylforge::import::read_audio(&args[0])?;
    if args.get(2).map(|s| s=="raw").unwrap_or(false) {
        let raw = vinylforge::fingerprint::raw_fingerprint(&buf, secs)?;
        println!("{}", raw.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(","));
        return Ok(());
    }
    let (fp, dur) = vinylforge::fingerprint::acoustid_fingerprint(&buf, secs)?;
    println!("duration={dur}");
    println!("fingerprint={fp}");
    Ok(())
}

/// Offline decrackle: `decrackle IN.wav OUT.wav [strength 1..5]`.
fn run_decrackle(args: &[String]) -> anyhow::Result<()> {
    use vinylforge::engine::{render, Edit};
    use vinylforge::wav::{self, WavDepth};

    if args.len() < 2 {
        anyhow::bail!("usage: vinylforge decrackle IN.wav OUT.wav [strength 1..5]");
    }
    let strength: f32 = args.get(2).map(|s| s.parse().unwrap_or(3.0)).unwrap_or(3.0);
    let buf = vinylforge::import::read_audio(&args[0])?;
    println!(
        "decrackle strength {strength} on {:.1}s / {} Hz / {} ch",
        buf.duration_secs(),
        buf.sample_rate,
        buf.channel_count()
    );
    let out = render(&buf, &[Edit::Decrackle { strength }]);
    wav::write(&args[1], &out, WavDepth::Int24)?;
    println!("wrote {}", args[1]);
    Ok(())
}
