//! Diagnostic JSON Lines export: exact values, publication only after the
//! whole source qualified, and no way back into a capture reader.

mod common;

use common::{TempDir, capture_with, complete_capture, completed, header, stream};
use mm_app::capture::{
    CaptureReader, ExportError, Record, VerifyError, export_capture, export_stream, verify_capture,
};
use serde_json::{Value, json};
use std::path::Path;

fn levels(levels: &[mm_domain::BookLevel]) -> Value {
    levels
        .iter()
        .map(|level| {
            json!({
                "price_atoms": level.price.atoms().to_string(),
                "quantity_atoms": level.quantity.atoms().to_string(),
                "order_count": level.order_count,
            })
        })
        .collect()
}

/// The JSON line expected for a decoded record, built independently of the
/// exporter.
fn expected(record: &Record<'_>) -> Value {
    match *record {
        Record::GenerationStarted {
            record_seq,
            generation,
            observed_mono_ns,
        } => json!({
            "kind": "generation_started",
            "record_seq": record_seq.to_string(),
            "generation": generation.to_string(),
            "observed_mono_ns": observed_mono_ns.to_string(),
        }),
        Record::Snapshot(snapshot) => json!({
            "kind": "snapshot",
            "record_seq": snapshot.record_seq.to_string(),
            "generation": snapshot.generation.to_string(),
            "observed_mono_ns": snapshot.observed_mono_ns.to_string(),
            "instrument_id": snapshot.instrument_id,
            "source_time_unix_ms": snapshot.source_time_unix_ms.to_string(),
            "sequence": snapshot.sequence.to_string(),
            "bids": levels(snapshot.bids),
            "asks": levels(snapshot.asks),
        }),
        Record::GenerationEnded {
            record_seq,
            generation,
            observed_mono_ns,
            reason,
        } => json!({
            "kind": "generation_ended",
            "record_seq": record_seq.to_string(),
            "generation": generation.to_string(),
            "observed_mono_ns": observed_mono_ns.to_string(),
            "reason": reason.as_str(),
        }),
        Record::Footer { last_record_seq } => json!({
            "kind": "footer",
            "last_record_seq": last_record_seq.to_string(),
        }),
    }
}

fn export_bytes(capture: &[u8]) -> Result<Vec<u8>, ExportError> {
    let mut output = Vec::new();
    export_stream(CaptureReader::new(capture)?, &mut output)?;
    Ok(output)
}

#[test]
fn every_exported_value_equals_the_decoded_record() {
    for capture in [
        complete_capture(),
        capture_with(header(), completed(&stream(300, 20, 120))),
        capture_with(header(), completed(&stream(30, 64, 10))),
    ] {
        let text = String::from_utf8(export_bytes(&capture).expect("export")).expect("utf-8");
        assert!(text.ends_with('\n'));
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("json"))
            .collect();
        assert_eq!(
            lines[0],
            json!({
                "kind": "export",
                "purpose": "diagnostic export; not a capture or replay input",
                "container_version": 1,
                "codec": 1,
                "schema_id": 1001,
                "schema_version": 2,
                "checksum": "crc32c",
            })
        );
        let mut header_line = serde_json::to_value(header()).expect("header");
        header_line
            .as_object_mut()
            .expect("object")
            .insert("kind".into(), "header".into());
        assert_eq!(lines[1], header_line);

        let mut reader = CaptureReader::new(capture.as_slice()).expect("header");
        let mut index = 2;
        while let Some(record) = reader.next_record().expect("valid") {
            assert_eq!(lines[index], expected(&record), "line {index}");
            index += 1;
        }
        assert_eq!(index, lines.len());
    }
}

#[test]
fn integers_are_exported_as_exact_decimal_strings() {
    let text =
        String::from_utf8(export_bytes(&complete_capture()).expect("export")).expect("utf-8");
    let snapshot = text.lines().nth(3).expect("first snapshot");
    assert!(
        snapshot.contains(r#""quantity_atoms":"18446744073709551615""#),
        "{snapshot}"
    );
    assert!(
        snapshot.contains(r#""order_count":4294967295"#),
        "{snapshot}"
    );
    assert!(text.contains(r#""response_fingerprint":"18446744073709551615""#));
}

fn write_capture(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).expect("write capture");
}

#[test]
fn an_export_is_published_only_after_the_whole_source_qualified() {
    let directory = TempDir::new("export");
    let source = directory.join("btc.mmcap");
    write_capture(&source, &complete_capture());
    let output = directory.join("btc.jsonl");
    let report = export_capture(&source, &output).expect("export");
    assert_eq!(report.summary.records, 6);
    assert_eq!(
        report.bytes,
        std::fs::metadata(&output).expect("metadata").len()
    );
    assert_eq!(
        std::fs::read(&output).expect("read"),
        export_bytes(&complete_capture()).expect("export")
    );
    assert_eq!(directory.files(), ["btc.jsonl", "btc.mmcap"]);

    // Damage near the end: the export fails after writing most lines, and
    // neither the destination nor a partial file remains.
    let mut damaged = complete_capture();
    let last = damaged.len() - 1;
    damaged[last] ^= 0x01;
    let broken = directory.join("broken.mmcap");
    write_capture(&broken, &damaged);
    let failed = directory.join("broken.jsonl");
    assert!(matches!(
        export_capture(&broken, &failed),
        Err(ExportError::Source(VerifyError::FrameChecksum {
            frame: 8,
            ..
        }))
    ));
    let truncated = directory.join("truncated.mmcap");
    write_capture(&truncated, &complete_capture()[..1_000]);
    assert!(matches!(
        export_capture(&truncated, &directory.join("truncated.jsonl")),
        Err(ExportError::Source(VerifyError::Truncated { .. }))
    ));
    assert_eq!(
        directory.files(),
        ["broken.mmcap", "btc.jsonl", "btc.mmcap", "truncated.mmcap"]
    );
}

#[test]
fn an_existing_destination_is_never_overwritten() {
    let directory = TempDir::new("export-existing");
    let source = directory.join("btc.mmcap");
    write_capture(&source, &complete_capture());
    let output = directory.join("btc.jsonl");
    std::fs::write(&output, "keep").expect("write");
    for destination in [&output, &source] {
        assert!(matches!(
            export_capture(&source, destination),
            Err(ExportError::Destination(_))
        ));
    }
    assert_eq!(std::fs::read_to_string(&output).expect("read"), "keep");
    assert_eq!(std::fs::read(&source).expect("read"), complete_capture());
    assert_eq!(directory.files(), ["btc.jsonl", "btc.mmcap"]);
}

#[test]
fn partial_sources_are_refused_and_exports_are_not_captures() {
    let directory = TempDir::new("export-input");
    let partial = directory.join("btc.mmcap.run.partial");
    write_capture(&partial, &complete_capture());
    assert!(matches!(
        export_capture(&partial, &directory.join("out.jsonl")),
        Err(ExportError::Source(VerifyError::Partial))
    ));
    let source = directory.join("btc.mmcap");
    write_capture(&source, &complete_capture());
    let export = directory.join("btc.jsonl");
    export_capture(&source, &export).expect("export");
    // No reader accepts the export as a capture.
    assert!(matches!(
        verify_capture(&export),
        Err(VerifyError::Preamble(
            mm_app::capture::container::PreambleError::Magic
        ))
    ));
    assert!(matches!(
        export_capture(&export, &directory.join("again.jsonl")),
        Err(ExportError::Source(VerifyError::Preamble(_)))
    ));
}
