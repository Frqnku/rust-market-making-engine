//! Record codecs. A codec turns one record into a payload and back; framing
//! and integrity belong to the container.

use crate::model::{DecodeError, Decoded, Input};

pub mod custom;
pub mod jsonl;
pub mod jsonl_tuned;
pub mod sbe_ironsbe;
pub mod sbe_sbegen;
pub mod sbe_turbofan;

pub trait Codec: Default + Send {
    const NAME: &'static str;
    /// Identifier written in the binary container preamble. Zero marks a
    /// text codec that does not use that container.
    const ID: u16;
    /// Whether [`Codec::fold`] reads fields in place.
    const BORROWS: bool;

    /// Appends one record payload to `out`.
    fn encode(&mut self, input: Input<'_>, out: &mut Vec<u8>) -> Result<(), DecodeError>;

    /// Decodes into reused buffers and domain types. Rejects wrong kinds,
    /// truncation, trailing bytes, excess depth, unknown reasons and zero
    /// prices.
    fn decode(&mut self, payload: &[u8], out: &mut Decoded) -> Result<(), DecodeError>;

    /// Borrowed access to a snapshot: reads every field in place and returns
    /// their wrapping sum. Builds no object and copies no level.
    fn fold(&mut self, _payload: &[u8]) -> Result<u64, DecodeError> {
        Err(DecodeError("text codec: no borrowed access"))
    }
}

/// Calls `$body` once for every codec, with the type bound to `$codec`.
#[macro_export]
macro_rules! for_each_codec {
    ($codec:ident => $body:block) => {{
        {
            type $codec = $crate::codec::jsonl::Jsonl;
            $body
        }
        {
            type $codec = $crate::codec::jsonl_tuned::JsonlTuned;
            $body
        }
        {
            type $codec = $crate::codec::custom::Custom;
            $body
        }
        {
            type $codec = $crate::codec::sbe_turbofan::Turbofan;
            $body
        }
        {
            type $codec = $crate::codec::sbe_sbegen::SbeGen;
            $body
        }
        {
            type $codec = $crate::codec::sbe_ironsbe::IronSbe;
            $body
        }
    }};
}
