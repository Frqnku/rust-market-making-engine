use mm_domain::{
    ClientOrderId, InstrumentId, Notional, OrderParams, Price, Quantity, SessionId, Side,
};
use mm_hyperliquid::exchange::{BtcActions, TestnetSigner, TestnetSigning, WalletAddress};
use mm_hyperliquid::metadata::parse_metadata;
use std::hint::black_box;

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[test]
fn signing_allocations_are_measured_separately_from_engine_allocations() {
    let meta = parse_metadata(br#"{"universe":[{"name":"BTC","szDecimals":5}]}"#, "BTC").unwrap();
    let instrument = InstrumentId::new(1).unwrap();
    let cloid = ClientOrderId::new(SessionId::new(8).unwrap(), 1);
    let actions = BtcActions::new(&meta, instrument, Notional::ZERO, 300).unwrap();
    let action = actions
        .place(
            instrument,
            cloid,
            OrderParams {
                side: Side::Buy,
                price: Price::from_atoms(99_995 * Price::SCALE).unwrap(),
                quantity: Quantity::from_atoms(200),
            },
            false,
        )
        .unwrap();
    let owner = WalletAddress::parse("0x1111111111111111111111111111111111111111").unwrap();
    let signer = WalletAddress::parse("0x7e5f4552091a69125d5dfcb7b8c2659029395bdf").unwrap();
    // Generate the same public fixture scalar as the SDK vectors.
    let signer = TestnetSigner::read_from(format!("{:064x}", 1).as_bytes(), owner, signer).unwrap();
    let environment = TestnetSigning::testnet();
    let sign = || {
        signer
            .sign(environment, &action, 1_800_000_000_000, 1_800_000_001_000)
            .unwrap()
    };
    black_box(sign());
    let profiler = dhat::Profiler::builder().testing().build();
    let iterations = 256;
    for _ in 0..iterations {
        black_box(sign());
    }
    let stats = dhat::HeapStats::get();
    drop(profiler);
    println!(
        "sign_and_encode iterations={iterations} blocks={} bytes={} peak_live_bytes={}",
        stats.total_blocks, stats.total_bytes, stats.max_bytes,
    );
    assert!(stats.total_blocks > 0);
    assert!(stats.curr_bytes == 0);
}
