use crate::config::valid_apn;
use serialport::SerialPortType;
use std::{
    io::{self, Read, Write},
    time::{Duration, Instant},
};

const VENDOR: u16 = 0x1e0e;
/// Cellular interface driven by the host. This is the factory mode.
pub const QMI: u16 = 0x9001;
/// USB network card for Windows and Linux.
pub const RNDIS: u16 = 0x9011;
/// USB network card for macOS.
pub const ECM: u16 = 0x9018;
/// The network card mode this system supports without extra drivers.
pub const NETWORK_CARD: u16 = if cfg!(target_os = "macos") {
    ECM
} else {
    RNDIS
};

pub trait Port: Read + Write + Send {}
impl<T: Read + Write + Send + ?Sized> Port for T {}

/// USB product ID of the connected modem. Works without a serial driver.
pub fn usb_mode() -> Option<u16> {
    use nusb::MaybeFuture;
    nusb::list_devices()
        .wait()
        .ok()?
        .find(|device| device.vendor_id() == VENDOR)
        .map(|device| device.product_id())
}

pub fn mode_name(pid: u16) -> &'static str {
    match pid {
        QMI => "QMI",
        RNDIS => "RNDIS",
        ECM => "ECM",
        _ => "unknown mode",
    }
}

/// The AT channel follows the diagnostic and NMEA ports. RNDIS puts two network
/// interfaces in front of them.
fn at_interface(pid: u16) -> u8 {
    if pid == RNDIS { 4 } else { 2 }
}

pub fn ports() -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for port in serialport::available_ports().map_err(|e| e.to_string())? {
        let suffix = match port.port_type {
            SerialPortType::UsbPort(info) => format!("  USB {:04x}:{:04x}", info.vid, info.pid),
            _ => String::new(),
        };
        names.push(format!("{}{suffix}", port.port_name));
    }
    names.sort();
    Ok(names)
}

/// One line without its ending. Skips empty lines.
pub(crate) fn read_line(port: &mut (impl Read + ?Sized), deadline: Instant) -> io::Result<String> {
    let mut line = Vec::new();
    while Instant::now() < deadline {
        let mut byte = [0];
        match port.read_exact(&mut byte) {
            Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
            result => result?,
        }
        if !matches!(byte[0], b'\r' | b'\n') {
            if line.len() >= 1024 {
                return Err(io::Error::other("Oversized AT line"));
            }
            line.push(byte[0]);
            continue;
        }
        let text = String::from_utf8_lossy(&line).trim().to_owned();
        if !text.is_empty() {
            return Ok(text);
        }
        line.clear();
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "AT response timed out",
    ))
}

fn is_error(line: &str) -> bool {
    line == "ERROR" || line.starts_with("+CME ERROR:") || line.starts_with("+CMS ERROR:")
}

/// Every line of the answer, with whatever the modem adds on its own.
pub(crate) fn lines(
    port: &mut (impl Read + Write + ?Sized),
    command: &str,
    seconds: u64,
) -> io::Result<Vec<String>> {
    write!(port, "{command}\r")?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut answer = Vec::new();
    loop {
        let line = read_line(port, deadline)?;
        if line == "OK" {
            return Ok(answer);
        }
        if is_error(&line) {
            return Err(io::Error::other(line));
        }
        answer.push(line);
    }
}

// Only return the requested field. Unsolicited modem messages can contain private data.
pub(crate) fn query(
    port: &mut (impl Read + Write + ?Sized),
    command: &str,
    prefix: &str,
) -> io::Result<String> {
    write!(port, "{command}\r")?;
    let slow = ["AT+CFUN=", "ATD", "ATA", "AT+CHUP"];
    let seconds = if slow.iter().any(|slow| command.starts_with(slow)) {
        15
    } else {
        4
    };
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut field = prefix.is_empty().then(String::new);
    loop {
        let value = read_line(port, deadline)?;
        if value == "OK" {
            return field.ok_or_else(|| io::Error::other("Missing AT field"));
        }
        // The SIM7600G-H reports a missing card before the final OK for CFUN=1.
        if command == "AT+CFUN=1" && missing_sim(&value) {
            continue;
        }
        if is_error(&value) {
            return Err(io::Error::other(value));
        }
        if !prefix.is_empty()
            && let Some(data) = value.strip_prefix(prefix)
        {
            let data = data.trim();
            if data.bytes().all(|c| c.is_ascii_graphic() || c == b' ') && !data.is_empty() {
                field = Some(data.to_owned());
            }
        }
    }
}

