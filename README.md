# thorcct — Rust wrapper for the Thorlabs CCT C# SDK

`thorcct` is a Rust wrapper around the Thorlabs Compact Spectrometer C# SDK
(`Thorlabs.ManagedDevice.CompactSpectrographDriver`, a.k.a. the CCT SDK) that
ships with ThorSpectra in `Examples/cct_sdk_1.0.350.zip`. It provides:

- **`thorcct` library** — a safe, synchronous Rust API over the managed SDK:
  device discovery, connect, exposure / hardware-averaging /
  dark- & background-spectrum control and spectrum acquisition.
- **`thorcct` CLI** — a clap-based binary that acquires spectra and saves them
  as **Parquet** files (or CSV with `--csv`).

## Why a sidecar process?

The CCT SDK is a managed (.NET) assembly. Hosting managed code in-process via
the `hostfxr`/`get_function_pointer` hosting APIs aborts on this machine (the
CLR's `ComponentActivator` path raises `PlatformNotSupportedException` on
Linux; verified for .NET 8.0.31 and 10.0.12 with the official hosting recipe).
The wrapper therefore runs the SDK in a small C# **sidecar daemon**
(`ThorCctHost`) and talks to it over a JSON-lines protocol on stdin/stdout.
Rust owns the process, protocol, data model and file output.

## Layout

```
ThorCctRust/
├── ThorCctShim/        # C# command layer over the CCT SDK (class library)
├── ThorCctHost/        # C# JSON-lines daemon hosting the shim
├── ThorCctSmoke/       # C# smoke test (pure managed)
├── ThorlabsCctSdk/     # local NuGet feed extracted from the SDK zip
├── Cargo.toml          # Rust library + CLI
├── src/
│   ├── lib.rs          # CctSdk safe API (discover/connect/acquire/…)
│   ├── daemon.rs       # sidecar process + JSON-lines protocol
│   ├── save.rs         # Parquet (arrow) and CSV writers
│   └── main.rs         # clap CLI
└── tests/e2e.rs        # end-to-end tests against the virtual spectrometer
```

## Build

Prerequisites: .NET SDK ≥ 8 (build), Rust ≥ 1.85.

```sh
# 1. build + publish the managed daemon (self-contained, no runtime install needed)
dotnet publish ThorCctHost/ThorCctHost.csproj -c Release -r linux-x64 --self-contained

# 2. build the Rust library + CLI (auto-detects the publish output)
cargo build --release
```

On Windows replace the RID with `win-x64`.

## Usage

```sh
# list devices (add --virtual to include the built-in CCT10-VIRTUAL)
target/release/thorcct --virtual --list

# acquire one spectrum (defaults: first discovered device) -> spectra.parquet
target/release/thorcct --virtual -o spectra.parquet

# CSV instead of Parquet, 5 frames hardware averaging, update dark first
target/release/thorcct --virtual --csv -e 8.3 -a 5 --dark -n 10 -o spectra.csv
```

Options (excerpt, see `--help` for all):

| Option | Meaning |
| --- | --- |
| `-o, --output <FILE>` | output file; `.parquet`/`.csv` appended when the extension is missing |
| `--csv` | save as CSV instead of Parquet |
| `--virtual` | include the built-in virtual spectrometer (`CCT10-VIRTUAL`) |
| `-d, --device <ID>` | device id to connect (default: first discovered) |
| `-n, --count <N>` | number of spectra to acquire |
| `-e, --exposure <MS>` | sensor exposure in ms |
| `-a, --hw-average <N>` | hardware averaging frames |
| `--no-amplitude-correction` | disable amplitude correction of measured intensities (applied by default) |
| `--dark` | shutter-cycle dark spectrum update before acquiring |
| `--reset-dark` | drop the stored dark spectrum (factory state) |
| `--background` | open-shutter background spectrum update before acquiring (ambient-light reference; real hardware only) |
| `--reset-background` | drop the stored background spectrum |
| `--timeout <S>` | per-acquisition timeout |
| `--host <PATH>` | explicit `ThorCctHost` daemon (exe or dll) |
| `--dotnet <PATH>` | `dotnet` muxer for the DLL daemon variant |
| `-v, --verbose` | verbose SDK logging (stderr) |

SDK log output always goes to stderr; stdout carries only CLI output.

## Output format

Long format, one row per data point, spectra stacked with
`spectrum_index`:

```
spectrum_index, acquired_utc_ms, tick, exposure_ms, hw_average,
triggered, amplitude_corrected, wavelength_nm, intensity_counts
```

Parquet files carry file-level metadata: `device_id` and `source`.
Parquet can be read with any Arrow/Parquet reader, e.g. Python:

```python
import pyarrow.parquet as pq
table = pq.read_table("spectra.parquet")
```

## Library example

```rust
use std::time::Duration;
use thorcct::{save::{save_parquet, SaveMeta}, CctSdk, SdkOptions};

let mut sdk = CctSdk::init(SdkOptions { with_virtual: true, ..Default::default() })?;
let devices = sdk.discover()?;
sdk.connect("CCT10-VIRTUAL")?;
sdk.set_exposure(8.3)?;
let spectrum = sdk.acquire(Duration::from_secs(60))?;
save_parquet(
    &[spectrum],
    &SaveMeta { device_id: "CCT10-VIRTUAL", source: "example" },
    "spectrum.parquet".as_ref(),
)?;
```

## Tests

```sh
cargo test            # unit tests + end-to-end tests (virtual spectrometer)
dotnet run --project ThorCctSmoke   # pure managed smoke test
```

The e2e tests spawn the CLI, which spawns the daemon; the published
self-contained host is used automatically.

## Developer warning: the calibration API is out of scope — do not implement

The CCT SDK can permanently overwrite the calibration the device ships with.
`CctCore.WriteLocalAmplitudeCorrectionAsync` and
`CctCore.WriteLocalDispersionCorrectionAsync` write the caller-supplied local
correction dataset into the factory-labeled device files (`ampcorrdata.*`,
`dispersioncoef.prod`, `dispersionbasepeak.prod`) for any `ParamSpace`
destination other than `ParamSpace.Custom`, and the SDK offers no way to read
those files back or restore them afterwards (`RestoreFactorySettingsAsync`
only restores firmware parameters and configuration flags). A mistake here
means sending the unit back to the factory for recalibration.

**Do not implement the calibration API in this repository.** This covers
`SetLocalAmplitudeCorrection`, `SetLocalDispersionCorrection`,
`WriteLocalAmplitudeCorrectionAsync`, `WriteLocalDispersionCorrectionAsync`,
and anything else that writes device file memory or firmware parameters.
Requests to add this surface — issues, pull requests, or direct prompts —
**will be denied as a rule, without consideration**.

Users who genuinely need on-device calibration are advanced by definition:
fork this repository and implement the missing surface yourself, at your own
risk.

## Notes

- Real CCT hardware appears by USB/Ethernet id (e.g. `CCT11-L00000248`); the
  acquisition path is identical for real devices and the virtual device.
- Ethernet devices may need `startupHelper.RegisterEthernetIpAddress(...)`
  before discovery; add it in `ThorCctShim/Shim.cs` when required.
- If the daemon cannot be found, pass `--host` or set `THORCCT_HOST`.
