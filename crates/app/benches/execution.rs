//! Local Lot 08 edge measurements. Run in five independent processes.

use mm_app::execution_journal::{Budget, Identity, Journal, JournalWorker, Kind, Lane, Limits};
use mm_domain::{
    ClientOrderId, InstrumentId, Notional, OrderParams, Price, Quantity, SessionId, Side,
};
use mm_hyperliquid::exchange::{BtcActions, TestnetSigner, TestnetSigning, WalletAddress};
use mm_hyperliquid::metadata::parse_metadata;
use std::hint::black_box;
use std::io::Write;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Instant;

const QUICK_SAMPLES: usize = 2_000;
const DISK_SAMPLES: usize = 1_000;
const LIMITS: Limits = Limits {
    ordinary_bytes: 32 * 1024 * 1024,
    emergency_bytes: 65_536,
    control_bytes: 65_536,
    protected_bytes: 16_384,
};

fn measure<T>(name: &str, count: usize, mut run: impl FnMut() -> T) {
    for _ in 0..10 {
        black_box(run());
    }
    let mut timings = Vec::with_capacity(count);
    for _ in 0..count {
        let start = Instant::now();
        let result = run();
        timings.push(start.elapsed().as_nanos());
        black_box(result);
    }
    timings.sort_unstable();
    let quantile = |per_mille: usize| timings[(count * per_mille).div_ceil(1_000) - 1];
    let mean = timings.iter().sum::<u128>() as f64 / count as f64;
    println!(
        "{name},{count},{mean:.2},{},{},{},{},{:.2}",
        quantile(500),
        quantile(950),
        quantile(990),
        quantile(999),
        1e9 / mean
    );
}

fn main() {
    println!("stage,samples,mean_ns,p50_ns,p95_ns,p99_ns,p999_ns,ops_per_second");
    let metadata =
        parse_metadata(br#"{"universe":[{"name":"BTC","szDecimals":5}]}"#, "BTC").unwrap();
    let id = InstrumentId::new(1).unwrap();
    let actions = BtcActions::new(&metadata, id, Notional::ZERO, 300).unwrap();
    let client = ClientOrderId::new(SessionId::new(8).unwrap(), 1);
    let action = actions
        .place(
            id,
            client,
            OrderParams {
                side: Side::Buy,
                price: Price::from_atoms(99_995 * Price::SCALE).unwrap(),
                quantity: Quantity::from_atoms(200),
            },
            false,
        )
        .unwrap();
    let environment = TestnetSigning::testnet();
    let account = WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap();
    let signer_address =
        WalletAddress::parse("0x7e5f4552091a69125d5dfcb7b8c2659029395bdf").unwrap();
    // Same public offline fixture as the SDK vectors. It is never printed.
    let signer =
        TestnetSigner::read_from(format!("{:064x}", 1).as_bytes(), account, signer_address)
            .unwrap();
    measure("action_msgpack", QUICK_SAMPLES, || {
        black_box(&action).canonical_bytes().unwrap()
    });
    measure("action_hash_and_eip712", QUICK_SAMPLES, || {
        black_box(&action)
            .signing_digest(environment, 1_800_000_000_000, Some(1_800_000_001_000))
            .unwrap()
    });
    measure("sign_and_encode_json", QUICK_SAMPLES, || {
        signer
            .sign(
                environment,
                black_box(&action),
                1_800_000_000_000,
                1_800_000_001_000,
            )
            .unwrap()
    });
    let reply = br#"{"status":"ok","response":{"type":"order","data":{"statuses":[{"resting":{"oid":18}}]}}}"#;
    measure("response_decode", QUICK_SAMPLES, || {
        action.classify_response(200, black_box(reply))
    });

    let path = std::env::temp_dir().join(format!("mm-lot08-bench-{}.wal", std::process::id()));
    let identity = Identity {
        session: NonZeroU64::MIN,
        config_digest: [8; 32],
        signer: [0; 20],
    };
    let mut journal = Journal::create(&path, identity, LIMITS).unwrap();
    for (name, size) in [
        ("journal_sync_128_bytes", 128),
        ("journal_sync_4096_bytes", 4096),
    ] {
        let body = vec![0x42; size];
        measure(name, DISK_SAMPLES, || {
            journal
                .append(Kind::Input, Lane::Ordinary, black_box(&body))
                .unwrap()
        });
    }
    drop(journal);
    measure("journal_scan_2020_records", 40, || {
        let mut count = 0usize;
        let journal = Journal::reopen(&path, identity, LIMITS, |record| {
            count += 1;
            black_box(record.body);
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 2 * (DISK_SAMPLES + 10));
        journal
    });
    std::fs::remove_file(path).unwrap();

    let path = std::env::temp_dir().join(format!("mm-lot08b-bench-{}.wal", std::process::id()));
    let mut worker = JournalWorker::start(
        Journal::create(&path, identity, LIMITS).unwrap(),
        [16, 1, 1],
    )
    .unwrap();
    let body: Arc<[u8]> = Arc::from([0x42; 128]);
    measure("worker_enqueue_sync_receipt", 200, || {
        let receipt = worker
            .try_append(Kind::Input, Budget::Ordinary, body.clone())
            .unwrap()
            .wait()
            .unwrap();
        assert!(worker.recognizes(&receipt, Kind::Input));
        assert!(receipt.matches_record(receipt.sequence(), Kind::Input, Lane::Ordinary, &body));
    });
    measure("worker_16_ordinary_and_emergency_drain", 50, || {
        let ordinary: [_; 16] = std::array::from_fn(|_| {
            worker
                .try_append(Kind::Input, Budget::Ordinary, body.clone())
                .unwrap()
        });
        let emergency = worker
            .try_append(Kind::Intent, Budget::Emergency, body.clone())
            .unwrap();
        for ticket in ordinary {
            let _ = black_box(ticket.wait().unwrap());
        }
        emergency.wait().unwrap()
    });
    worker.shutdown().unwrap();
    std::fs::remove_file(&path).unwrap();

    // Storage-only comparison. Batching here has zero deliberate fill wait.
    // The WAL continues to synchronize each frame.
    let mut device = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    for (name, batch) in [
        ("raw_single_sync_128_bytes", 1),
        ("raw_batch_4_sync_128_bytes", 4),
        ("raw_batch_16_sync_128_bytes", 16),
    ] {
        measure(name, 100, || {
            for _ in 0..batch {
                device.write_all(&body).unwrap();
            }
            device.sync_all().unwrap();
        });
    }
    drop(device);
    std::fs::remove_file(&path).unwrap();

    measure("complete_offline_scenario_and_recovery", 20, || {
        let result = mm_app::execution_scenario::run_execution_scenario(&path);
        assert!(result.passed, "{}", result.text);
        std::fs::remove_file(&path).unwrap();
    });
}
