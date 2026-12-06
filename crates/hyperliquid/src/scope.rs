//! Typed account scope for private observation (Lot 08-C).
//!
//! The scope fixes the network, the trading account, the instrument, the
//! trading session and the settlement currency before any account-specific
//! evidence is accepted. Mainnet is not representable.

use crate::exchange::WalletAddress;
use mm_domain::{ClientOrderId, CurrencyId, InstrumentId, SessionId};
use std::fmt;
use std::num::NonZeroU64;

/// The only network this build can observe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Network {
    Testnet,
}

impl Network {
    pub const fn info_url(self) -> &'static str {
        match self {
            Self::Testnet => crate::metadata::TESTNET_INFO_URL,
        }
    }

    pub const fn websocket_url(self) -> &'static str {
        match self {
            Self::Testnet => "wss://api.hyperliquid-testnet.xyz/ws",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Testnet => "testnet",
        }
    }
}

/// The master or sub-account whose orders, fills, funding and margin are
/// observed. Info requests must name this address, never an API wallet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TradingAccount(WalletAddress);

impl TradingAccount {
    pub const fn new(address: WalletAddress) -> Self {
        Self(address)
    }

    pub const fn address(self) -> WalletAddress {
        self.0
    }
}

/// The API wallet that would sign actions. Not needed for observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SigningWallet(WalletAddress);

impl SigningWallet {
    pub const fn new(address: WalletAddress) -> Self {
        Self(address)
    }

    pub const fn address(self) -> WalletAddress {
        self.0
    }
}

/// Redacted rendering of an address for logs and distributable reports:
/// the first six and last four hexadecimal digits.
pub struct Redacted(pub WalletAddress);

impl fmt::Display for Redacted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.0.to_string();
        write!(formatter, "{}…{}", &text[..8], &text[text.len() - 4..])
    }
}

/// Identity of one account-data connection. Strictly greater than every
/// earlier observation session of the same journal.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ObservationSession(NonZeroU64);

impl ObservationSession {
    pub const fn new(id: NonZeroU64) -> Self {
        Self(id)
    }

    pub const fn get(self) -> NonZeroU64 {
        self.0
    }

    /// The next session, or `None` once identities are exhausted.
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }
}

/// Keccak-256 digest (hexadecimal) binding an observation plan to the
/// owner's approval.
pub fn plan_digest(plan: &str) -> String {
    alloy_primitives::hex::encode(alloy_primitives::keccak256(plan.as_bytes()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeError {
    /// The signing wallet equals the trading account.
    SameAddress,
    /// The lot step is zero.
    Instrument,
}

/// Everything account evidence is checked against.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccountScope {
    pub network: Network,
    pub account: TradingAccount,
    pub signer: Option<SigningWallet>,
    pub instrument: InstrumentId,
    /// Venue coin of the instrument (`BTC`).
    pub coin: &'static str,
    /// Lot step of the instrument in quantity atoms.
    pub size_step_atoms: u64,
    /// Trading session: the upper 64 bits of every client order identifier
    /// this engine issues.
    pub session: SessionId,
    /// Settlement currency of fees, funding and PnL (USDC).
    pub currency: CurrencyId,
}

/// Venue token of the settlement currency.
pub const SETTLEMENT_TOKEN: &str = "USDC";

impl AccountScope {
    /// The BTC perpetual on Testnet.
    #[allow(clippy::too_many_arguments)]
    pub fn btc_testnet(
        account: TradingAccount,
        signer: Option<SigningWallet>,
        instrument: InstrumentId,
        size_step_atoms: u64,
        session: SessionId,
        currency: CurrencyId,
    ) -> Result<Self, ScopeError> {
        if signer.is_some_and(|signer| signer.address() == account.address()) {
            return Err(ScopeError::SameAddress);
        }
        if size_step_atoms == 0 {
            return Err(ScopeError::Instrument);
        }
        Ok(Self {
            network: Network::Testnet,
            account,
            signer,
            instrument,
            coin: "BTC",
            size_step_atoms,
            session,
            currency,
        })
    }

    /// Whether a client order identifier belongs to this trading session.
    pub const fn owns(&self, client: ClientOrderId) -> bool {
        (client.as_u128() >> 64) as u64 == self.session.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(byte: u8) -> WalletAddress {
        WalletAddress::parse(&format!("0x{}", format!("{byte:02x}").repeat(20))).unwrap()
    }

    #[test]
    fn scope_refuses_equal_addresses_and_owns_only_its_session() {
        let account = TradingAccount::new(address(0x11));
        let currency = CurrencyId::new(1).unwrap();
        let session = SessionId::new(7).unwrap();
        assert_eq!(
            AccountScope::btc_testnet(
                account,
                Some(SigningWallet::new(address(0x11))),
                InstrumentId::new(1).unwrap(),
                10,
                session,
                currency,
            ),
            Err(ScopeError::SameAddress)
        );
        let scope = AccountScope::btc_testnet(
            account,
            None,
            InstrumentId::new(1).unwrap(),
            10,
            session,
            currency,
        )
        .unwrap();
        assert!(scope.owns(ClientOrderId::new(session, 3)));
        assert!(!scope.owns(ClientOrderId::new(SessionId::new(8).unwrap(), 3)));
        assert_eq!(scope.network.as_str(), "testnet");
        assert_eq!(Redacted(address(0xab)).to_string(), "0xababab…abab");
    }
}