fn open(name: &str) -> Result<Box<dyn Port>, String> {
    let port = serialport::new(name, 115200)
        .timeout(Duration::from_millis(250))
        .open()
        .map_err(|e| {
            // Windows gives a port to one program and reports the rest as missing.
            if cfg!(windows) && e.kind() == serialport::ErrorKind::NoDevice {
                "Another program is using the modem. Close it and try again.".into()
            } else {
                format!("{name}: {e}")
            }
        })?;
    port.clear(serialport::ClearBuffer::Input)
        .map_err(|e| e.to_string())?;
    Ok(Box::new(port))
}

/// The sound of a call, two interfaces after the AT channel.
#[cfg(not(target_os = "macos"))]
pub fn sound_port() -> Result<Box<dyn Port>, String> {
    serialport::available_ports()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find_map(|port| match port.port_type {
            SerialPortType::UsbPort(info)
                if info.vid == VENDOR && info.interface == Some(at_interface(info.pid) + 2) =>
            {
                Some(port.port_name)
            }
            _ => None,
        })
        .ok_or("The modem has no sound port.".into())
        .and_then(|name| open(&name))
}

#[cfg(target_os = "macos")]
pub fn sound_port() -> Result<Box<dyn Port>, String> {
    open_usb(2)
}

/// Finds the AT port by USB ID, then makes it prove itself.
#[cfg(not(target_os = "macos"))]
pub fn find() -> Result<Box<dyn Port>, String> {
    let mut ports: Vec<_> = serialport::available_ports()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|port| match port.port_type {
            SerialPortType::UsbPort(info) if info.vid == VENDOR => Some((
                info.interface != Some(at_interface(info.pid)),
                port.port_name,
            )),
            _ => None,
        })
        .collect();
    if ports.is_empty() {
        return Err(if usb_mode().is_none() {
            "No modem. Connect the SIM7600 over USB.".into()
        } else if cfg!(windows) {
            "Install the SIMCom USB driver to see the signal and SIM.".into()
        } else {
            "The modem has no serial port. Check the option kernel driver.".into()
        });
    }
    ports.sort();
    // Linux lets two programs open one port, and then both read half of every answer.
    #[cfg(target_os = "linux")]
    if let Some(user) = ports
        .iter()
        .find_map(|(_, name)| crate::os::port_user(name))
    {
        return Err(format!("{user} is using the modem. Stop it and try again."));
    }
    let mut problem = String::new();
    for (_, name) in ports {
        match open(&name).and_then(|mut port| {
            query(&mut *port, "AT", "").map_err(|e| format!("{name}: {e}"))?;
            Ok(port)
        }) {
            Ok(port) => return Ok(port),
            // Keep the first one, it belongs to the most likely port.
            Err(e) if problem.is_empty() => problem = e,
            Err(_) => {}
        }
    }
    Err(format!("The modem does not answer. {problem}"))
}

/// macOS creates no serial device for this modem, so talk to its USB endpoints.
#[cfg(target_os = "macos")]
pub fn find() -> Result<Box<dyn Port>, String> {
    let mut port = open_usb(0)?;
    query(&mut *port, "AT", "").map_err(|e| format!("The modem does not answer: {e}"))?;
    Ok(port)
}

