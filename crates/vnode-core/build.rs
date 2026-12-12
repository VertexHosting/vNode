// Bundle a static, single-operation executable so guests need no runtime packages.
use std::{env, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=file-worker/src");
    println!("cargo:rerun-if-changed=file-worker/Cargo.toml");
    println!("cargo:rerun-if-changed=file-worker/Cargo.lock");
    let status = Command::new(env::var_os("CARGO").unwrap())
        .current_dir("file-worker")
        .args(["build", "--release", "--locked", "--target"])
        .arg(env::var("TARGET").unwrap())
        .arg("--target-dir")
        .arg(env::var_os("OUT_DIR").unwrap())
        .env("CARGO_ENCODED_RUSTFLAGS", "-Ctarget-feature=+crt-static")
        .status()
        .expect("build guest file worker");
    assert!(status.success(), "cannot build guest file worker");
    println!(
        "cargo:rustc-env=WORKER_TARGET={}",
        env::var("TARGET").unwrap()
    );
}
