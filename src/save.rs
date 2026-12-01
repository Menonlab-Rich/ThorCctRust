//! Saving acquired spectra as Parquet (long format) or CSV.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use arrow::array::{BooleanArray, Float64Array, Int64Array, UInt64Array};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use parquet::arrow::ArrowWriter;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;

use crate::{SdkError, Spectrum};

/// Long-format column names, shared by the Parquet and CSV writers.
pub const COLUMNS: [&str; 9] = [
    "spectrum_index",
    "acquired_utc_ms",
    "tick",
    "exposure_ms",
    "hw_average",
    "triggered",
    "amplitude_corrected",
    "wavelength_nm",
    "intensity_counts",
];

/// Optional file-level metadata embedded in the Parquet schema.
#[derive(Debug, Clone, Default)]
pub struct SaveMeta<'a> {
    pub device_id: &'a str,
    pub source: &'a str,
}

/// Save spectra as a Parquet file, one row per data point (long format).
pub fn save_parquet(
    spectra: &[Spectrum],
    meta: &SaveMeta<'_>,
    path: &Path,
) -> Result<(), SdkError> {
    let mut spectrum_index = Vec::new();
    let mut acquired_utc_ms = Vec::new();
    let mut tick = Vec::new();
    let mut exposure_ms = Vec::new();
    let mut hw_average = Vec::new();
    let mut triggered = Vec::new();
    let mut amplitude_corrected = Vec::new();
    let mut wavelength_nm = Vec::new();
    let mut intensity_counts = Vec::new();

    for (index, spectrum) in spectra.iter().enumerate() {
        let len = spectrum.wavelength_nm.len().min(spectrum.intensity_counts.len());
        for i in 0..len {
            spectrum_index.push(index as i64);
            acquired_utc_ms.push(spectrum.acquired.timestamp_millis());
            tick.push(spectrum.tick);
            exposure_ms.push(spectrum.exposure_ms as f64);
            hw_average.push(spectrum.hw_average as i64);
            triggered.push(spectrum.triggered);
            amplitude_corrected.push(spectrum.amplitude_corrected);
            wavelength_nm.push(spectrum.wavelength_nm[i]);
            intensity_counts.push(spectrum.intensity_counts[i]);
        }
    }

    let schema = build_schema(meta);
    let batch = RecordBatch::try_new(
        SchemaRef::new(schema),
        vec![
            Arc::new(Int64Array::from(spectrum_index)),
            Arc::new(Int64Array::from(acquired_utc_ms)),
            Arc::new(UInt64Array::from(tick)),
            Arc::new(Float64Array::from(exposure_ms)),
            Arc::new(Int64Array::from(hw_average)),
            Arc::new(BooleanArray::from(triggered)),
            Arc::new(BooleanArray::from(amplitude_corrected)),
            Arc::new(Float64Array::from(wavelength_nm)),
            Arc::new(Float64Array::from(intensity_counts)),
        ],
    )
    .map_err(|e| SdkError::Host(format!("building record batch: {e}")))?;

    let file = std::fs::File::create(path)
        .map_err(|e| SdkError::Host(format!("creating {}: {e}", path.display())))?;
    let props = WriterProperties::builder()
        .set_key_value_metadata(Some(vec![
            KeyValue::new("device_id".to_string(), meta.device_id.to_string()),
            KeyValue::new("source".to_string(), meta.source.to_string()),
        ]))
        .build();
    let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(props))
        .map_err(|e| SdkError::Host(format!("opening parquet writer: {e}")))?;
    writer
        .write(&batch)
        .map_err(|e| SdkError::Host(format!("writing parquet: {e}")))?;
    writer
        .close()
        .map_err(|e| SdkError::Host(format!("closing parquet: {e}")))?;
    Ok(())
}

/// Save spectra as CSV, one row per data point (same long format columns).
pub fn save_csv(spectra: &[Spectrum], path: &Path) -> Result<(), SdkError> {
    let file = std::fs::File::create(path)
        .map_err(|e| SdkError::Host(format!("creating {}: {e}", path.display())))?;
    let mut writer = csv::Writer::from_writer(file);

    writer
        .write_record(COLUMNS)
        .map_err(|e| SdkError::Host(format!("writing csv header: {e}")))?;

    for (index, spectrum) in spectra.iter().enumerate() {
        let len = spectrum.wavelength_nm.len().min(spectrum.intensity_counts.len());
        for i in 0..len {
            let row = [
                index.to_string(),
                spectrum.acquired.timestamp_millis().to_string(),
                spectrum.tick.to_string(),
                (spectrum.exposure_ms as f64).to_string(),
                spectrum.hw_average.to_string(),
                (spectrum.triggered as u8).to_string(),
                (spectrum.amplitude_corrected as u8).to_string(),
                spectrum.wavelength_nm[i].to_string(),
                spectrum.intensity_counts[i].to_string(),
            ];
            writer
                .write_record(&row)
                .map_err(|e| SdkError::Host(format!("writing csv row: {e}")))?;
        }
    }

    writer
        .flush()
        .map_err(|e| SdkError::Host(format!("flushing csv: {e}")))?;
    Ok(())
}

fn build_schema(meta: &SaveMeta<'_>) -> Schema {
    let fields: Vec<Field> = COLUMNS
        .iter()
        .zip([
            DataType::Int64,
            DataType::Int64,
            DataType::UInt64,
            DataType::Float64,
            DataType::Int64,
            DataType::Boolean,
            DataType::Boolean,
            DataType::Float64,
            DataType::Float64,
        ])
        .map(|(name, ty)| Field::new(*name, ty, false))
        .collect();

    let mut metadata = HashMap::new();
    metadata.insert("device_id".to_string(), meta.device_id.to_string());
    metadata.insert("source".to_string(), meta.source.to_string());
    Schema::new(fields).with_metadata(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Spectrum;
    use chrono::Utc;

    fn sample() -> Spectrum {
        Spectrum {
            acquired: Utc::now(),
            tick: 1,
            exposure_ms: 1.0,
            hw_average: 1,
            triggered: false,
            amplitude_corrected: false,
            wavelength_nm: vec![1.0, 2.0],
            intensity_counts: vec![3.0, 4.0],
        }
    }

    #[test]
    fn parquet_metadata_roundtrip() {
        let dir = std::env::temp_dir().join("thorcct-save-test-parquet");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.parquet");
        save_parquet(
            &[sample()],
            &SaveMeta {
                device_id: "CCT10-VIRTUAL",
                source: "test",
            },
            &path,
        )
        .unwrap();

        let file = std::fs::File::open(&path).unwrap();
        let builder = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
            .unwrap();
        let kv = builder
            .metadata()
            .file_metadata()
            .key_value_metadata()
            .cloned()
            .unwrap_or_default();
        let device_id = kv
            .iter()
            .find(|kv| kv.key == "device_id")
            .and_then(|kv| kv.value.clone());
        assert_eq!(device_id.as_deref(), Some("CCT10-VIRTUAL"), "kv: {kv:?}");
        let mut reader = builder.build().unwrap();
        let batch = reader.next().unwrap().unwrap();
        assert_eq!(batch.num_rows(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn csv_roundtrip() {
        let dir = std::env::temp_dir().join("thorcct-save-test-csv");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.csv");
        save_csv(&[sample()], &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("spectrum_index,acquired_utc_ms"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