/// Counts interfaces from the AT channel.
#[cfg(target_os = "macos")]
fn open_usb(offset: u8) -> Result<Box<dyn Port>, String> {
    use nusb::{
        MaybeFuture,
        descriptors::TransferType,
        transfer::{Bulk, ControlOut, ControlType, Direction, In, Out, Recipient},
    };
    struct Usb<R, W>(R, W);
    impl<R: Read, W> Read for Usb<R, W> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0.read(buffer)
        }
    }
    impl<R, W: Write> Write for Usb<R, W> {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            // Every command is a single write, so send it at once.
            let sent = self.1.write(buffer)?;
            self.1.flush()?;
            Ok(sent)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.1.flush()
        }
    }
    let info = nusb::list_devices()
        .wait()
        .map_err(|e| e.to_string())?
        .find(|device| device.vendor_id() == VENDOR)
        .ok_or("No modem. Connect the SIM7600 over USB.")?;
    let number = at_interface(info.product_id()) + offset;
    let usb = |e: String| format!("The modem's USB port is not available: {e}");
    let device = info.open().wait().map_err(|e| usb(e.to_string()))?;
    let interface = device
        .claim_interface(number)
        .wait()
        .map_err(|e| usb(e.to_string()))?;
    let address = |direction| {
        interface
            .descriptor()
            .and_then(|d| {
                d.endpoints()
                    .find(|e| e.transfer_type() == TransferType::Bulk && e.direction() == direction)
                    .map(|e| e.address())
            })
            .ok_or_else(|| usb("no bulk endpoint".into()))
    };
    // Raise DTR and RTS, as the Linux serial driver does.
    let _ = interface
        .control_out(
            ControlOut {
                control_type: ControlType::Class,
                recipient: Recipient::Interface,
                request: 0x22,
                value: 3,
                index: number.into(),
                data: &[],
            },
            Duration::from_millis(500),
        )
        .wait();
    let reader = interface
        .endpoint::<Bulk, In>(address(Direction::In)?)
        .map_err(|e| usb(e.to_string()))?
        .reader(4096)
        .with_read_timeout(Duration::from_millis(250));
    let writer = interface
        .endpoint::<Bulk, Out>(address(Direction::Out)?)
        .map_err(|e| usb(e.to_string()))?
        .writer(512)
        .with_write_timeout(Duration::from_secs(2));
    Ok(Box::new(Usb(reader, writer)))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub radio: bool,
    /// READY, SIM PIN, SIM PUK, or "not inserted".
    pub sim: String,
    pub operator: Option<String>,
    pub dbm: Option<i32>,
    /// 4G, 3G or 2G while registered.
    pub technology: Option<&'static str>,
    pub registration: &'static str,
    pub network: Option<Network>,
}

impl Status {
    pub fn roaming(&self) -> bool {
        self.registration == "roaming"
    }

    /// 0 to 4, like the bars on a phone.
    pub fn bars(&self) -> u8 {
        match self.dbm {
            Some(-75..) => 4,
            Some(-85..) => 3,
            Some(-95..) => 2,
            Some(-109..) => 1,
            _ => 0,
        }
    }

    /// Why this SIM cannot carry data, in words a person can act on.
    pub fn problem(&self) -> Option<String> {
        match self.sim.as_str() {
            "READY" | "" => None,
            "not inserted" => Some("No SIM card in the modem.".into()),
            "SIM PIN" => Some("The SIM needs its PIN. Enter it under SIM and network.".into()),
            "SIM PUK" => Some("The SIM is locked. Put it in a phone and enter the PUK.".into()),
            other => Some(format!("The SIM is not ready: {other}.")),
        }
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.radio {
            return write!(f, "Radio: off");
        }
        write!(
            f,
            "SIM: {}\nOperator: {}\nSignal: {}\nNetwork: {}, {}",
            self.sim,
            self.operator.as_deref().unwrap_or("none"),
            self.dbm.map_or("unknown".into(), |n| format!("{n} dBm")),
            self.technology.unwrap_or("no service"),
            self.registration
        )
    }
}

/// Which generations the modem may use. Auto falls from 4G to 3G and 2G.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    Auto,
    Lte,
    Umts,
    Gsm,
}

impl Network {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Lte, Self::Umts, Self::Gsm];

    fn value(self) -> &'static str {
        match self {
            Self::Auto => "2",
            Self::Lte => "38",
            Self::Umts => "14",
            Self::Gsm => "13",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Lte => "4G",
            Self::Umts => "3G",
            Self::Gsm => "2G",
        }
    }
}

