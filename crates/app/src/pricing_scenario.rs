//! Offline pricing scenario (`mm-app --pricing-scenario`).
//!
//! Deterministic, no network, virtual monotonic time: the same binary gives
//! the same output byte for byte, and the floating-point diagnostics are
//! bit-identical across platforms (ADR 0011). Four strategies price the same
//! market observations. Orders appear only in the offline trading state
//! (simulation mode) to exercise repricing; nothing is sent anywhere.
//!
//! Every parameter below is ILLUSTRATIVE: chosen to exercise the code, not
//! calibrated, and not a trading recommendation.

use mm_domain::{
    BookLevel, ClientOrderId, CurrencyId, ExchangeOrderId, ExecutionId, FairValue, Fee, FeeRate,
    InstrumentId, MAX_BOOK_DEPTH, OrderParams, PartsPerMillion, Price, Quantity, Rounding,
    SessionId, Side, SignedQuantity, UnixMillis, ValidatedBookSnapshot,
};
use mm_engine::pricing::features::{FairValueSource, FeatureConfig};
use mm_engine::pricing::quote::{CrossingPolicy, QuoteQuantityConfig, SideQuote};
use mm_engine::pricing::repricing::{Recommendation, ReplaceMode, RepricingConfig};
use mm_engine::pricing::strategy::{
    AsHorizon, AvellanedaStoikovConfig, DynamicSpreadConfig, FeeAssumptions, FixedSpreadConfig,
    InventorySkewConfig, SpreadCapPolicy, SpreadDetail, SpreadDistance, StrategyConfig,
    VolatilityFallback,
};
use mm_engine::pricing::volatility::{VolatilityConfig, VolatilityState};
use mm_engine::pricing::{PricingConfig, PricingEngine, PricingReport};
use mm_engine::{
    ExecutionEvent, ExecutionMode, Fill, GenerationGate, Input, MarketDataUpdate, MonotonicNanos,
    OrderBook, OrderRef, Outcome, TradingConfig, TradingState,
};
use std::fmt::Write as _;
use std::num::{NonZeroU8, NonZeroU64};
use std::time::Duration;

use crate::scenario::ScenarioReport;

const USD: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;
/// Session of the scenario's offline trading state; never leaves the process.
const SESSION: u64 = 0x0000_0000_5CE0_0005;

fn instrument() -> InstrumentId {
    InstrumentId::new(1).unwrap_or_else(|| unreachable!("nonzero"))
}

fn usd_currency() -> CurrencyId {
    CurrencyId::new(1).unwrap_or_else(|| unreachable!("nonzero"))
}

fn price(atoms: u64) -> Price {
    Price::from_atoms(atoms).unwrap_or_else(|| unreachable!("positive"))
}

/// Exact decimal rendering of `atoms` at six decimals, trailing zeros trimmed.
fn decimal(atoms: i128) -> String {
    SignedQuantity::from_atoms(atoms).to_string()
}

fn usd(atoms: u64) -> String {
    decimal(i128::from(atoms))
}

/// BTC perpetual rules from the Lot 02 Testnet metadata (szDecimals 5) and
/// the documented Hyperliquid tick and lot rules; no minimum notional.
fn constraints() -> mm_domain::InstrumentConstraints {
    mm_hyperliquid::perpetual_constraints(instrument(), 5, None)
        .unwrap_or_else(|_| unreachable!("valid rules"))
}

fn skew(sensitivity_usd: u64) -> InventorySkewConfig {
    InventorySkewConfig {
        target: SignedQuantity::ZERO,
        sensitivity: sensitivity_usd * USD,
        max_shift: 50 * USD,
    }
}

