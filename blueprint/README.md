# Vertex Blueprint

Rust library and command-line tools for [Vertex Blueprint Packages](docs/specification.md). This crate handles VBP format 1. Its release number is independent of the package format and individual blueprint versions.

## CLI

Run from the repository root with a Rust toolchain supporting edition 2024.

```sh
cargo build --locked --bin vbp
target/debug/vbp inspect 'examples/Minecraft Paper.vbp'
target/debug/vbp resolve 'examples/Minecraft Paper.vbp' MEMORY_MIB=2048 > target/provisioning.json
```

Resolving produces JSON without running installation scripts. The example defaults to declining the Minecraft EULA. Review the [Minecraft EULA](https://www.minecraft.net/eula) before explicitly accepting it for installation.

## Rust consumers

Studio and panel tooling use the default features to read, validate, write and resolve packages. Node services can disable default features to use the resolved instruction types and validation without archive or TOML dependencies. The CLI requires the default packages feature.

```sh
cargo test --locked
cargo check --locked --no-default-features --lib
cargo clippy --locked --all-targets
```
