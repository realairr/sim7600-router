# SIM7600 Router

This preview simulates LTE failover in a Rust desktop app and a command-line tool (CLI). The panel and simulate command use sample data. The CLI supports live diagnostics and manual Linux mobile data connections. Use dummy values in the panel.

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

The CLI exits after the sequence. Live checks below use the current OS route. Automatic route changes are pending.

## Build a standalone CLI

Run `cargo build --locked --no-default-features --release` on the target platform. Then run the compiled binary directly.

**Windows PowerShell**

```powershell
.\target\release\router.exe --help
.\target\release\router.exe simulate up down up
```

**Linux or macOS**

```sh
./target/release/router --help
./target/release/router simulate up down up
```

Try `simulate down --no-sim` or `simulate down --no-fallback`. Both report `Offline`. Invalid arguments return exit code 2.

## Linux server with a SIM7600G-H

Install the headless build for your account. Start a new login shell if your PATH does not include ~/.local/bin.

```sh
cargo install --locked --path . --no-default-features --root ~/.local
router help
router status
router probe
```

On Linux the CLI finds the AT port by USB ID 1e0e:9001 and interface 02. Direct AT access typically requires dialout membership. Stop any other serial client first. With ModemManager inactive, status reads the radio without enabling it. Probe temporarily enables the radio, reads the SIM, signal and registration, then restores and verifies the previous radio setting. Let it finish. Interrupting it can leave the radio on. A missing SIM is a diagnostic result, but blocks connect.

### Manual mobile data

Use NetworkManager with its WWAN plugin and ModemManager. Once the SIM is ready, start ModemManager if needed with `sudo systemctl start ModemManager`. Wait for the GSM device to appear in `nmcli device`. Managed status uses NetworkManager instead of opening the AT port. Profile changes require NetworkManager authorization.

```sh
router connect             # use the carrier database
router status
router disconnect
router connect internet    # alternatively, supply your carrier's APN
router disconnect
```

Connect explicitly requests mobile data and may incur charges. It creates a temporary IPv4 profile for the matching QMI device, with roaming and autoconnect disabled. Metric 32000 keeps lower-metric default routes preferred. This alone cannot detect upstream outages while an Ethernet route still exists. Watch remains observational. Disconnect deletes only the router profile and leaves ModemManager running. Stop ModemManager before returning the serial port to a different client if it was previously inactive.

## Live diagnostics

Run these commands from the repository with Cargo. To use the standalone binary, replace `cargo run --no-default-features --` with its path.

- `cargo run --no-default-features -- ports` lists serial ports without opening them. A listed port may belong to another device.
- `cargo run --no-default-features -- status COM7` opens the selected AT port at 115200 baud and queries SIM readiness, signal and LTE registration. Replace COM7 with a free modem AT port, such as /dev/ttyUSB2 on Linux. Avoid ports owned by another application. CSQ and CEREG are raw modem responses.
- `cargo run --no-default-features -- check 1.1.1.1:443 8.8.8.8:443` tries a TCP connection to each supplied endpoint until one responds. It exits with 0 for success, 1 for failure or 2 for invalid arguments.
- `cargo run --no-default-features -- watch 1.1.1.1:443 8.8.8.8:443` prints state changes until Ctrl+C. Each round waits up to two seconds per target, then sleeps five seconds. Three failed rounds trigger an outage report. One successful round clears it.

Use reachable IP addresses and ports of your choice. These checks measure reachability via the current route, which can include a VPN or mobile connection. A failed endpoint alone cannot establish a primary ISP outage. The monitor never activates LTE or changes routes.
