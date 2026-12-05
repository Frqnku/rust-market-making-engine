use mm_app::capture::container::{CODEC_FIXED_LAYOUT, CONTAINER_VERSION, SCHEMA_ID};
use mm_app::capture::{CaptureSummary, DirectorySync, Publication, export_capture, verify_capture};
use mm_app::cli::{AppConfig, Command, USAGE, parse};
use mm_app::consumer::{reason_name, state_name};
use mm_app::runtime;
use mm_app::session::{Outcome, SessionReport};
use mm_hyperliquid::stats::LatencySummary;
use std::fmt::{Debug, Display};
use std::path::Path;
use std::process::ExitCode;

const FAILURE: u8 = 1;
const USAGE_ERROR: u8 = 2;
/// Complete and published, but the directory entry was not confirmed durable.
const DURABILITY_UNCERTAIN: u8 = 3;

fn main() -> ExitCode {
    match parse(std::env::args_os().skip(1)) {
        Ok(Command::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Command::Verify(path)) => verify(&path),
        Ok(Command::Export { capture, output }) => export(&capture, &output),
        Ok(Command::Run(config)) => run(*config),
        Ok(Command::PricingScenario) => scenario(mm_app::pricing_scenario::run_pricing_scenario()),
        Ok(Command::InventoryScenario) => {
            scenario(mm_app::inventory_scenario::run_inventory_scenario())
        }
        Ok(Command::OrderScenario) => scenario(mm_app::scenario::run_order_scenario()),
        Ok(Command::RiskScenario) => scenario(mm_app::risk_scenario::run_risk_scenario()),
        Ok(Command::ExecutionScenario) => execution_scenario(),
        Ok(Command::TestnetObserve(path)) => match mm_app::testnet_observation::run(&path) {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("observation failed: {error}");
                ExitCode::from(FAILURE)
            }
        },
        Ok(Command::TestnetObservePlan(path)) => match mm_app::testnet_observation::plan(&path) {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("observation plan failed: {error}");
                ExitCode::from(FAILURE)
            }
        },
        Ok(Command::TestnetExecution) => {
            eprintln!(
                "Testnet execution held: venue recovery and controlled order qualification are pending"
            );
            ExitCode::from(FAILURE)
        }
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            ExitCode::from(USAGE_ERROR)
        }
    }
}

fn execution_scenario() -> ExitCode {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let serial = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("mm-execution-{}-{serial}", std::process::id()));
    if let Err(error) = fs::create_dir(&directory) {
        eprintln!("scenario directory: {error}");
        return ExitCode::from(FAILURE);
    }
    let journal = directory.join("offline.wal");
    let result = scenario(mm_app::execution_scenario::run_execution_scenario(&journal));
    let _ = fs::remove_file(journal);
    let _ = fs::remove_dir(directory);
    result
}

fn scenario(report: mm_app::scenario::ScenarioReport) -> ExitCode {
    print!("{}", report.text);
    if report.passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(FAILURE)
    }
}

fn run(config: AppConfig) -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(config.log_level)
        .with_target(false)
        .init();
    if config.session.feed.profile.is_experimental() {
        // Printed whatever the log level.
        eprintln!(
            "WARNING: --book-feed fast is EXPERIMENTAL. The `fast` parameter is absent from the \
             official Hyperliquid subscriptions page, carries 5 levels per side, and may change or \
             disappear without notice. The session never falls back to the standard stream."
        );
    }
    let path = config.capture.clone();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("mm-feed")
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: async runtime did not start: {error}");
            return ExitCode::from(FAILURE);
        }
    };
    let result = runtime.block_on(runtime::run(config));
    // Never wait for a stuck blocking operation after the drain deadline.
    runtime.shutdown_background();
    match result {
        Ok(report) => {
            print_report(&report, &path);
            if !report.is_complete() {
                ExitCode::from(FAILURE)
            } else if !report.is_durable() {
                ExitCode::from(DURABILITY_UNCERTAIN)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(FAILURE)
        }
    }
}

fn outcome<T, E: Display>(outcome: &Outcome<T, E>) -> String {
    match outcome {
        Outcome::Finished(Ok(_)) => "ok".into(),
        Outcome::Finished(Err(error)) => format!("failed: {error}"),
        Outcome::DeadlineExceeded => "failed: drain deadline exceeded".into(),
        Outcome::Panicked => "failed: panicked".into(),
    }
}

fn latency(name: &str, summary: LatencySummary) {
    println!(
        "  {name:<28} n={} p50<={:?} p99<={:?} max={:?}",
        summary.count, summary.p50, summary.p99, summary.max
    );
}

