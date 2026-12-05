//! Command line parsing. Venue routing is fixed to Testnet and has no option.

use crate::session::{DEFAULT_IMBALANCE_LEVELS, SessionConfig};
use mm_domain::InstrumentId;
use mm_hyperliquid::{BookProfile, FeedConfig};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;
use tracing::level_filters::LevelFilter;

pub const USAGE: &str = "\
Public, read-only Hyperliquid Testnet market data engine.

Usage:
  mm-app --capture <PATH> [options]
  mm-app --verify-capture <PATH>
  mm-app --export-capture <PATH> --output <PATH>
  mm-app --order-scenario
  mm-app --pricing-scenario
  mm-app --inventory-scenario
  mm-app --risk-scenario
  mm-app --execution-scenario
  mm-app --testnet-observe-plan <CONFIG>
  mm-app --testnet-observe <CONFIG>
  mm-app --testnet-execution

Commands:
  --capture <PATH>              Record a new binary capture file
  --verify-capture <PATH>       Qualify a published capture
  --export-capture <PATH>       Write a qualified capture as JSON Lines to the
                                new file given by --output, for inspection only.
                                The export is never a capture or replay input.
  --order-scenario              Run the offline order and position management
                                scenario (no network, deterministic) and
                                verify its journal replay
  --pricing-scenario            Run the offline pricing and quoting scenario
  --inventory-scenario          Run the offline inventory and quoting scenario
  --risk-scenario               Run offline risk authorization and recovery
                                (no network, deterministic, no order sent):
                                features, volatility, four strategies, venue
                                normalization and repricing recommendations
  --execution-scenario          Run the durable fake-venue scenario
  --testnet-observe-plan <CONFIG> Print the read-only account campaign and its digest
  --testnet-observe <CONFIG>     Run the approved read-only account campaign
  --testnet-execution            Report the execution qualification gate

Run options:
  --symbol <NAME>               Exact perpetual symbol [default: BTC]
  --instrument-id <ID>          Local nonzero instrument ID [default: 1]
  --book-feed <standard|fast>   l2Book stream [default: standard]
                                  standard: documented, up to 20 levels per side
                                  fast: EXPERIMENTAL, 5 levels per side
  --freshness-ms <MS>           [default: 10000 standard, 3000 fast]
  --metadata-timeout-ms <MS>    [default: 5000]
  --connect-timeout-ms <MS>     [default: 5000]
  --subscribe-timeout-ms <MS>   [default: 5000]
  --max-source-age-ms <MS>      [default: 10000]
  --future-tolerance-ms <MS>    [default: 2000]
  --heartbeat-interval-ms <MS>  Below 60000 [default: 20000]
  --pong-timeout-ms <MS>        [default: 5000]
  --max-depth <N>               Levels accepted per side, 1 to 64 [default: 64]
  --imbalance-depth <N>         Levels per side of the reported book imbalance,
                                1 to 64 [default: 5]
  --max-message-bytes <N>       [default: 262144]
  --market-queue <N>            [default: 256]
  --capture-queue <N>           [default: 1024]
  --status-interval-secs <S>    [default: 10]
  --run-seconds <S>             Stop cleanly after this duration
  --log-level <LEVEL>           error, warn, info, debug, trace [default: info]
  -h, --help

Stop with Ctrl-C (or SIGTERM on Unix, Ctrl-Break on Windows). The capture is
published under <PATH> only after a clean stop.

Exit status: 0 complete and durable, 1 failed or incomplete, 2 invalid usage,
3 published but the directory entry was not confirmed durable.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppConfig {
    pub session: SessionConfig,
    pub capture: PathBuf,
    pub metadata_timeout: Duration,
    pub run_for: Option<Duration>,
    pub log_level: LevelFilter,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Run(Box<AppConfig>),
    Verify(PathBuf),
    Export { capture: PathBuf, output: PathBuf },
    OrderScenario,
    PricingScenario,
    InventoryScenario,
    RiskScenario,
    ExecutionScenario,
    TestnetObserve(PathBuf),
    TestnetObservePlan(PathBuf),
    TestnetExecution,
    Help,
}

const SCENARIO_FLAG: &str = "--order-scenario";
const PRICING_SCENARIO_FLAG: &str = "--pricing-scenario";
const INVENTORY_SCENARIO_FLAG: &str = "--inventory-scenario";
const RISK_SCENARIO_FLAG: &str = "--risk-scenario";
const EXECUTION_SCENARIO_FLAG: &str = "--execution-scenario";
const TESTNET_EXECUTION_FLAG: &str = "--testnet-execution";
const TESTNET_OBSERVE_FLAG: &str = "--testnet-observe";
const TESTNET_OBSERVE_PLAN_FLAG: &str = "--testnet-observe-plan";