fn text(e: io::Error) -> String {
    e.to_string()
}

fn radio_is_on(port: &mut (impl Port + ?Sized)) -> Result<bool, String> {
    let radio = query(port, "AT+CFUN?", "+CFUN:").map_err(text)?;
    Ok(radio != "0" && radio != "4")
}

fn read_status(port: &mut (impl Port + ?Sized)) -> Result<Status, String> {
    if !radio_is_on(port)? {
        return Ok(Status::default());
    }
    let sim = sim_state(port)?;
    let signal = query(port, "AT+CSQ", "+CSQ:").map_err(text)?;
    let dbm = match signal.split(',').next().and_then(|v| v.parse::<i32>().ok()) {
        Some(n @ 0..=31) => Some(2 * n - 113),
        _ => None,
    };
    // CEREG covers 4G only. CGREG also knows about 3G and 2G.
    let mut registration = "not registered";
    for (command, prefix) in [("AT+CEREG?", "+CEREG:"), ("AT+CGREG?", "+CGREG:")] {
        let value = query(port, command, prefix).map_err(text)?;
        let state = match value.split(',').nth(1).map(str::trim) {
            Some("1") => "home",
            Some("5") => "roaming",
            Some("2") => "searching",
            Some("3") => "denied",
            _ => continue,
        };
        registration = state;
        if matches!(state, "home" | "roaming") {
            break;
        }
    }
    // The rest is nice to have. Older firmware may lack a command.
    let field = |port: &mut _, command: &str, prefix: &str, index: usize| {
        query(port, command, prefix).ok().and_then(|value| {
            value
                .split(',')
                .nth(index)
                .map(|part| part.trim().trim_matches('"').to_owned())
        })
    };
    let technology =
        match field(port, "AT+CNSMOD?", "+CNSMOD:", 1).and_then(|value| value.parse::<u8>().ok()) {
            Some(1..=3) => Some("2G"),
            Some(4..=7) => Some("3G"),
            Some(8) => Some("4G"),
            _ => None,
        };
    let operator = field(port, "AT+COPS?", "+COPS:", 2).filter(|name| !name.is_empty());
    let network = field(port, "AT+CNMP?", "+CNMP:", 0)
        .and_then(|value| Network::ALL.into_iter().find(|mode| mode.value() == value));
    Ok(Status {
        radio: true,
        sim,
        operator,
        dbm,
        technology,
        registration,
        network,
    })
}

fn missing_sim(value: &str) -> bool {
    matches!(value, "+CME ERROR: SIM not inserted" | "+CME ERROR: 10")
}

fn sim_state(port: &mut (impl Port + ?Sized)) -> Result<String, String> {
    match query(port, "AT+CPIN?", "+CPIN:") {
        Ok(value) => Ok(value),
        Err(e) if missing_sim(&e.to_string()) => Ok("not inserted".into()),
        Err(e) => Err(format!("SIM: {e}")),
    }
}

/// Reads the modem on a given port, or on the one that belongs to the SIM7600.
pub fn status(name: Option<&str>) -> Result<Status, String> {
    read_status(&mut *connect(name)?)
}

fn connect(name: Option<&str>) -> Result<Box<dyn Port>, String> {
    name.map_or_else(find, open)
}

/// Turns the radio on and sets the APN for network card modes.
pub fn prepare(apn: &str) -> Result<Status, String> {
    prepare_port(&mut *find()?, apn, || {
        std::thread::sleep(Duration::from_secs(3))
    })
}

fn prepare_port(
    port: &mut (impl Port + ?Sized),
    apn: &str,
    mut wait: impl FnMut(),
) -> Result<Status, String> {
    if !valid_apn(apn) {
        return Err("The APN may contain only letters, digits, dots and hyphens.".into());
    }
    let mut on = radio_is_on(port)?;
    if !apn.is_empty() {
        let wanted = format!("1,\"IP\",\"{apn}\"");
        // The reply lists every profile and the first one is ours.
        let current = query(port, "AT+CGDCONT?", "+CGDCONT: 1,").unwrap_or_default();
        if !current.starts_with(&wanted[2..]) {
            query(port, &format!("AT+CGDCONT={wanted}"), "").map_err(text)?;
            if on {
                // The network only sees a new APN after the modem attaches again.
                query(port, "AT+CFUN=4", "").map_err(text)?;
                on = false;
            }
        }
    }
    if !on {
        query(port, "AT+CFUN=1", "").map_err(text)?;
        wait();
    }
    read_status(port)
}

