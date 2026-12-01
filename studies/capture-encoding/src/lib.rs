//! Isolated comparison of market capture encodings. Nothing here is product
//! code, and the product workspace does not build it.

pub mod capture;
pub mod codec;
pub mod container;
pub mod crc;
pub mod dataset;
#[rustfmt::skip]
pub mod generated;
pub mod legacy;
pub mod model;
pub mod replay;
pub mod stats;

use container::{Binary, Lines};
use crc::{Crc32Fast, Crc32c, Crc32cTable, NoChecksum};

pub type JsonlV1 = Lines<codec::jsonl::Jsonl, NoChecksum>;
pub type JsonlTunedV1 = Lines<codec::jsonl_tuned::JsonlTuned, NoChecksum>;
pub type JsonlCrc = Lines<codec::jsonl_tuned::JsonlTuned, Crc32c>;
pub type CustomCrc = Binary<codec::custom::Custom, Crc32c>;
pub type CustomNone = Binary<codec::custom::Custom, NoChecksum>;
pub type CustomTable = Binary<codec::custom::Custom, Crc32cTable>;
pub type CustomFast = Binary<codec::custom::Custom, Crc32Fast>;
pub type TurbofanCrc = Binary<codec::sbe_turbofan::Turbofan, Crc32c>;
pub type TurbofanNone = Binary<codec::sbe_turbofan::Turbofan, NoChecksum>;
pub type SbeGenCrc = Binary<codec::sbe_sbegen::SbeGen, Crc32c>;
pub type IronSbeCrc = Binary<codec::sbe_ironsbe::IronSbe, Crc32c>;

/// Names accepted by the benchmark binaries.
pub const FORMATS: [&str; 11] = [
    "jsonl",
    "jsonl-tuned",
    "jsonl-tuned+crc32c",
    "custom+none",
    "custom+crc32c",
    "custom+crc32c-table",
    "custom+crc32fast",
    "sbe-turbofan+none",
    "sbe-turbofan+crc32c",
    "sbe-sbe_gen+crc32c",
    "sbe-ironsbe+crc32c",
];

/// Runs `$body` with `$format` bound to the format type named by `$name`.
#[macro_export]
macro_rules! with_format {
    ($name:expr, $format:ident => $body:block) => {{
        macro_rules! arm {
            ($t:ty) => {{
                type $format = $t;
                $body
            }};
        }
        match $name {
            "jsonl" => arm!($crate::JsonlV1),
            "jsonl-tuned" => arm!($crate::JsonlTunedV1),
            "jsonl-tuned+crc32c" => arm!($crate::JsonlCrc),
            "custom+none" => arm!($crate::CustomNone),
            "custom+crc32c" => arm!($crate::CustomCrc),
            "custom+crc32c-table" => arm!($crate::CustomTable),
            "custom+crc32fast" => arm!($crate::CustomFast),
            "sbe-turbofan+none" => arm!($crate::TurbofanNone),
            "sbe-turbofan+crc32c" => arm!($crate::TurbofanCrc),
            "sbe-sbe_gen+crc32c" => arm!($crate::SbeGenCrc),
            "sbe-ironsbe+crc32c" => arm!($crate::IronSbeCrc),
            other => panic!("unknown format {other}"),
        }
    }};
}
