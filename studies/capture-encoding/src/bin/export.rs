//! Converts a study capture to JSON Lines v1 for inspection.
//!
//! `export <format> <input> <output>`. The output must not exist. It is written
//! only from records that pass the container checks; a damaged or incomplete
//! input fails with an error and leaves a partial output behind for debugging.

use capture_encoding_study::container::export_jsonl;
use capture_encoding_study::with_format;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [format, input, output] = args.as_slice() else {
        eprintln!("usage: export <format> <input> <output>");
        return ExitCode::from(2);
    };
    let result = File::open(input).and_then(|input| {
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?;
        Ok((BufReader::new(input), BufWriter::new(output)))
    });
    let (input, output) = match result {
        Ok(files) => files,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match with_format!(format.as_str(), F => { export_jsonl::<F>(input, output) }) {
        Ok(records) => {
            eprintln!("exported {records} records");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("export failed: {error}");
            ExitCode::FAILURE
        }
    }
}
