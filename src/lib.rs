//! Safe Rust wrapper around the Thorlabs Compact Spectrometer C# SDK
//! (`Thorlabs.ManagedDevice.CompactSpectrographDriver`, a.k.a. the CCT SDK).
//!
//! The managed SDK runs inside the `ThorCctHost` sidecar process (built from
//! `ThorCctHost/`); this crate drives it over a JSON-lines protocol and
//! exposes a typed, synchronous API.

pub mod save;

mod daemon;

use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SdkError {
    #[error("{0}")]
    Host(String),
    #[error("SDK command failed: {message}")]
    Command { message: String },
}

/// A single acquired spectrum.
#[derive(Debug, Clone)]
pub struct Spectrum {
    /// UTC acquisition timestamp.
    pub acquired: DateTime<Utc>,
    /// Hardware tick stamp (id number or microseconds since start).
    pub tick: u64,
    /// Sensor exposure in ms.
    pub exposure_ms: f32,
    /// Number of frames averaged in the spectrometer hardware.
    pub hw_average: i32,
    /// Whether the acquisition was triggered externally.
    pub triggered: bool,
    /// Whether amplitude correction was applied.
    pub amplitude_corrected: bool,
    /// X axis values in nm.
    pub wavelength_nm: Vec<f64>,
    /// Y axis values in counts.
    pub intensity_counts: Vec<f64>,
}

impl Spectrum {
    pub fn len(&self) -> usize {
        self.intensity_counts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.intensity_counts.is_empty()
    }
}

/// Static properties of a connected spectrometer.
#[derive(Debug, Clone, Default)]
pub struct DeviceInfo {
    pub firmware: String,
    pub electronics_id: String,
    pub resolution_adc: i32,
    pub client_limit_exposure_ms: f32,
    pub hardware_started_unix_ms: i64,
}

/// Options for [`CctSdk::init`].
#[derive(Debug, Clone, Default)]
pub struct SdkOptions {
    /// `Microsoft.Extensions.Logging.LogLevel`: 0=Trace .. 5=Critical, 6=None.
    /// SDK log output is forwarded to stderr.
    pub log_level: i32,
    /// Enable the built-in virtual spectrometer (`CCT10-VIRTUAL`).
    pub with_virtual: bool,
    /// Explicit path to the `ThorCctHost` daemon (self-contained executable
    /// or `ThorCctHost.dll`).
    pub host_path: Option<PathBuf>,
    /// Explicit path to a `dotnet` muxer (for the DLL daemon variant).
    pub dotnet_path: Option<PathBuf>,
}

pub const VIRTUAL_DEVICE_ID: &str = "CCT10-VIRTUAL";

/// A CCT SDK session running in the host daemon.
pub struct CctSdk {
    daemon: daemon::Daemon,
    disposed: bool,
}

impl CctSdk {
    /// Locate/start the host daemon and initialize the SDK workflow.
    pub fn init(options: SdkOptions) -> Result<Self, SdkError> {
        let host =
            daemon::locate_host(options.host_path.as_deref(), options.dotnet_path.as_deref())
                .map_err(SdkError::Host)?;
        let daemon = daemon::Daemon::spawn(&host, options.log_level, options.with_virtual)?;
        Ok(Self {
            daemon,
            disposed: false,
        })
    }

    /// Discover connected spectrometers (USB / Ethernet, plus the virtual
    /// device when enabled).
    pub fn discover(&mut self) -> Result<Vec<String>, SdkError> {
        let response = self.daemon.request("discover", json!({}))?;
        parse_string_array(&response, "devices")
    }

    /// Connect to a spectrometer by device id.
    pub fn connect(&mut self, device_id: &str) -> Result<(), SdkError> {
        self.daemon
            .request("connect", json!({ "deviceId": device_id }))
            .map(|_| ())
    }

