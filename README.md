# SIM7600 Router

A small tray program for the SIM7600G-H USB modem. Plug the modem in when your internet is gone and it puts the computer online over 4G, with 3G and 2G as fallback. It can also watch your normal connection, take over when it fails and step back when it returns. Text messages, calls and GPS work from the same window.

![The main window, with example data](docs/window.png)

## Run

Download the file for your system from [Releases](https://github.com/realairr/sim7600-router/releases) and unpack it. `router-gui` is the window, `router` is the command line.

The files are not signed. On Windows choose **More info > Run anyway**. On macOS run `xattr -d com.apple.quarantine router router-gui` first.

To build it yourself, install [stable Rust](https://rustup.rs/), then:

```sh
cargo run --release --bin router-gui
```

On Linux, call sound needs the ALSA headers to build: `libasound2-dev` on Ubuntu, `alsa-lib-devel` on Fedora.

The program is a single portable file. Closing the window leaves it in the tray, and Quit in the tray menu disconnects 4G. On Windows it stays off until you press **Turn on** and approve administrator rights, which it needs to switch the 4G network card. When it starts at login, it does not ask again.

## First connection

On Windows, first install the driver for the modem's serial ports. Download [SIM7600X_driver.zip](https://files.waveshare.com/upload/8/8c/SIM7600X_driver.zip) from Waveshare, open the `Windows10` folder, right-click `simser.inf` and choose **Install**. Then unplug the modem and plug it in again. The driver for the network card is part of Windows, and the program sets it up.

1. Connect the modem with a SIM that has a data plan.
2. The program puts the modem in network card mode, which takes about half a minute, and returns it to the old mode when you quit. **Advanced > USB mode** turns this off.
3. If your carrier needs an APN or the SIM has a PIN, enter it in **Advanced > SIM and network**.
4. Leave **Automatic failover** on, or press **Use 4G now** to ignore the other network.

If the computer shuts down before the program quits, the modem stays in network card mode until the next normal quit.

## Settings and data

Settings and data usage are in `Documents/sim7600-router`, or in the system's config folder when there is no Documents folder. **Settings** can move them. The hotspot password is not stored there.

The program starts at login by default. On Windows this puts a copy in Program Files, because a file that starts as administrator must not be replaceable by other programs. Turning the option off removes it.

The data limit stops 4G when the plan is used up. The modem cannot know when your plan renews, so set it yourself: a day of the month, or a number of days from a start date, which is usual for prepaid.

Only traffic that passes while the program runs is counted. **Data > Ask the carrier** sends a code such as `*100#` and shows the answer. Carriers word it differently, so the program does not read numbers from it. Enter the real total under **Correct the used data** and counting continues from there until the plan renews.

## Messages, calls and GPS

These are under **Advanced**. Messages and calls need a working SIM, GPS does not.

- **Messages** stay in the SIM's memory. Long texts and all alphabets work. The program shows how many messages a text costs.
- **Calls** use the default microphone and speakers. The window opens when somebody calls. Your carrier must support calls on this modem.
- **GPS** needs a separate antenna on the modem's GNSS connector and a view of the sky. The 4G antenna does not work for it. On the Waveshare SIM7600G-H dongle the outside `ANT` connector is for 4G; the GNSS one is inside the case and the antenna is sold separately. GPS is off until you turn it on.

## Systems

| | Windows | Linux | macOS |
|---|---|---|---|
| 4G and failover | RNDIS mode | RNDIS, or QMI with ModemManager. Needs NetworkManager | ECM mode |
| Hotspot | Mobile hotspot | NetworkManager | Opens Internet Sharing settings |
| Needs | Administrator | sudo or a desktop session, `dialout` for the serial port | Administrator password when switching |

Tested on real hardware so far: reading the modem's status, switching its USB mode and turning GPS on and off, on Linux, and installing the network card on Windows 10. Data connections, failover, the hotspot, messages and calls still wait for a test with a SIM.

## How failover works

The program tests 1.1.1.1 and 8.8.8.8 on port 443 through the primary adapter every four seconds. Three failures in a row turn 4G on, five successes turn it off. If there is no other network when the modem appears, 4G connects at once. It never changes the primary connection. 4G has the best route priority but stays disabled until needed, so it uses no data while the primary works. Automatic failover does not start while roaming, and it disconnects when roaming begins. **Use 4G now** still works.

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
router ussd "*100#"         # ask the carrier what is left
router sms                  # list messages
router sms send +48123456789
router gps
```

`router help` lists everything. Close the window before you change settings here. Only `router run` counts data and switches the USB mode by itself. `SIM7600_ROUTER_DIR` sets another data folder.

## License

[Apache 2.0](LICENSE). Copyright 2026 airr_.