pub(crate) fn base_config(strategy: StrategyConfig, fair_value: FairValueSource) -> PricingConfig {
    PricingConfig {
        instrument: instrument(),
        features: FeatureConfig {
            depth_levels: NonZeroU8::new(5).unwrap_or_else(|| unreachable!("nonzero")),
            max_book_age: Duration::from_secs(10),
        },
        fair_value,
        volatility: VolatilityConfig {
            half_life: Duration::from_secs(60),
            min_samples: 5,
            min_elapsed: Duration::from_secs(5),
            max_gap: Duration::from_secs(30),
            max_staleness: Duration::from_secs(15),
            max_abs_return: 0.05,
        },
        strategy,
        quantity: QuoteQuantityConfig {
            bid: Quantity::from_atoms(1_000),
            ask: Quantity::from_atoms(1_000),
        },
        constraints: constraints(),
        crossing: CrossingPolicy::Suppress,
        quote_validity: Duration::from_secs(5),
        repricing: RepricingConfig {
            risk_tolerance: 0,
            opportunity_tolerance: 2 * USD,
            quantity_tolerance: Quantity::from_atoms(0),
            min_interval: Duration::from_secs(2),
            max_order_age: Duration::from_secs(60),
            replace_mode: ReplaceMode::CancelReplace,
        },
    }
}