const FLAGS: [&str; 20] = [
    "--capture",
    "--symbol",
    "--instrument-id",
    "--book-feed",
    "--freshness-ms",
    "--metadata-timeout-ms",
    "--connect-timeout-ms",
    "--subscribe-timeout-ms",
    "--max-source-age-ms",
    "--future-tolerance-ms",
    "--heartbeat-interval-ms",
    "--pong-timeout-ms",
    "--max-depth",
    "--imbalance-depth",
    "--max-message-bytes",
    "--market-queue",
    "--capture-queue",
    "--status-interval-secs",
    "--run-seconds",
    "--log-level",
];
const VERIFY_FLAG: &str = "--verify-capture";
const EXPORT_FLAG: &str = "--export-capture";
const OUTPUT_FLAG: &str = "--output";

struct Values(Vec<(&'static str, OsString)>);

impl Values {
    fn raw(&self, flag: &str) -> Option<&OsString> {
        self.0
            .iter()
            .find(|(name, _)| *name == flag)
            .map(|(_, value)| value)
    }

    fn text(&self, flag: &str) -> Result<Option<&str>, String> {
        self.raw(flag)
            .map(|value| {
                value
                    .to_str()
                    .ok_or_else(|| format!("{flag} is not valid Unicode"))
            })
            .transpose()
    }

    fn number(&self, flag: &str) -> Result<Option<u64>, String> {
        self.text(flag)?
            .map(|text| {
                text.parse::<u64>()
                    .ok()
                    .filter(|&value| value > 0)
                    .ok_or_else(|| format!("{flag} expects a positive integer, got {text:?}"))
            })
            .transpose()
    }

    fn millis(&self, flag: &str, target: &mut Duration) -> Result<(), String> {
        if let Some(value) = self.number(flag)? {
            *target = Duration::from_millis(value);
        }
        Ok(())
    }

    fn size(&self, flag: &str, target: &mut usize) -> Result<(), String> {
        if let Some(value) = self.number(flag)? {
            *target = usize::try_from(value).map_err(|_| format!("{flag} is too large"))?;
        }
        Ok(())
    }
}

/// Parses arguments without the program name. Both `--flag value` and
/// `--flag=value` are accepted; each flag appears at most once.
pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut arguments = arguments.into_iter();
    let mut values = Values(Vec::new());
    let mut scenario = None;
    while let Some(argument) = arguments.next() {
        let text = argument.to_str();
        if matches!(text, Some("-h" | "--help")) {
            return Ok(Command::Help);
        }
        if let Some((flag, command)) = match text {
            Some(SCENARIO_FLAG) => Some((SCENARIO_FLAG, Command::OrderScenario)),
            Some(PRICING_SCENARIO_FLAG) => Some((PRICING_SCENARIO_FLAG, Command::PricingScenario)),
            Some(INVENTORY_SCENARIO_FLAG) => {
                Some((INVENTORY_SCENARIO_FLAG, Command::InventoryScenario))
            }
            Some(RISK_SCENARIO_FLAG) => Some((RISK_SCENARIO_FLAG, Command::RiskScenario)),
            Some(EXECUTION_SCENARIO_FLAG) => {
                Some((EXECUTION_SCENARIO_FLAG, Command::ExecutionScenario))
            }
            Some(TESTNET_EXECUTION_FLAG) => {
                Some((TESTNET_EXECUTION_FLAG, Command::TestnetExecution))
            }
            _ => None,
        } {
            if scenario.replace((flag, command)).is_some() {
                return Err(format!("{flag} takes no other option"));
            }
            continue;
        }
        let (name, inline) = match text.and_then(|text| text.split_once('=')) {
            Some((name, value)) => (Some(name), Some(OsString::from(value))),
            None => (text, None),
        };
        let flag = name
            .and_then(|name| {
                FLAGS
                    .iter()
                    .chain([
                        &VERIFY_FLAG,
                        &EXPORT_FLAG,
                        &OUTPUT_FLAG,
                        &TESTNET_OBSERVE_FLAG,
                        &TESTNET_OBSERVE_PLAN_FLAG,
                    ])
                    .find(|&&flag| flag == name)
            })
            .ok_or_else(|| format!("unknown argument {argument:?}"))?;
        let value = match inline {
            Some(value) => value,
            None => arguments
                .next()
                .filter(|value| !value.to_str().is_some_and(|v| v.starts_with("--")))
                .ok_or_else(|| format!("{flag} needs a value"))?,
        };
        if value.is_empty() {
            return Err(format!("{flag} needs a value"));
        }
        if values.raw(flag).is_some() {
            return Err(format!("{flag} is given more than once"));
        }
        values.0.push((flag, value));
    }

    if let Some((flag, command)) = scenario {
        if !values.0.is_empty() {
            return Err(format!("{flag} takes no other option"));
        }
        return Ok(command);
    }
    if let Some(path) = values.raw(VERIFY_FLAG) {
        if values.0.len() != 1 {
            return Err(format!("{VERIFY_FLAG} takes no other option"));
        }
        return Ok(Command::Verify(path.into()));
    }
    if let Some(path) = values.raw(TESTNET_OBSERVE_FLAG) {
        if values.0.len() != 1 {
            return Err(format!(
                "{TESTNET_OBSERVE_FLAG} takes only a configuration file"
            ));
        }
        return Ok(Command::TestnetObserve(path.into()));
    }
    if let Some(path) = values.raw(TESTNET_OBSERVE_PLAN_FLAG) {
        if values.0.len() != 1 {
            return Err(format!(
                "{TESTNET_OBSERVE_PLAN_FLAG} takes only a configuration file"
            ));
        }
        return Ok(Command::TestnetObservePlan(path.into()));
    }
    if let Some(capture) = values.raw(EXPORT_FLAG) {
        let output = values
            .raw(OUTPUT_FLAG)
            .ok_or(format!("{EXPORT_FLAG} requires {OUTPUT_FLAG} <PATH>"))?;
        if values.0.len() != 2 {
            return Err(format!("{EXPORT_FLAG} takes only {OUTPUT_FLAG}"));
        }
        return Ok(Command::Export {
            capture: capture.into(),
            output: output.into(),
        });
    }
    if values.raw(OUTPUT_FLAG).is_some() {
        return Err(format!("{OUTPUT_FLAG} applies only to {EXPORT_FLAG}"));
    }

    let capture = values
        .raw("--capture")
        .map(PathBuf::from)
        .ok_or("--capture <PATH> is required")?;
    let profile = match values.text("--book-feed")? {
        None => BookProfile::default(),
        Some(name) => BookProfile::parse(name)
            .ok_or_else(|| format!("--book-feed expects standard or fast, got {name:?}"))?,
    };
    let instrument = match values.number("--instrument-id")? {
        None => 1,
        Some(id) => u32::try_from(id).map_err(|_| "--instrument-id exceeds u32")?,
    };
    let instrument = InstrumentId::new(instrument).ok_or("--instrument-id must be nonzero")?;
    let symbol = values.text("--symbol")?.unwrap_or("BTC");
    let mut feed = FeedConfig::testnet(symbol, instrument, profile);
    values.millis("--freshness-ms", &mut feed.freshness)?;
    values.millis("--connect-timeout-ms", &mut feed.connect_timeout)?;
    values.millis("--subscribe-timeout-ms", &mut feed.subscribe_timeout)?;
    values.millis("--max-source-age-ms", &mut feed.max_source_age)?;
    values.millis("--future-tolerance-ms", &mut feed.future_tolerance)?;
    values.millis("--heartbeat-interval-ms", &mut feed.heartbeat_interval)?;
    values.millis("--pong-timeout-ms", &mut feed.pong_timeout)?;
    values.size("--max-depth", &mut feed.max_depth)?;
    values.size("--max-message-bytes", &mut feed.max_message_bytes)?;

    let mut session = SessionConfig {
        feed,
        market_queue: 256,
        capture_queue: 1_024,
        status_interval: Duration::from_secs(10),
        imbalance_levels: DEFAULT_IMBALANCE_LEVELS,
    };
    values.size("--market-queue", &mut session.market_queue)?;
    values.size("--capture-queue", &mut session.capture_queue)?;
    values.size("--imbalance-depth", &mut session.imbalance_levels)?;
    if let Some(seconds) = values.number("--status-interval-secs")? {
        session.status_interval = Duration::from_secs(seconds);
    }
    session.validate().map_err(|error| error.to_string())?;

    let mut metadata_timeout = Duration::from_secs(5);
    values.millis("--metadata-timeout-ms", &mut metadata_timeout)?;
    if metadata_timeout > Duration::from_secs(60) {
        return Err("--metadata-timeout-ms must be at most 60000".into());
    }
    let log_level = match values.text("--log-level")? {
        None => LevelFilter::INFO,
        Some(name) => name
            .parse()
            .map_err(|_| format!("--log-level does not accept {name:?}"))?,
    };
    Ok(Command::Run(Box::new(AppConfig {
        session,
        capture,
        metadata_timeout,
        run_for: values.number("--run-seconds")?.map(Duration::from_secs),
        log_level,
    })))
}

#[cfg(test)]
mod tests {
    use super::{AppConfig, Command, parse};
    use mm_hyperliquid::BookProfile;
    use std::path::PathBuf;
    use std::time::Duration;

    fn command(arguments: &[&str]) -> Result<Command, String> {
        parse(arguments.iter().map(|argument| (*argument).into()))
    }

    fn run(arguments: &[&str]) -> AppConfig {
        match command(arguments) {
            Ok(Command::Run(config)) => *config,
            other => panic!("{arguments:?} gave {other:?}"),
        }
    }

    #[test]
    fn specification_command_uses_the_documented_defaults() {
        let config = run(&["--symbol", "BTC", "--capture", "./btc-testnet.mmcap"]);
        assert_eq!(config.capture, PathBuf::from("./btc-testnet.mmcap"));
        assert_eq!(config.session.feed.symbol, "BTC");
        assert_eq!(config.session.feed.instrument.get(), 1);
        assert_eq!(config.session.feed.profile, BookProfile::Standard);
        assert_eq!(config.session.feed.freshness, Duration::from_secs(10));
        assert_eq!(config.session.market_queue, 256);
        assert_eq!(config.session.capture_queue, 1_024);
        assert_eq!(config.metadata_timeout, Duration::from_secs(5));
        assert_eq!(config.run_for, None);
        assert_eq!(config.session.feed.max_depth, 64);
        assert_eq!(config.session.imbalance_levels, 5);
    }

    #[test]
    fn fast_profile_is_explicit_and_changes_only_its_freshness_default() {
        let fast = run(&["--capture", "a", "--book-feed", "fast"]);
        assert_eq!(fast.session.feed.profile, BookProfile::Fast);
        assert_eq!(fast.session.feed.freshness, Duration::from_secs(3));
        let overridden = run(&["--capture=a", "--freshness-ms=7000", "--book-feed=fast"]);
        assert_eq!(overridden.session.feed.freshness, Duration::from_secs(7));
    }

    #[test]
    fn options_are_applied() {
        let config = run(&[
            "--capture",
            "a",
            "--symbol",
            "ETH",
            "--instrument-id",
            "2",
            "--market-queue",
            "4",
            "--capture-queue",
            "8",
            "--run-seconds",
            "30",
            "--status-interval-secs",
            "1",
            "--log-level",
            "debug",
        ]);
        assert_eq!(config.session.feed.symbol, "ETH");
        assert_eq!(config.session.feed.instrument.get(), 2);
        assert_eq!(config.session.market_queue, 4);
        assert_eq!(config.session.capture_queue, 8);
        assert_eq!(config.run_for, Some(Duration::from_secs(30)));
        let book = run(&[
            "--capture",
            "a",
            "--max-depth",
            "64",
            "--imbalance-depth",
            "64",
        ]);
        assert_eq!(book.session.feed.max_depth, 64);
        assert_eq!(book.session.imbalance_levels, 64);
    }

    #[test]
    fn invalid_usage_is_rejected() {
        for arguments in [
            &[][..],
            &["--symbol", "BTC"],
            &["--capture"],
            &["--capture", "--symbol", "BTC"],
            &["--capture="],
            &["--capture", "a", "--capture", "b"],
            &["--capture", "a", "--url", "wss://example"],
            &["--capture", "a", "--book-feed", "auto"],
            &["--capture", "a", "--market-queue", "0"],
            &["--capture", "a", "--market-queue", "65537"],
            &["--capture", "a", "--freshness-ms", "-1"],
            &["--capture", "a", "--instrument-id", "0"],
            &["--capture", "a", "--instrument-id", "4294967296"],
            &["--capture", "a", "--heartbeat-interval-ms", "60000"],
            &["--capture", "a", "--metadata-timeout-ms", "60001"],
            &["--capture", "a", "--log-level", "loud"],
            &["--capture", "a", "--max-depth", "65"],
            &["--capture", "a", "--max-depth", "1024"],
            &["--capture", "a", "--imbalance-depth", "0"],
            &["--capture", "a", "--imbalance-depth", "65"],
            &["--verify-capture", "a", "--capture", "b"],
            &["--verify-capture", "a", "--output", "b"],
            &["--export-capture", "a"],
            &["--export-capture", "a", "--output", "b", "--symbol", "BTC"],
            &["--export-capture", "a", "--verify-capture", "b"],
            &["--capture", "a", "--output", "b"],
            &["--output", "b"],
        ] {
            assert!(command(arguments).is_err(), "{arguments:?}");
        }
    }

    #[test]
    fn help_verify_and_export_are_recognized() {
        assert_eq!(command(&["--help"]), Ok(Command::Help));
        assert_eq!(command(&["--capture", "a", "-h"]), Ok(Command::Help));
        assert_eq!(
            command(&["--verify-capture", "x.mmcap"]),
            Ok(Command::Verify("x.mmcap".into()))
        );
        let export = Command::Export {
            capture: "x.mmcap".into(),
            output: "x.jsonl".into(),
        };
        assert_eq!(
            command(&["--export-capture", "x.mmcap", "--output", "x.jsonl"]),
            Ok(export.clone())
        );
        assert_eq!(
            command(&["--output=x.jsonl", "--export-capture=x.mmcap"]),
            Ok(export)
        );
    }
}
