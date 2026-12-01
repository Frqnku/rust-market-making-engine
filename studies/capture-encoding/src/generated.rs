//! Output of the three SBE generators. See `build.rs`.

#![allow(clippy::all, dead_code, unused_imports, unused_variables, unused_mut)]
#![allow(non_snake_case, non_camel_case_types)]

pub mod turbofan_v0 {
    include!(concat!(env!("OUT_DIR"), "/turbofan_v0.rs"));
}
pub mod turbofan_v1 {
    include!(concat!(env!("OUT_DIR"), "/turbofan_v1.rs"));
}
pub mod ironsbe_v0 {
    include!(concat!(env!("OUT_DIR"), "/ironsbe_v0.rs"));
}
pub mod ironsbe_v1 {
    include!(concat!(env!("OUT_DIR"), "/ironsbe_v1.rs"));
}
include!(concat!(env!("OUT_DIR"), "/sbe_gen_v0.rs"));
include!(concat!(env!("OUT_DIR"), "/sbe_gen_v1.rs"));