fn print_report(report: &SessionReport, path: &Path) {
    println!("session report");
    println!("  source: {}", outcome(&report.source));
    println!("  capture: {}", outcome(&report.capture));
    if let Some(capture) = report.capture.success() {
        println!(
            "  published {}: {} records, {} snapshots, {} bytes",
            path.display(),
            capture.records,
            capture.snapshots,
            capture.bytes
        );
        println!("  durability: {}", durability(&capture.publication));
    } else {
        println!("  no capture was published; inspect the .partial file");
    }
    if let Some(consumer) = &report.consumer {
        println!(
            "  order book: accepted {}, discarded {}, rejected {}, became quotable {}, final {} ({})",
            consumer.accepted,
            consumer.discarded,
            consumer.rejected,
            consumer.became_quotable,
            state_name(consumer.final_state),
            reason_name(consumer.final_state)
        );
        match &consumer.final_book {
            Some(book) => println!("  last book: {book}"),
            None => println!("  last book: none accepted"),
        }
    }
    print_fields("counters", &report.feed);
    latency("receipt to publication", report.publish_latency);
    latency("receipt to consumer dequeue", report.ingress_latency);
    latency("capture record write", report.write_latency);
    println!("  capture queue peak: {}", report.capture_backlog_peak);
    if let Some((min, max)) = report.source_age_ms {
        println!("  source age (local UTC - venue time): min {min} ms, max {max} ms");
    }
    println!("  drain: {:?}", report.drain);
    println!(
        "result: {}",
        if !report.is_complete() {
            "INCOMPLETE"
        } else if !report.is_durable() {
            "COMPLETE, DURABILITY NOT ESTABLISHED"
        } else {
            "COMPLETE"
        }
    );
}

fn print_fields(name: &str, value: &impl Debug) {
    println!("{name}: {value:#?}");
}

fn verify(path: &Path) -> ExitCode {
    match verify_capture(path) {
        Ok(summary) => {
            print_summary(path, &summary);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("NOT QUALIFIED {}: {error}", path.display());
            ExitCode::from(FAILURE)
        }
    }
}

fn export(capture: &Path, output: &Path) -> ExitCode {
    match export_capture(capture, output) {
        Ok(report) => {
            print_summary(capture, &report.summary);
            println!(
                "EXPORTED {} to {} ({} bytes, JSON Lines for inspection only)",
                capture.display(),
                output.display(),
                report.bytes
            );
            println!("  durability: {}", durability(&report.publication));
            if report.publication.is_durable() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(DURABILITY_UNCERTAIN)
            }
        }
        Err(error) => {
            eprintln!("NOT EXPORTED {}: {error}", capture.display());
            ExitCode::from(FAILURE)
        }
    }
}

fn print_summary(path: &Path, summary: &CaptureSummary) {
    let header = &summary.header;
    println!("QUALIFIED {}", path.display());
    println!(
        "  container {CONTAINER_VERSION} codec {CODEC_FIXED_LAYOUT} schema {SCHEMA_ID} v{} \
         checksum crc32c run {} environment {}",
        header.schema_version, header.run_id, header.environment
    );
    println!(
        "  instrument {} {} (id {}, szDecimals {}) profile {}",
        header.instrument.venue,
        header.instrument.symbol,
        header.instrument.instrument_id,
        header.instrument.size_decimals,
        header.config.book_profile
    );
    println!(
        "  records {} generations {} snapshots {} (one-sided {}) bytes {}",
        summary.records,
        summary.generations,
        summary.snapshots,
        summary.one_sided_snapshots,
        summary.bytes
    );
    println!("  depth range per side {:?}", summary.depth_range);
    println!("  end reasons {:?}", summary.end_reasons);
    println!(
        "  source time unix ms {:?}",
        summary.source_time_range_unix_ms
    );
    println!("  local time ns {:?}", summary.observed_range_mono_ns);
}

fn durability(publication: &Publication) -> String {
    let directory = match &publication.directory {
        DirectorySync::Synced => "durable (file and directory entry synced)".to_owned(),
        DirectorySync::Unsupported => "file synced; directory entry durability not established \
             (no directory sync on this platform)"
            .to_owned(),
        DirectorySync::Failed(error) => {
            format!(
                "file synced; directory entry durability not established (sync failed: {error})"
            )
        }
    };
    if publication.partial_left {
        format!("{directory}; the .partial name also remains")
    } else {
        directory
    }
}
