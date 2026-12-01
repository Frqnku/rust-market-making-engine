//! Command line behavior that completes before any network access.

mod common;

use common::{TempDir, complete_capture};
use std::process::{Command, Output};

fn run(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mm-app"))
        .args(arguments)
        .output()
        .expect("binary runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn help_succeeds_and_documents_the_commands() {
    let output = run(&["--help"]);
    assert_eq!(output.status.code(), Some(0));
    let help = text(&output.stdout);
    for expected in [
        "--book-feed",
        "EXPERIMENTAL",
        "--verify-capture",
        "--export-capture",
        "--output",
        "never a capture or replay input",
    ] {
        assert!(help.contains(expected), "{expected}");
    }
    assert!(!help.contains("JSON Lines capture"));
}

#[test]
fn invalid_usage_exits_with_two() {
    for arguments in [
        &[][..],
        &["--capture", "a", "--mainnet", "yes"],
        &["--capture", "a", "--book-feed", "turbo"],
        &["--export-capture", "a"],
        &["--capture", "a", "--output", "b"],
    ] {
        let output = run(arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
    }
}

#[test]
fn an_existing_destination_fails_without_touching_it() {
    let directory = TempDir::new("binary");
    let path = directory.join("existing.mmcap");
    std::fs::write(&path, "keep").expect("write");
    let output = run(&["--capture", path.to_str().expect("path")]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("already exists"));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "keep");
    assert_eq!(directory.files(), ["existing.mmcap"]);
}

#[test]
fn verification_reports_qualified_and_unqualified_captures() {
    let directory = TempDir::new("verify");
    let good = directory.join("good.mmcap");
    std::fs::write(&good, complete_capture()).expect("write");
    let output = run(&["--verify-capture", good.to_str().expect("path")]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let report = text(&output.stdout);
    assert!(report.contains("QUALIFIED"), "{report}");
    assert!(report.contains("container 1 codec 1 schema 1001 v2 checksum crc32c"));
    assert!(report.contains("records 6 generations 2 snapshots 2"));

    let mut damaged = complete_capture();
    damaged[600] ^= 0x10;
    let broken = directory.join("broken.mmcap");
    std::fs::write(&broken, damaged).expect("write");
    let legacy = directory.join("legacy.jsonl");
    std::fs::write(&legacy, "{\"kind\":\"header\",\"schema_version\":1}\n").expect("write");
    for target in [broken, legacy, directory.join("absent.mmcap")] {
        let output = run(&["--verify-capture", target.to_str().expect("path")]);
        assert_eq!(output.status.code(), Some(1));
        assert!(text(&output.stderr).contains("NOT QUALIFIED"));
    }
}

#[test]
fn export_writes_json_lines_only_for_a_qualified_capture() {
    let directory = TempDir::new("export-cli");
    let good = directory.join("good.mmcap");
    std::fs::write(&good, complete_capture()).expect("write");
    let exported = directory.join("good.jsonl");
    let output = run(&[
        "--export-capture",
        good.to_str().expect("path"),
        "--output",
        exported.to_str().expect("path"),
    ]);
    // Windows offers no directory sync: published, durability not established.
    let expected = if cfg!(unix) { 0 } else { 3 };
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{}",
        text(&output.stderr)
    );
    let report = text(&output.stdout);
    assert!(report.contains("EXPORTED"));
    if cfg!(unix) {
        assert!(report.contains("durability: durable"), "{report}");
    } else {
        assert!(
            report.contains("directory entry durability not established"),
            "{report}"
        );
    }
    let lines = std::fs::read_to_string(&exported).expect("read");
    assert_eq!(
        lines.lines().count(),
        9,
        "export, header, 6 records, footer"
    );

    let mut damaged = complete_capture();
    damaged[1_200] ^= 0x01;
    let broken = directory.join("broken.mmcap");
    std::fs::write(&broken, damaged).expect("write");
    let refused = directory.join("broken.jsonl");
    let output = run(&[
        "--export-capture",
        broken.to_str().expect("path"),
        "--output",
        refused.to_str().expect("path"),
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).contains("NOT EXPORTED"));
    assert_eq!(
        directory.files(),
        ["broken.mmcap", "good.jsonl", "good.mmcap"]
    );
}