pub fn set_network(mode: Network) -> Result<(), String> {
    query(&mut *find()?, &format!("AT+CNMP={}", mode.value()), "")
        .map(drop)
        .map_err(text)
}

/// Stored in the modem. It restarts and comes back as a different USB device.
pub fn set_usb_mode(pid: u16) -> Result<(), String> {
    if !matches!(pid, QMI | RNDIS | ECM) {
        return Err("Unsupported USB mode".into());
    }
    query(&mut *find()?, &format!("AT+CUSBPIDSWITCH={pid:x},1,1"), "")
        .map(drop)
        .map_err(text)
}

/// Sends the PIN once. Three wrong PINs lock a SIM, so nothing here retries.
pub fn unlock(pin: &str) -> Result<(), String> {
    unlock_port(&mut *find()?, pin)
}

fn unlock_port(port: &mut (impl Port + ?Sized), pin: &str) -> Result<(), String> {
    if !(4..=8).contains(&pin.len()) || !pin.bytes().all(|c| c.is_ascii_digit()) {
        return Err("A PIN has 4 to 8 digits.".into());
    }
    match sim_state(port)?.as_str() {
        "SIM PIN" => {}
        "READY" => return Err("The SIM is already unlocked.".into()),
        other => return Err(format!("The SIM does not ask for a PIN: {other}.")),
    }
    query(port, &format!("AT+CPIN=\"{pin}\""), "")
        .map(drop)
        .map_err(|_| {
            "Wrong PIN. Check it before you try again, three mistakes lock the SIM.".into()
        })
}

/// Checks the SIM and restores the radio afterwards.
pub fn probe(name: Option<&str>) -> Result<Status, String> {
    probe_radio(&mut *connect(name)?, || {
        std::thread::sleep(Duration::from_secs(3))
    })
}

