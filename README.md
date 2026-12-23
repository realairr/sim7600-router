# SIM7600 Router

A small tray program for the SIM7600G-H USB modem. Plug the modem in when your internet is gone and it puts the computer online over 4G, with 3G and 2G as fallback. It can also watch your normal connection, take over when it fails and step back when it returns.

## Run

Install [stable Rust](https://rustup.rs/), then:

```sh
cargo run --release --bin router-gui
```

The program is a single portable file. Closing the window leaves it in the tray, and Quit in the tray menu disconnects 4G. On Windows it asks for administrator rights at the start, because it switches a network adapter.

## First connection

1. Connect the modem with a SIM that has a data plan.
2. The program puts the modem in network card mode, which takes about half a minute, and returns it to the old mode when you quit. **Advanced > USB mode** turns this off.
3. If your carrier needs an APN or the SIM has a PIN, enter it in **Advanced > SIM and network**.
4. Leave **Automatic failover** on, or press **Use 4G now** to ignore the other network.

If the computer shuts down before the program quits, the modem stays in network card mode until the next normal quit.

## Settings and data

Settings and data usage are in `Documents/sim7600-router`, or in the system's config folder when there is no Documents folder. **Settings** can move them. The hotspot password is not stored there.

The program starts at login by default. On Windows this puts a copy in Program Files, because a file that starts as administrator must not be replaceable by other programs. Turning the option off removes it.

The data limit stops 4G when the plan is used up. The modem cannot know when your plan renews, so set that day yourself. Only traffic that passes while the program runs is counted, and your carrier's count may differ.

## Systems

| | Windows | Linux | macOS |
|---|---|---|---|
| 4G and failover | RNDIS mode | RNDIS, or QMI with ModemManager. Needs NetworkManager | ECM mode |
| Hotspot | Mobile hotspot | NetworkManager | Opens Internet Sharing settings |
| Needs | Administrator | sudo or a desktop session, `dialout` for the serial port | Administrator password when switching |

Live data connections, failover and the hotspot have not been tested on real hardware yet. Reading the modem's status and switching its USB mode work on Linux.

## How failover works

The program tests 1.1.1.1 and 8.8.8.8 on port 443 through the primary adapter every four seconds. Three failures in a row turn 4G on, five successes turn it off. If there is no other network when the modem appears, 4G connects at once. It never changes the primary connection. 4G has the best route priority but stays disabled until needed, so it uses no data while the primary works. Automatic failover does not start while roaming.

If you press Disconnect during an outage, failover waits until the primary connection returns.

## Command line

`router` does the same without a window. Build it for a server with `cargo build --release --no-default-features`.

```sh
router status
router connect internet     # the APN is optional
router disconnect
router run                  # automatic failover until Ctrl+C
router mode rndis           # also ecm and qmi
router hotspot MyWiFi       # asks for the password
router usage
router limit 50 5           # stop at 50 GB, the plan renews on day 5
```

`router help` lists everything. Close the window before you change settings here. Only `router run` counts data and switches the USB mode by itself. `SIM7600_ROUTER_DIR` sets another data folder.