    /// Query static properties of the connected spectrometer.
    pub fn device_info(&mut self) -> Result<DeviceInfo, SdkError> {
        let response = self.daemon.request("deviceInfo", json!({}))?;
        let info = field(&response, "firmware")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let electronics_id = field(&response, "electronicsId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(DeviceInfo {
            firmware: info,
            electronics_id,
            resolution_adc: field(&response, "resolutionAdc")
                .and_then(Value::as_i64)
                .unwrap_or_default() as i32,
            client_limit_exposure_ms: field(&response, "clientLimitExposureMs")
                .and_then(Value::as_f64)
                .unwrap_or_default() as f32,
            hardware_started_unix_ms: field(&response, "hardwareStartedUnixMs")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
        })
    }

    /// Set the sensor exposure (integration time) in ms.
    pub fn set_exposure(&mut self, exposure_ms: f32) -> Result<(), SdkError> {
        self.daemon
            .request("setExposure", json!({ "exposureMs": exposure_ms }))
            .map(|_| ())
    }

    /// Set the number of frames averaged in the spectrometer hardware.
    pub fn set_hw_average(&mut self, frames: u32) -> Result<(), SdkError> {
        self.daemon
            .request("setHwAverage", json!({ "frames": frames }))
            .map(|_| ())
    }

    /// Apply (default) or disable amplitude correction of measured intensities.
    pub fn set_amplitude_correction(&mut self, enabled: bool) -> Result<(), SdkError> {
        self.daemon
            .request("setAmplitudeCorrection", json!({ "enabled": enabled }))
            .map(|_| ())
    }

    pub fn reset_dark(&mut self) -> Result<(), SdkError> {
        self.daemon.request("resetDark", json!({})).map(|_| ())
    }

    /// Drop the background spectrum stored in the device.
    pub fn reset_background(&mut self) -> Result<(), SdkError> {
        self.daemon
            .request("resetBackground", json!({}))
            .map(|_| ())
    }

    /// Close the shutter, update the dark spectrum and reopen the shutter.
    pub fn update_dark(&mut self, shutter_delay_ms: u32) -> Result<(), SdkError> {
        self.daemon
            .request("updateDark", json!({ "delayMs": shutter_delay_ms }))
            .map(|_| ())
    }

    /// Capture a new background spectrum with the shutter open (ambient-light
    /// reference; the dark spectrum is subtracted from it automatically).
    /// The background is subtracted from subsequent acquisitions.
    /// Real hardware only - the virtual spectrometer rejects this.
    pub fn update_background(&mut self, shutter_delay_ms: u32) -> Result<(), SdkError> {
        self.daemon
            .request("updateBackground", json!({ "delayMs": shutter_delay_ms }))
            .map(|_| ())
    }

    /// Acquire a single spectrum.
    pub fn acquire(&mut self, timeout: Duration) -> Result<Spectrum, SdkError> {
        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let response = self
            .daemon
            .request("acquire", json!({ "timeoutMs": timeout_ms }))?;
        let spectrum = field(&response, "spectrum")
            .ok_or_else(|| SdkError::Host("acquire response missing spectrum".into()))?;

        let acquired_unix_ms = spectrum
            .get("acquiredUnixMs")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        Ok(Spectrum {
            acquired: DateTime::from_timestamp_millis(acquired_unix_ms).unwrap_or_default(),
            tick: spectrum
                .get("tick")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            exposure_ms: spectrum
                .get("exposureMs")
                .and_then(Value::as_f64)
                .unwrap_or_default() as f32,
            hw_average: spectrum
                .get("hwAverage")
                .and_then(Value::as_i64)
                .unwrap_or_default() as i32,
            triggered: spectrum
                .get("triggered")
                .and_then(Value::as_bool)
                .unwrap_or_default(),
            amplitude_corrected: spectrum
                .get("amplitudeCorrected")
                .and_then(Value::as_bool)
                .unwrap_or_default(),
            wavelength_nm: decode_doubles(spectrum, "wavelength")?,
            intensity_counts: decode_doubles(spectrum, "intensity")?,
        })
    }

    /// Release the SDK objects inside the daemon.
    pub fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        let _ = self.daemon.request("dispose", json!({}));
    }
}

impl Drop for CctSdk {
    fn drop(&mut self) {
        self.dispose();
        self.daemon.shutdown();
    }
}

fn field<'a>(response: &'a Value, name: &str) -> Option<&'a Value> {
    response.get(name)
}

fn parse_string_array(response: &Value, key: &str) -> Result<Vec<String>, SdkError> {
    let values = field(response, key)
        .and_then(Value::as_array)
        .ok_or_else(|| SdkError::Host(format!("response missing {key}")))?;
    Ok(values
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect())
}

fn decode_doubles(spectrum: &Value, key: &str) -> Result<Vec<f64>, SdkError> {
    let encoded = spectrum
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default();
    if encoded.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| SdkError::Host(format!("decoding {key}: {e}")))?;
    if bytes.len() % 8 != 0 {
        return Err(SdkError::Host(format!(
            "decoding {key}: length {} is not a multiple of 8",
            bytes.len()
        )));
    }
    Ok(bytes
        .chunks_exact(8)
        .map(|c| f64::from_le_bytes(c.try_into().expect("8 bytes")))
        .collect())
}