fn probe_radio(port: &mut (impl Port + ?Sized), wait: impl FnOnce()) -> Result<Status, String> {
    let original = query(port, "AT+CFUN?", "+CFUN:").map_err(|e| e.to_string())?;
    match original.as_str() {
        "1" => return read_status(port),
        "0" | "4" => (),
        _ => return Err(format!("Unexpected CFUN {original}")),
    }
    let result = query(port, "AT+CFUN=1", "")
        .map_err(|e| e.to_string())
        .and_then(|_| {
            wait();
            read_status(port)
        });
    query(port, &format!("AT+CFUN={original}"), "")
        .map_err(|e| format!("Could not restore CFUN {original}: {e}"))?;
    let restored = query(port, "AT+CFUN?", "+CFUN:").map_err(|e| e.to_string())?;
    if restored != original {
        return Err(format!("Radio restore failed: CFUN {restored}"));
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) struct Fake(&'static [u8], pub(crate) Vec<u8>);
    impl Fake {
        pub(crate) fn new(answer: &'static [u8]) -> Self {
            Self(answer, vec![])
        }
    }
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.read(b)
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.1.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn filters_echo_and_unsolicited_lines() {
        let mut p = Fake(b"AT+CSQ\r\r\nRING\r\n+CSQ: 21,99\r\nOK\r\n", vec![]);
        assert_eq!(query(&mut p, "AT+CSQ", "+CSQ:").unwrap(), "21,99");
        assert_eq!(p.1, b"AT+CSQ\r");
    }

    #[test]
    fn restores_radio_after_sim_error() {
        let mut p = Fake(
            b"+CFUN: 0\rOK\rOK\r+CFUN: 1\rOK\rERROR\rOK\r+CFUN: 0\rOK\r",
            vec![],
        );
        assert!(probe_radio(&mut p, || {}).is_err());
        assert!(p.1.ends_with(b"AT+CFUN=0\rAT+CFUN?\r"));
    }

    #[test]
    fn sim7600_no_card_before_ok() {
        let mut p = Fake(b"+CFUN: 0\rOK\r+CME ERROR: SIM not inserted\r\n\r\nOK\r+CFUN: 1\rOK\r+CME ERROR: SIM not inserted\r+CSQ: 22,99\rOK\r+CEREG: 0,4\rOK\r+CGREG: 0,2\rOK\r+SIMCARD: NOT AVAILABLE\r+CNSMOD: 0,0\rOK\rERROR\r+CNMP: 2\rOK\rOK\r+CFUN: 0\rOK\r",vec![]);
        let status = probe_radio(&mut p, || {}).unwrap();
        assert_eq!(status.sim, "not inserted");
        assert_eq!(status.dbm, Some(-69));
        assert_eq!(status.registration, "searching");
        assert_eq!(status.network, Some(Network::Auto));
        assert!(status.problem().is_some());
        assert!(p.0.is_empty());
    }

    #[test]
    fn reads_a_registered_3g_modem() {
        let mut p = Fake(
            b"+CFUN: 1\rOK\r+CPIN: READY\rOK\r+CSQ: 14,99\rOK\r+CEREG: 0,0\rOK\r+CGREG: 0,5\rOK\r+CNSMOD: 0,5\rOK\r+COPS: 0,0,\"Plus\",2\rOK\r+CNMP: 38\rOK\r",
            vec![],
        );
        let status = read_status(&mut p).unwrap();
        assert_eq!(status.operator.as_deref(), Some("Plus"));
        assert_eq!(status.technology, Some("3G"));
        assert_eq!(status.network, Some(Network::Lte));
        assert!(status.roaming());
        assert_eq!((status.bars(), status.problem()), (3, None));
    }

    const READY: &str =
        "+CFUN: 1\rOK\r+CPIN: READY\rOK\r+CSQ: 20,99\rOK\r+CEREG: 0,1\rOK\rERROR\rERROR\rERROR\r";

    #[test]
    fn a_new_apn_reattaches_and_a_known_one_does_not() {
        let new = format!(
            "+CFUN: 1\rOK\r+CGDCONT: 1,\"IP\",\"old\",\"0.0.0.0\"\rOK\rOK\rOK\rOK\r{READY}"
        );
        let mut p = Fake(new.leak().as_bytes(), vec![]);
        assert_eq!(
            prepare_port(&mut p, "internet", || {}).unwrap().sim,
            "READY"
        );
        let sent = String::from_utf8(p.1).unwrap();
        assert!(sent.contains("AT+CGDCONT=1,\"IP\",\"internet\"\rAT+CFUN=4\rAT+CFUN=1\r"));

        let same = format!(
            "+CFUN: 1\rOK\r+CGDCONT: 1,\"IP\",\"internet\",\"0.0.0.0\"\r+CGDCONT: 2,\"IP\",\"ims\"\rOK\r{READY}"
        );
        let mut p = Fake(same.leak().as_bytes(), vec![]);
        prepare_port(&mut p, "internet", || {}).unwrap();
        assert!(!String::from_utf8(p.1).unwrap().contains("CFUN="));
    }

    #[test]
    fn sends_a_pin_once_and_only_when_asked() {
        let mut p = Fake(
            b"+CPIN: SIM PIN\rOK\r+CME ERROR: incorrect password\r",
            vec![],
        );
        assert!(
            unlock_port(&mut p, "1234")
                .unwrap_err()
                .starts_with("Wrong PIN")
        );
        assert_eq!(p.1, b"AT+CPIN?\rAT+CPIN=\"1234\"\r");
        let mut p = Fake(b"+CPIN: SIM PUK\rOK\r", vec![]);
        assert!(unlock_port(&mut p, "1234").is_err());
        assert_eq!(p.1, b"AT+CPIN?\r");
        let mut p = Fake(b"", vec![]);
        assert!(unlock_port(&mut p, "12\";").is_err());
        assert!(p.1.is_empty());
    }
}
