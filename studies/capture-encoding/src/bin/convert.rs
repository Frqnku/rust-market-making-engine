//! Converts a JSON Lines v1 capture to a study format.
//!
//! `convert <format> <input.jsonl> <output>`. The output must not exist.

use capture_encoding_study::container::import_jsonl;
use capture_encoding_study::with_format;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [format, input, output] = args.as_slice() else {
        eprintln!("usage: convert <format> <input.jsonl> <output>");
        return ExitCode::from(2);
    };
    let files = File::open(input).and_then(|input| {
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?;
        Ok((BufReader::new(input), BufWriter::new(output)))
    });
    let (input, output) = match files {
        Ok(files) => files,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match with_format!(format.as_str(), F => { import_jsonl::<F>(input, output) }) {
        Ok(records) => {
            eprintln!("converted {records} records");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("conversion failed: {error}");
            ExitCode::FAILURE
        }
    }
}
