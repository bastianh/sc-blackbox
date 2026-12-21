//! Compiles the SDK's telemetry schemas into a descriptor set, so frames can be read
//! generically (field names, enums) with prost-reflect.
//!
//! The schemas come from the SDK checkout that the workspace's path dependencies point at.
//! Set `SC_TELEMETRY_PROTO_DIR` to use another copy, for example after switching the SDK to a
//! git dependency.

use std::{env, path::PathBuf};

const PROTO_FILES: [&str; 2] = [
    "sc/game/telemetry/v1/api.proto",
    "sc/game/telemetry/v1/types.proto",
];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=SC_TELEMETRY_PROTO_DIR");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let root = env::var_os("SC_TELEMETRY_PROTO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../../starcitizen-sdk/crates/sc-telemetry-proto/proto"));
    let files: Vec<PathBuf> = PROTO_FILES.iter().map(|f| root.join(f)).collect();
    for file in &files {
        if !file.is_file() {
            return Err(format!(
                "{} not found. Clone the Star Citizen SDK next to this repository, or set SC_TELEMETRY_PROTO_DIR.",
                file.display()
            )
            .into());
        }
        println!("cargo:rerun-if-changed={}", file.display());
    }

    let out = PathBuf::from(env::var("OUT_DIR")?);
    let generated = out.join("unused-rust");
    std::fs::create_dir_all(&generated)?;
    prost_build::Config::new()
        .file_descriptor_set_path(out.join("telemetry.bin"))
        .out_dir(&generated)
        .compile_protos(&files, &[root])?;
    Ok(())
}
