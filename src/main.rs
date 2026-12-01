//! `thorcct` — acquire spectra from Thorlabs Compact Spectrometers via the
//! CCT C# SDK and save them as Parquet or CSV.

use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use thorcct::save::{SaveMeta, save_csv, save_parquet};
use thorcct::{CctSdk, SdkError, SdkOptions, VIRTUAL_DEVICE_ID};

/// Acquire spectra from Thorlabs Compact Spectrometers (CCT) and save them
/// as Parquet files (or CSV with --csv). Runs against real devices or the
/// built-in virtual spectrometer (--virtual).
#[derive(Parser, Debug)]
#[command(name = "thorcct", version, about, long_about = None)]
struct Cli {
    /// Output file; '.parquet' (or '.csv' with --csv) is appended if the
    /// extension is missing.
    #[arg(short, long, required = false)]
    output: Option<PathBuf>,

    /// Save as CSV instead of Parquet.
    #[arg(long)]
    csv: bool,

    /// List discovered devices and exit.
    #[arg(long)]
    list: bool,

    /// Device ID to connect to (default: the first discovered device).
    #[arg(short = 'd', long)]
    device: Option<String>,

    /// Enable the built-in virtual spectrometer.
    #[arg(long = "virtual")]
    virtual_device: bool,

    /// Number of spectra to acquire.
    #[arg(short = 'n', long, default_value_t = 1)]
    count: usize,

    /// Sensor exposure (integration time) in ms.
    #[arg(short, long)]
    exposure: Option<f32>,

    /// Hardware averaging frames.
    #[arg(short = 'a', long)]
    hw_average: Option<u32>,

    /// Disable amplitude correction of measured intensities (on by default).
    #[arg(long = "no-amplitude-correction")]
    no_amplitude_correction: bool,

    /// Update the dark spectrum before acquiring (mechanical shutter cycle).
    #[arg(long)]
    dark: bool,

    #[arg(long = "reset-dark")]
    reset_dark: bool,

    /// Update the background spectrum before acquiring (open-shutter
    /// ambient-light reference; real hardware only).
    #[arg(long)]
    background: bool,

    #[arg(long = "reset-background")]
    reset_background: bool,

    /// Shutter travel time for --dark/--background, in ms.
    #[arg(long, default_value_t = 40)]
    shutter_delay: u32,

    /// Per-acquisition timeout in seconds.
    #[arg(long, default_value_t = 120)]
    timeout: u64,

    /// Path to the ThorCctHost daemon (self-contained executable or DLL;
    /// auto-detected if omitted).
    #[arg(long)]
    host: Option<PathBuf>,

    /// Path to a `dotnet` muxer for the DLL daemon variant (auto-detected if
    /// omitted).
    #[arg(long)]
    dotnet: Option<PathBuf>,

    /// Verbose SDK logging (stderr).
    #[arg(short, long)]
    verbose: bool,
}

fn main() {
    let cli = Cli::parse();

    let code = match run(&cli) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            if let SdkError::Command { .. } = e {
                eprintln!("hint: run with -v for verbose SDK logging");
            }
            1
        }
    };
    std::process::exit(code);
}

fn run(cli: &Cli) -> Result<(), SdkError> {
    let mut sdk = CctSdk::init(SdkOptions {
        log_level: if cli.verbose { 1 } else { 3 },
        with_virtual: cli.virtual_device,
        host_path: cli.host.clone(),
        dotnet_path: cli.dotnet.clone(),
    })?;

    let devices = sdk.discover()?;
    if devices.is_empty() {
        return Err(SdkError::Host(
            "no Compact Spectrometers detected; check USB/Ethernet connection or use --virtual"
                .to_string(),
        ));
    }

    if cli.list {
        for id in &devices {
            println!("{id}");
        }
        return Ok(());
    }

    let Some(output) = cli.output.as_ref() else {
        return Err(SdkError::Host(
            "--output is required (unless --list)".to_string(),
        ));
    };

    let device_id = pick_device(cli, &devices);
    sdk.connect(device_id)?;
    println!("connected to '{device_id}'");

    let info = sdk.device_info()?;
    if !info.firmware.is_empty() {
        println!(
            "firmware '{}' | electronics '{}' | ADC {} bit | exposure limit {} ms",
            info.firmware, info.electronics_id, info.resolution_adc, info.client_limit_exposure_ms
        );
    }

    if let Some(exposure) = cli.exposure {
        sdk.set_exposure(exposure)?;
        println!("exposure set to {exposure} ms");
    }
    if let Some(frames) = cli.hw_average {
        sdk.set_hw_average(frames)?;
        println!("hardware averaging set to {frames} frames");
    }
    let amplitude_correction = !cli.no_amplitude_correction;
    sdk.set_amplitude_correction(amplitude_correction)?;
    println!(
        "amplitude correction {}",
        if amplitude_correction {
            "enabled"
        } else {
            "disabled"
        }
    );
    if cli.reset_dark {
        sdk.reset_dark()?;
        println!("Dark spectrum reset to factory");
    }
    if cli.dark {
        sdk.update_dark(cli.shutter_delay)?;
        println!("dark spectrum updated");
    }
    if cli.reset_background {
        sdk.reset_background()?;
        println!("background spectrum dropped");
    }
    if cli.background {
        sdk.update_background(cli.shutter_delay)?;
        println!("background spectrum updated");
    }

    let mut spectra = Vec::with_capacity(cli.count);
    for i in 0..cli.count {
        let spectrum = sdk.acquire(Duration::from_secs(cli.timeout))?;
        println!(
            "acquired spectrum {}/{}: {} points at {} UTC (exposure {} ms, hw average {}, amplitude corrected: {})",
            i + 1,
            cli.count,
            spectrum.len(),
            spectrum
                .acquired
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            spectrum.exposure_ms,
            spectrum.hw_average,
            spectrum.amplitude_corrected
        );
        spectra.push(spectrum);
    }

    let output = with_default_extension(output, cli.csv);
    let meta = SaveMeta {
        device_id,
        source: "thorcct via Thorlabs CCT SDK",
    };
    if cli.csv {
        save_csv(&spectra, &output)?;
    } else {
        save_parquet(&spectra, &meta, &output)?;
    }
    println!("saved {} spectra -> {}", spectra.len(), output.display());

    Ok(())
}

fn pick_device<'a>(cli: &'a Cli, devices: &'a [String]) -> &'a str {
    if let Some(id) = &cli.device {
        return id;
    }
    if cli.virtual_device {
        if let Some(id) = devices.iter().find(|d| d.as_str() == VIRTUAL_DEVICE_ID) {
            return id;
        }
    }
    &devices[0]
}

fn with_default_extension(path: &std::path::Path, csv: bool) -> PathBuf {
    if path.extension().is_none() {
        let ext = if csv { "csv" } else { "parquet" };
        return path.with_extension(ext);
    }
    path.to_path_buf()
}
