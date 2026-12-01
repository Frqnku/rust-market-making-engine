//! Generates the SBE codecs from the study schemas with three Rust generators.

use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    println!("cargo::rerun-if-changed=schema");
    println!("cargo::rerun-if-changed=build.rs");
    for version in ["v0", "v1"] {
        let schema = PathBuf::from(format!("schema/market-capture-{version}.xml"));
        turbofan(&schema, &out.join(format!("turbofan_{version}.rs")));
        sbe_gen_modules(&schema, &out, version);
        ironsbe(&schema, &out.join(format!("ironsbe_{version}.rs")));
    }
}

fn turbofan(schema: &Path, out: &Path) {
    let code = turbofan_sbe::codegen::SbeGenerator::load(schema)
        .and_then(|generator| generator.render())
        .unwrap_or_else(|error| panic!("turbofan {}: {error}", schema.display()));
    fs::write(out, code).expect("write turbofan");
}

fn sbe_gen_modules(schema: &Path, out: &Path, version: &str) {
    let xml = fs::read_to_string(schema).expect("schema");
    let directory = out.join(format!("sbe_gen_{version}"));
    sbe_gen::generate_to(&xml, &directory, &sbe_gen::GeneratorOptions::default())
        .unwrap_or_else(|error| panic!("sbe_gen {}: {error}", schema.display()));
    // The output is a module tree; `include!` needs a file that names its root.
    let root = directory.join("mod.rs");
    fs::write(
        out.join(format!("sbe_gen_{version}.rs")),
        format!("#[path = {root:?}]\npub mod sbe_gen_{version};\n"),
    )
    .expect("write sbe_gen root");
}

fn ironsbe(schema: &Path, out: &Path) {
    let code = ironsbe_codegen::generate_from_file(schema)
        .unwrap_or_else(|error| panic!("ironsbe {}: {error}", schema.display()));
    fs::write(out, code).expect("write ironsbe");
}
