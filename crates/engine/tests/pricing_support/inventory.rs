use mm_domain::{Quantity, SignedQuantity};
use mm_engine::inventory::{
    Directions, InventoryConfig, InventoryPolicy, QuantityPolicy, RegimeThresholds, UnwindingMode,
};

pub fn quantity(atoms: u64) -> Quantity {
    Quantity::from_atoms(atoms)
}

pub fn position(atoms: i128) -> SignedQuantity {
    SignedQuantity::from_atoms(atoms)
}

pub fn config(policy: InventoryPolicy) -> InventoryConfig {
    InventoryConfig {
        policy,
        target: position(0),
        minimum_position: position(-10_000),
        maximum_position: position(10_000),
        neutral: Directions {
            buy: quantity(100),
            sell: quantity(100),
        },
        thresholds: RegimeThresholds {
            enter: 400_000,
            exit: 300_000,
            critical_enter: 800_000,
            critical_exit: 650_000,
        },
        curvature: 750_000,
        max_price_shift_atoms: 2_000_000,
        quantity: QuantityPolicy {
            base: Directions {
                buy: quantity(2_000),
                sell: quantity(2_000),
            },
            minimum: quantity(10),
            maximum: quantity(4_000),
            max_multiplier: 1_500_000,
            cut: Directions {
                buy: 800_000,
                sell: 800_000,
            },
            boost: Directions {
                buy: 500_000,
                sell: 500_000,
            },
        },
        unwind: UnwindingMode::Critical,
        analytics: false,
    }
}
