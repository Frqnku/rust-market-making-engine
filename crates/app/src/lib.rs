//! Composition of the Lot 02 market data process: configuration, local clock,
//! capture ownership, the market view consumer and the lifecycle; offline
//! order (Lot 04) and pricing (Lot 05) scenarios.

pub mod account_data;
pub mod capture;
pub mod cli;
pub mod clock;
pub mod consumer;
pub mod execution_identity;
pub mod execution_journal;
pub mod execution_runtime;
pub use execution_runtime::execution_scenario;
pub mod inventory_scenario;
pub mod pricing_scenario;
pub mod risk_scenario;
pub mod runtime;
pub mod scenario;
pub mod session;
pub mod testnet_observation;
