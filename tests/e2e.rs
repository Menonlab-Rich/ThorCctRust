//! End-to-end tests against the built-in virtual spectrometer
//! (`CCT10-VIRTUAL`). These spawn the CLI binary, which hosts the .NET
//! runtime, so the .NET 10 runtime must be installed.

use std::process::Command;

fn run_cli(args: &[&str]) -> (bool, String) {
    let exe = env!("CARGO_BIN_EXE_thorcct");
    let out = Command::new(exe).args(args).output().expect("spawn CLI");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "thorcct-e2e-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn list_devices_contains_virtual() {
    let (ok, out) = run_cli(&["--virtual", "--list"]);
    assert!(ok, "CLI failed: {out}");
    assert!(
        out.contains(thorcct::VIRTUAL_DEVICE_ID),
        "device list missing virtual device: {out}"
    );
}

#[test]
fn acquire_virtual_to_parquet_roundtrip() {
    let dir = temp_dir("parquet");
    let out_path = dir.join("spectra.parquet");
    let (ok, out) = run_cli(&[
        "--virtual",
        "--hw-average",
        "2",
        "--count",
        "2",
        "-o",
        out_path.to_str().unwrap(),
    ]);
    assert!(ok, "CLI failed: {out}");

    let file = std::fs::File::open(&out_path).expect("parquet file exists");
    let mut reader = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
        .expect("open parquet")
        .build()
        .expect("build reader");
    let mut batches = Vec::new();
    while let Some(batch) = reader.next() {
        batches.push(batch.expect("read batch"));
    }
    let total_rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert!(total_rows > 1_000, "too few rows: {total_rows}");

    let schema = batches[0].schema();
    let names: Vec<&str> = schema
        .fields()
        .iter()
        .map(|f| f.name().as_str())
        .collect();
    for expected in [
        "spectrum_index",
        "acquired_utc_ms",
        "tick",
        "exposure_ms",
        "hw_average",
        "triggered",
        "amplitude_corrected",
        "wavelength_nm",
        "intensity_counts",
    ] {
        assert!(names.contains(&expected), "missing column {expected}: {names:?}");
    }
    // device id is stored as parquet key-value metadata
    let _ = &schema;

    let wavelength = batches[0]
        .column_by_name("wavelength_nm")
        .unwrap()
        .as_any()
        .downcast_ref::<arrow::array::Float64Array>()
        .unwrap();
    let intensity = batches[0]
        .column_by_name("intensity_counts")
        .unwrap()
        .as_any()
        .downcast_ref::<arrow::array::Float64Array>()
        .unwrap();
    assert!(wavelength.value(0) > 100.0 && wavelength.value(0) < 1500.0);
    assert!(intensity.value(0).is_finite());

    // amplitude correction is on by default
    let amplitude_corrected = batches[0]
        .column_by_name("amplitude_corrected")
        .unwrap()
        .as_any()
        .downcast_ref::<arrow::array::BooleanArray>()
        .unwrap();
    assert!(amplitude_corrected.value(0), "expected amplitude correction by default");

    // two spectra were acquired: both indices must be present
    let idx = batches
        .iter()
        .flat_map(|b| {
            b.column_by_name("spectrum_index")
                .unwrap()
                .as_any()
                .downcast_ref::<arrow::array::Int64Array>()
                .unwrap()
                .values()
                .to_vec()
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert!(idx.contains(&0) && idx.contains(&1), "indices: {idx:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn acquire_virtual_to_csv() {
    let dir = temp_dir("csv");
    let out_path = dir.join("spectra.csv");
    let (ok, out) = run_cli(&["--virtual", "--csv", "-o", out_path.to_str().unwrap()]);
    assert!(ok, "CLI failed: {out}");

    let mut reader = csv::Reader::from_path(&out_path).expect("open csv");
    let headers: Vec<String> = reader.headers().unwrap().iter().map(String::from).collect();
    assert_eq!(headers[0], "spectrum_index");
    assert_eq!(headers.last().unwrap(), "intensity_counts");

    let mut rows = 0;
    for record in reader.records() {
        let record = record.expect("csv record");
        let wl: f64 = record[7].parse().expect("wavelength parse");
        let it: f64 = record[8].parse().expect("intensity parse");
        assert!(wl > 0.0);
        assert!(it.is_finite());
        rows += 1;
    }
    assert!(rows > 1_000, "too few csv rows: {rows}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn background_update_rejected_on_virtual() {
    // The SDK does not virtualize UpdateBackgroundSpectrumAsync: the virtual
    // spectrometer must fail the run with a clear error, not acquire.
    for flag in ["--background", "--reset-background"] {
        let dir = temp_dir("background");
        let out_path = dir.join("spectra.parquet");
        let (ok, out) = run_cli(&["--virtual", flag, "-o", out_path.to_str().unwrap()]);
        assert!(!ok, "{flag} must fail on the virtual spectrometer: {out}");
        assert!(
            out.contains("NotImplementedException"),
            "{flag}: unexpected error output: {out}"
        );
        assert!(
            !out_path.exists(),
            "{flag}: no spectrum file must be written on failure"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