/// The four illustrative strategies compared on identical observations.
fn strategies() -> [(&'static str, PricingConfig); 4] {
    [
        (
            "A fixed",
            base_config(
                StrategyConfig::FixedSpread(FixedSpreadConfig {
                    half_spread: SpreadDistance::Atoms(5 * USD),
                    inventory: None,
                }),
                FairValueSource::Midpoint,
            ),
        ),
        (
            "B fixed+skew",
            base_config(
                StrategyConfig::FixedSpread(FixedSpreadConfig {
                    half_spread: SpreadDistance::Relative(PartsPerMillion::new(300)),
                    inventory: Some(skew(100)),
                }),
                FairValueSource::Microprice,
            ),
        ),
        (
            "C dynamic",
            base_config(
                StrategyConfig::DynamicSpread(DynamicSpreadConfig {
                    min_half_spread: SpreadDistance::Atoms(5 * USD),
                    max_half_spread: SpreadDistance::Atoms(200 * USD),
                    fees: FeeAssumptions {
                        maker: FeeRate::from_ppm(150),
                        taker: FeeRate::from_ppm(450),
                    },
                    adverse_selection: SpreadDistance::Relative(PartsPerMillion::new(50)),
                    volatility_multiplier: 1.0,
                    volatility_horizon: Duration::from_secs(30),
                    market_spread_fraction: PartsPerMillion::new(500_000),
                    volatility_fallback: VolatilityFallback::NoQuote,
                    cap: SpreadCapPolicy::Suppress,
                    inventory: Some(skew(100)),
                }),
                FairValueSource::Midpoint,
            ),
        ),
        (
            "D avellaneda",
            base_config(
                StrategyConfig::AvellanedaStoikov(AvellanedaStoikovConfig {
                    risk_aversion: 0.01,
                    arrival_decay: 0.5,
                    horizon: AsHorizon::Rolling(Duration::from_secs(60)),
                    target: SignedQuantity::ZERO,
                    max_shift: 50 * USD,
                    max_half_spread: 200 * USD,
                    volatility_fallback: VolatilityFallback::NoQuote,
                    cap: SpreadCapPolicy::Suppress,
                }),
                FairValueSource::Midpoint,
            ),
        ),
    ]
}

fn level(price_atoms: u64, quantity: u64) -> BookLevel {
    BookLevel {
        price: price(price_atoms),
        quantity: Quantity::from_atoms(quantity),
        order_count: 1,
    }
}

struct Scenario {
    text: String,
    passed: bool,
    step: usize,
    book: OrderBook,
    gate: GenerationGate,
    generation: u64,
    sequence: u64,
    now: u64,
    trading: TradingState,
    engines: Vec<(&'static str, PricingEngine)>,
    exchange: u64,
    execution: u128,
    digest: u64,
}

impl Scenario {
    fn line(&mut self, text: &str) {
        let _ = writeln!(self.text, "{text}");
    }

    fn heading(&mut self, title: &str) {
        self.step += 1;
        let step = self.step;
        self.line(&format!("[{step:02}] {title}"));
    }

    fn check(&mut self, ok: bool, what: &str) {
        self.line(&format!("     {} {what}", if ok { "ok  " } else { "FAIL" }));
        self.passed &= ok;
    }

    fn fold(&mut self, value: u64) {
        for byte in value.to_le_bytes() {
            self.digest = (self.digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    /// A book around `bid`/`ask` (atoms) with `depth` levels per side; the
    /// best quantities are `bid_qty` and `ask_qty`.
    fn book(&mut self, bid: u64, ask: u64, bid_qty: u64, ask_qty: u64, depth: usize) {
        let depth = depth.min(MAX_BOOK_DEPTH) as u64;
        let bids = (0..depth)
            .map(|i| {
                level(
                    bid - i * USD,
                    if i == 0 {
                        bid_qty
                    } else {
                        200_000 + i * 10_000
                    },
                )
            })
            .collect();
        let asks = (0..depth)
            .map(|i| {
                level(
                    ask + i * USD,
                    if i == 0 {
                        ask_qty
                    } else {
                        200_000 + i * 10_000
                    },
                )
            })
            .collect();
        self.sequence += 1;
        let Some(snapshot) = ValidatedBookSnapshot::new(
            instrument(),
            UnixMillis::new(1_800_000_000_000 + self.sequence),
            bids,
            asks,
        )
        .ok() else {
            self.check(false, "snapshot is valid");
            return;
        };
        let update = MarketDataUpdate {
            generation: NonZeroU64::new(self.generation).unwrap_or(NonZeroU64::MIN),
            sequence: NonZeroU64::new(self.sequence).unwrap_or(NonZeroU64::MIN),
            received_at: MonotonicNanos::new(self.now),
            snapshot,
        };
        if self.book.apply(&update, &self.gate).is_err() {
            self.check(false, "snapshot accepted by the order book");
        }
    }

    fn at(&self) -> MonotonicNanos {
        MonotonicNanos::new(self.now)
    }

    /// Observes the current book with every engine (no output).
    fn observe(&mut self) {
        let now = self.at();
        for (_, engine) in &mut self.engines {
            engine.observe(&self.book, &self.gate, now);
        }
    }

    /// Evaluates every engine and prints the decisions.
    fn evaluate(&mut self, features: bool) -> Vec<PricingReport> {
        let now = self.at();
        let mut reports = Vec::new();
        for (_, engine) in &mut self.engines {
            reports.push(engine.evaluate(&self.book, &self.gate, &self.trading, now));
        }
        if features {
            self.features_line(&reports[0]);
        }
        let names: Vec<&'static str> = self.engines.iter().map(|(name, _)| *name).collect();
        for (name, report) in names.into_iter().zip(&reports) {
            self.decision_lines(name, report);
        }
        reports
    }

    fn features_line(&mut self, report: &PricingReport) {
        let d = &report.decision;
        let Some(f) = d.features else {
            self.line(&format!(
                "     book: none quotable ({:?}) at t={}s",
                d.book,
                self.now as f64 / SECOND as f64
            ));
            return;
        };
        self.line(&format!(
            "     book gen={} seq={} age={}ms  bid {} x {}  ask {} x {}  spread {} ({:.2}bp)",
            f.generation,
            f.sequence,
            f.age.as_millis(),
            usd(f.best_bid.price.atoms()),
            decimal(i128::from(f.best_bid.quantity.atoms())),
            usd(f.best_ask.price.atoms()),
            decimal(i128::from(f.best_ask.quantity.atoms())),
            usd(f.spread.atoms()),
            f.relative_spread.ppm_floor() as f64 / 100.0
        ));
        let micro = f.microprice;
        self.line(&format!(
            "     mid {}  microprice {}  imbalance top {}/{} depth{} {}/{} (bid {} ask {} BTC)",
            FairValue::from_mid(f.mid),
            micro,
            f.top_imbalance.numerator(),
            f.top_imbalance.denominator(),
            f.depth_levels,
            f.depth_imbalance.numerator(),
            f.depth_imbalance.denominator(),
            decimal(f.bid_depth.quantity.atoms() as i128),
            decimal(f.ask_depth.quantity.atoms() as i128),
        ));
        let volatility = match d.volatility {
            VolatilityState::Ready(e) => format!(
                "ready σ²={:.6e}/s σ={:.6e}/√s ({} returns)",
                e.variance_rate,
                e.volatility(),
                e.samples
            ),
            VolatilityState::Warming { samples, elapsed } => format!(
                "warming ({samples} returns over {} ms)",
                elapsed.as_millis()
            ),
            VolatilityState::Stale { age } => format!("stale ({} ms)", age.as_millis()),
            VolatilityState::Unavailable(reason) => format!("unavailable ({reason:?})"),
        };
        let inventory = d.inventory;
        self.line(&format!(
            "     volatility {volatility}; position {} BTC, worst case [{}, {}]",
            inventory.position,
            inventory
                .exposure
                .minimum_position()
                .map_or_else(|| "overflow".to_owned(), decimal),
            inventory
                .exposure
                .maximum_position()
                .map_or_else(|| "overflow".to_owned(), decimal),
        ));
    }

    fn decision_lines(&mut self, name: &str, report: &PricingReport) {
        let d = &report.decision;
        let side = |quote: &SideQuote| match quote {
            SideQuote::Quote(i) => format!(
                "{} x {}",
                usd(i.price.atoms()),
                decimal(i128::from(i.quantity.atoms()))
            ),
            SideQuote::Suppressed(reason) => format!("none ({})", reason.as_str()),
        };
        let (bid, ask) = (side(&d.quotes.bid), side(&d.quotes.ask));
        let mut text = format!("     {name:<13}");
        match (d.fair_value, d.strategic, d.raw) {
            (Some(fair), Some(s), Some((raw_bid, raw_ask))) => {
                let _ = write!(
                    text,
                    " fair {fair}  shift [{}, {}]{}  half {}/{}  raw {}/{}",
                    decimal(s.shift.floor),
                    decimal(s.shift.ceil),
                    if s.shift.bounded { " bounded" } else { "" },
                    usd(s.bid_half_spread),
                    usd(s.ask_half_spread),
                    decimal(raw_bid),
                    decimal(raw_ask),
                );
                self.fold(s.bid_half_spread);
                self.fold(s.shift.ceil as u64);
            }
            (Some(fair), _, _) => {
                let _ = write!(text, " fair {fair}");
            }
            _ => {}
        }
        self.line(&text);
        if let Some(s) = d.strategic {
            match s.detail {
                SpreadDetail::Dynamic {
                    minimum,
                    fee,
                    adverse_selection,
                    volatility,
                    market,
                    model,
                    maximum,
                    clamped,
                } => self.line(&format!(
                    "                   spread components: min {} fee {} adverse {} vol {} model {} market {} max {}{}",
                    decimal(minimum as i128),
                    decimal(fee as i128),
                    decimal(adverse_selection as i128),
                    decimal(volatility as i128),
                    decimal(model as i128),
                    decimal(market as i128),
                    decimal(maximum as i128),
                    if clamped { " clamped" } else { "" }
                )),
                SpreadDetail::AvellanedaStoikov {
                    horizon_seconds,
                    price_variance_rate,
                    shift_atoms,
                    half_spread_atoms,
                    ..
                } => {
                    self.line(&format!(
                        "                   model: τ={horizon_seconds}s σ²_price={price_variance_rate:.6e} USD²/s shift={:.6} half={:.6}/{:.6} USD",
                        shift_atoms / 1e6,
                        half_spread_atoms.0 / 1e6,
                        half_spread_atoms.1 / 1e6
                    ));
                    self.fold(price_variance_rate.to_bits());
                    self.fold(shift_atoms.to_bits());
                    self.fold(half_spread_atoms.0.to_bits());
                }
                SpreadDetail::Fixed => {}
            }
        }
        let plan = |r: &Recommendation| match r {
            Recommendation::Keep { reason, .. } => format!("keep ({reason:?})"),
            Recommendation::Place { intent } => format!("place {}", usd(intent.price.atoms())),
            Recommendation::Amend { price, reason, .. } => {
                format!("amend {} ({reason:?})", usd(price.atoms()))
            }
            Recommendation::CancelReplace { reason, intent, .. } => {
                format!(
                    "cancel_replace → {} ({reason:?})",
                    usd(intent.price.atoms())
                )
            }
            Recommendation::Cancel { reason, .. } => format!("cancel ({reason:?})"),
            Recommendation::Wait { reason, .. } => format!("wait ({reason:?})"),
            Recommendation::Suppress { reason } => format!("suppress ({})", reason.as_str()),
            Recommendation::Withheld { denied } => format!("withheld ({denied})"),
        };
        // The live orders belong to strategy A: only its plan is meaningful.
        let plans = if name.starts_with('A') {
            format!(
                "; plan bid {} | ask {}",
                plan(&report.plan.bid),
                plan(&report.plan.ask)
            )
        } else {
            String::new()
        };
        self.line(&format!(
            "                   quotes [{}] bid {bid} | ask {ask}{plans}",
            d.quotes.shape().as_str(),
        ));
        for q in [d.quotes.bid, d.quotes.ask] {
            if let SideQuote::Quote(i) = q {
                self.fold(i.price.atoms());
            }
        }
        if let VolatilityState::Ready(e) = d.volatility {
            self.fold(e.variance_rate.to_bits());
        }
    }

    fn register(&mut self, side: Side, price_atoms: u64, quantity: u64) -> Option<ClientOrderId> {
        match self.trading.process(&Input::Place(OrderParams {
            side,
            price: price(price_atoms),
            quantity: Quantity::from_atoms(quantity),
        })) {
            Ok(Outcome::Placed { client_id, .. }) => Some(client_id),
            _ => None,
        }
    }

    fn acknowledge(&mut self, client_id: ClientOrderId) -> bool {
        self.exchange += 1;
        self.trading
            .process(&Input::Execution(ExecutionEvent::Acknowledged {
                client_id,
                exchange_id: ExchangeOrderId::new(self.exchange),
            }))
            .is_ok()
    }

    /// A simulated fill of `quantity` on a new order of `side` (offline
    /// trading state only).
    fn fill(&mut self, side: Side, price_atoms: u64, quantity: u64) -> bool {
        let Some(client_id) = self.register(side, price_atoms, quantity) else {
            return false;
        };
        if !self.acknowledge(client_id) {
            return false;
        }
        self.execution += 1;
        self.trading
            .process(&Input::Execution(ExecutionEvent::Fill(Fill {
                execution_id: ExecutionId::new(self.execution),
                order: OrderRef::client(client_id),
                side,
                price: price(price_atoms),
                quantity: Quantity::from_atoms(quantity),
                fee: Fee::ZERO,
                fee_currency: usd_currency(),
            })))
            .is_ok()
    }
}

/// Runs the scenario once.
fn run_once() -> (String, bool, u64) {
    let session = SessionId::new(SESSION).unwrap_or_else(|| unreachable!("nonzero"));
    let trading = match TradingState::new(TradingConfig {
        mode: ExecutionMode::Simulation,
        ..TradingConfig::new(instrument(), session, usd_currency())
    }) {
        Ok(state) => state,
        Err(error) => {
            return (
                format!("invalid trading configuration: {error}\n"),
                false,
                0,
            );
        }
    };
    let mut engines = Vec::new();
    for (name, config) in strategies() {
        match PricingEngine::new(config) {
            Ok(engine) => engines.push((name, engine)),
            Err(error) => {
                return (
                    format!("invalid pricing configuration {name}: {error:?}\n"),
                    false,
                    0,
                );
            }
        }
    }
    let gate = GenerationGate::new();
    let _ = gate.open(NonZeroU64::MIN);
    let Some(book) = OrderBook::new(instrument(), Duration::from_secs(10)) else {
        return ("invalid book configuration\n".to_owned(), false, 0);
    };
    let mut s = Scenario {
        text: String::new(),
        passed: true,
        step: 0,
        book,
        gate,
        generation: 1,
        sequence: 0,
        now: SECOND,
        trading,
        engines,
        exchange: 0,
        execution: 0,
        digest: 0xcbf2_9ce4_8422_2325,
    };
    s.line("pricing scenario (offline, deterministic, BTC-PERP, quote USD, virtual time)");
    s.line(
        "WARNING: every parameter is illustrative, not calibrated, not a trading recommendation;",
    );
    s.line("         quote intentions authorize nothing and no order is sent anywhere");

    s.heading("configuration snapshot");
    let c = constraints();
    s.line(&format!(
        "     instrument 1 BTC perpetual: price ≤ {} decimals, ≤ {} significant figures, integers exempt: {}; lot {} BTC; min notional {}",
        c.price.max_decimals(),
        c.price.max_significant_digits().map_or(0, |d| d.get()),
        c.price.integer_exempt(),
        decimal(c.quantity.step() as i128),
        c.min_notional.map_or_else(|| "none (not documented by the venue)".to_owned(), |n| n.to_string()),
    ));
    let names: Vec<String> = s
        .engines
        .iter()
        .map(|(name, engine)| {
            format!(
                "     {name:<13} {} fair={} sizes {}/{} digest {:016x}",
                engine.kind().as_str(),
                engine.config().fair_value.as_str(),
                decimal(i128::from(engine.sizes().0.atoms())),
                decimal(i128::from(engine.sizes().1.atoms())),
                engine.digest()
            )
        })
        .collect();
    for line in names {
        s.line(&line);
    }
    let d_terms = match s.engines[3].1.strategy() {
        mm_engine::pricing::strategy::Strategy::AvellanedaStoikov(model) => model.arrival_term(),
        _ => (0.0, 0.0),
    };
    s.line(&format!(
        "     D precomputed arrival term ln(1+γQ/κ)/(γQ) = {:.9} USD (Q = 0.001 BTC; limit 1/κ = 2 USD as γ → 0)",
        d_terms.0 / 1e6
    ));

    s.heading("venue normalization (bid rounds down, ask rounds up; quantity never up)");
    for atoms in [
        9_999_950_000_u64,
        10_000_040_000,
        99_999_600_000,
        100_000_400_000,
        123_456_780_000,
    ] {
        let down = c
            .price
            .normalize(atoms, Rounding::Down)
            .map_or_else(|_| "none".to_owned(), |p| usd(p.atoms()));
        let up = c
            .price
            .normalize(atoms, Rounding::Up)
            .map_or_else(|_| "none".to_owned(), |p| usd(p.atoms()));
        s.line(&format!(
            "     {:>16} → bid {down:>9} ask {up:>9} (step {})",
            usd(atoms),
            usd(c.price.step_at(atoms))
        ));
    }
    let quantity = c.quantity.normalize_down(Quantity::from_atoms(1_239));
    s.check(
        quantity == Some(Quantity::from_atoms(1_230)),
        "0.001239 BTC normalizes down to 0.00123 BTC",
    );

    s.heading("warm-up on a balanced market (one snapshot per second)");
    for i in 0..6_u64 {
        let wiggle = (i % 2) * USD;
        s.book(
            97_000 * USD + wiggle,
            97_001 * USD + wiggle,
            500_000,
            500_000,
            20,
        );
        s.observe();
        s.now += SECOND;
    }
    s.now -= SECOND;
    let reports = s.evaluate(true);
    s.check(
        reports
            .iter()
            .all(|r| r.decision.quotes.shape().as_str() == "two_sided"),
        "every strategy quotes both sides once volatility is ready",
    );
    s.check(
        reports.iter().all(|r| {
            r.decision
                .quotes
                .bid
                .intent()
                .zip(r.decision.features)
                .is_none_or(|(i, f)| i.price < f.best_ask.price)
                && r.decision
                    .quotes
                    .ask
                    .intent()
                    .zip(r.decision.features)
                    .is_none_or(|(i, f)| i.price > f.best_bid.price)
        }),
        "every quote is passive against the observed book",
    );

    s.heading("imbalanced book: bid quantity 4x the ask");
    s.now += SECOND;
    s.book(97_001 * USD, 97_002 * USD, 2_000_000, 500_000, 20);
    let reports = s.evaluate(true);
    let micro_up = reports[1].decision.features.is_some_and(|f| {
        f.microprice.cmp_value(FairValue::from_mid(f.mid)) == std::cmp::Ordering::Greater
    });
    s.check(
        micro_up,
        "microprice moves toward the ask when bids are heavier",
    );

    s.heading("rising prices then a high-volatility regime");
    for (i, step) in [3_u64, 3, 3, 25, 25, 25].into_iter().enumerate() {
        s.now += SECOND;
        let base = 97_002 * USD + step * USD * (i as u64 + 1);
        s.book(base, base + USD, 500_000, 500_000, 20);
        s.observe();
    }
    let calm = reports[3].decision.strategic.map(|q| q.bid_half_spread);
    let reports = s.evaluate(true);
    let wide = reports[3].decision.strategic.map(|q| q.bid_half_spread);
    s.check(
        wide.zip(calm).is_some_and(|(w, c)| w >= c) && reports[2].decision.strategic.is_some(),
        "volatility widens the model spreads",
    );

    s.heading("positive inventory (simulated fill: buy 0.2 BTC)");
    let filled = s.fill(Side::Buy, 97_100 * USD, 200_000);
    s.check(filled, "fill applied in the offline trading state");
    let reports = s.evaluate(false);
    s.check(
        reports[1..]
            .iter()
            .all(|r| r.decision.strategic.is_some_and(|q| q.shift.floor > 0)),
        "long inventory lowers the reservation price",
    );

    s.heading("negative inventory (simulated fill: sell 0.4 BTC)");
    let filled = s.fill(Side::Sell, 97_100 * USD, 400_000);
    s.check(filled, "fill applied in the offline trading state");
    let reports = s.evaluate(false);
    s.check(
        reports[1..]
            .iter()
            .all(|r| r.decision.strategic.is_some_and(|q| q.shift.ceil < 0)),
        "short inventory raises the reservation price",
    );
    let filled = s.fill(Side::Buy, 97_100 * USD, 200_000);
    s.check(
        filled && s.trading.position().quantity().is_zero(),
        "flat again",
    );

    s.heading("repricing against live orders (strategy A; orders registered offline only)");
    let reports = s.evaluate(false);
    let mut ids = Vec::new();
    for r in [reports[0].plan.bid, reports[0].plan.ask] {
        if let Recommendation::Place { intent } = r
            && let Some(id) = s.register(intent.side, intent.price.atoms(), intent.quantity.atoms())
        {
            ids.push(id);
        }
    }
    s.check(
        ids.len() == 2,
        "both recommended placements registered (pending acknowledgement)",
    );
    let reports = s.evaluate(false);
    s.check(
        matches!(reports[0].plan.bid, Recommendation::Wait { .. }),
        "unacknowledged orders: wait",
    );
    let acked = ids.iter().all(|&id| s.acknowledge(id));
    s.check(acked, "acknowledged");
    s.now += SECOND;
    let last = s
        .book
        .diagnostic_view()
        .map(|v| (v.best_bid(), v.best_ask()));
    if let Some((Some(bid), Some(ask))) = last {
        s.book(
            bid.price.atoms() + 3 * USD,
            ask.price.atoms() + 3 * USD,
            500_000,
            500_000,
            20,
        );
    }
    let reports = s.evaluate(true);
    s.check(
        matches!(reports[0].plan.ask, Recommendation::CancelReplace { .. })
            && matches!(reports[0].plan.bid, Recommendation::Keep { .. }),
        "risk side replaced at once, opportunity side throttled",
    );
    s.now += 2 * SECOND;
    if let Some((Some(bid), Some(ask))) = last {
        s.book(
            bid.price.atoms() + 3 * USD,
            ask.price.atoms() + 3 * USD,
            500_000,
            500_000,
            20,
        );
    }
    let reports = s.evaluate(false);
    s.check(
        matches!(reports[0].plan.bid, Recommendation::CancelReplace { .. }),
        "after the minimum interval the passive side is replaced",
    );
    if let Some(&bid_id) = ids.first() {
        let amended = s.trading.process(&Input::Amend {
            client_id: bid_id,
            price: price(97_000 * USD),
            quantity: Quantity::from_atoms(1_000),
        });
        s.line(&format!(
            "     amend requested on the bid: {}",
            amended.is_ok()
        ));
        let reports = s.evaluate(false);
        s.check(
            matches!(reports[0].plan.bid, Recommendation::Wait { .. }),
            "amendment outstanding: wait for its outcome",
        );
        if let Ok(Outcome::AmendRequested { request_id }) = amended {
            let _ = s
                .trading
                .process(&Input::Execution(ExecutionEvent::AmendTimedOut {
                    client_id: bid_id,
                    request_id,
                }));
        }
        let reports = s.evaluate(false);
        s.check(
            matches!(reports[0].plan.bid, Recommendation::Wait { .. }),
            "uncertain amendment: no conflicting action",
        );
    }

    s.heading("stale market data (no snapshot for 11 s)");
    s.now += 11 * SECOND;
    let reports = s.evaluate(true);
    s.check(
        reports
            .iter()
            .all(|r| r.decision.quotes.shape().as_str() == "none"),
        "no strategy quotes on a stale book",
    );
    s.check(
        matches!(reports[0].plan.bid, Recommendation::Cancel { .. })
            && matches!(reports[0].plan.ask, Recommendation::Cancel { .. }),
        "live orders (the uncertain one included) are recommended for cancellation at once",
    );

    s.heading("generation invalidation and reconnection");
    s.gate.revoke();
    let reports = s.evaluate(true);
    s.check(
        reports
            .iter()
            .all(|r| r.decision.quotes.shape().as_str() == "none"),
        "a revoked generation yields no quote",
    );
    s.generation = 2;
    s.sequence = 0;
    let _ = s.gate.open(NonZeroU64::new(2).unwrap_or(NonZeroU64::MIN));
    s.now += SECOND;
    s.book(97_050 * USD, 97_051 * USD, 500_000, 500_000, 5);
    let reports = s.evaluate(true);
    s.check(
        reports[0]
            .decision
            .quotes
            .bid
            .intent()
            .is_some_and(|i| i.provenance.generation.get() == 2),
        "fixed spread quotes the new generation",
    );
    s.check(
        reports[3].decision.quotes.shape().as_str() == "none"
            && matches!(
                reports[3].decision.volatility,
                VolatilityState::Warming { .. }
            ),
        "volatility restarted: Avellaneda–Stoikov waits for a new estimate (never zero)",
    );
    let (text, passed, digest) = (s.text, s.passed, s.digest);
    (text, passed, digest)
}

/// Runs the scenario twice (replay) and returns its report.
pub fn run_pricing_scenario() -> ScenarioReport {
    let (mut text, mut passed, digest) = run_once();
    let (again, _, replay) = run_once();
    let identical = again == text && replay == digest;
    let _ = writeln!(text, "[11] deterministic replay");
    let _ = writeln!(
        text,
        "     decision digest {digest:016x}; replay: {}",
        if identical { "IDENTICAL" } else { "DIFFERENT" }
    );
    passed &= identical;
    let _ = writeln!(text, "result: {}", if passed { "PASSED" } else { "FAILED" });
    ScenarioReport { text, passed }
}
