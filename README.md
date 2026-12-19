# SIM7600 Router

This preview simulates LTE failover in a Rust desktop app and a command-line tool (CLI). Both use sample data. They leave the modem and system routes untouched. Use dummy values in the panel.

## First run

Install [stable Rust with rustup](https://rustup.rs/), then open a new terminal in the folder containing `Cargo.toml`. Cargo comes with Rust. It downloads dependencies and compiles the program on the first run.

Run the iced desktop panel with `cargo run --release` for an optimized build. The first build takes longer. The desktop uses GPU acceleration when available and includes a software fallback. On **Overview**, select **Simulate outage**, then **Restore primary**. The LTE graph should return to zero.

## Run without a desktop

```sh
cargo run --no-default-features -- simulate up down up
```

`--no-default-features` excludes iced. The standalone `--` tells Cargo to pass the remaining arguments to the program. Each event describes the primary connection.

```text
Simulation only | No modem or routing changes
Primary up   -> Primary | LTE inactive
Primary down -> LTE backup
Primary up   -> Primary | LTE inactive
```

The CLI exits after the sequence. Live monitoring and modem control are pending.

## Build a standalone CLI

Run `cargo build --locked --no-default-features --release` on the target platform. Then run the compiled binary directly.

**Windows PowerShell**

```powershell
.\target\release\sim7600-router.exe --help
.\target\release\sim7600-router.exe simulate up down up
```

**Linux or macOS**

```sh
./target/release/sim7600-router --help
./target/release/sim7600-router simulate up down up
```

Try `simulate down --no-sim` or `simulate down --no-fallback`. Both report `Offline`. Invalid arguments return exit code 2.
