use serialport::SerialPortType;
use std::{
    io::{self, Read, Write},
    time::{Duration, Instant},
};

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

// Only return the requested field. Unsolicited modem messages can contain private data.
fn query(port: &mut (impl Read + Write), command: &str, prefix: &str) -> io::Result<String> {
    write!(port, "{command}\r")?;
    let deadline = Instant::now()
        + Duration::from_secs(if command.starts_with("AT+CFUN=") {
            15
        } else {
            4
        });
    let mut field = prefix.is_empty().then(String::new);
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
        let value = String::from_utf8_lossy(&line);
        let value = value.trim();
        if value == "OK" {
            return field.ok_or_else(|| io::Error::other("Missing AT field"));
        }
        // The SIM7600G-H reports a missing card before the final OK for CFUN=1.
        if command == "AT+CFUN=1" && missing_sim(value) {
            line.clear();
            continue;
        }
        if value == "ERROR" || value.starts_with("+CME ERROR:") {
            return Err(io::Error::other(value.to_owned()));
        }
        if !prefix.is_empty()
            && let Some(data) = value.strip_prefix(prefix)
        {
            let data = data.trim();
            if data.bytes().all(|c| c.is_ascii_graphic() || c == b' ') && !data.is_empty() {
                field = Some(data.to_owned());
            }
        }
        line.clear();
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "AT response timed out",
    ))
}

fn open(name: &str) -> Result<Box<dyn serialport::SerialPort>, String> {
    let port = serialport::new(name, 115200)
        .timeout(Duration::from_millis(250))
        .open()
        .map_err(|e| format!("{name}: {e}"))?;
    port.clear(serialport::ClearBuffer::Input)
        .map_err(|e| e.to_string())?;
    Ok(port)
}

#[derive(Debug)]
pub struct Status {
    pub sim: String,
    details: String,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SIM: {}\n{}", self.sim, self.details)
    }
}

fn read_status(port: &mut (impl Read + Write)) -> Result<Status, String> {
    let radio = query(port, "AT+CFUN?", "+CFUN:").map_err(|e| e.to_string())?;
    if radio == "0" || radio == "4" {
        return Ok(Status {
            sim: "unknown while radio is off".into(),
            details: format!("Radio: off (CFUN {radio})"),
        });
    }
    let sim = sim_state(port)?;
    let signal = query(port, "AT+CSQ", "+CSQ:").map_err(|e| e.to_string())?;
    let registration = query(port, "AT+CEREG?", "+CEREG:").map_err(|e| e.to_string())?;
    let strength = match signal.split(',').next().and_then(|v| v.parse::<i32>().ok()) {
        Some(n @ 0..=31) => format!("{} dBm", 2 * n - 113),
        _ => "unknown".into(),
    };
    let state = match registration.split(',').nth(1) {
        Some("1") => "home",
        Some("5") => "roaming",
        Some("2") => "searching",
        Some("3") => "denied",
        _ => "not registered or unknown",
    };
    let details = format!(
        "Radio: CFUN {radio}\nSignal: {strength} (CSQ {signal})\nLTE: {state} (CEREG {registration})"
    );
    Ok(Status { sim, details })
}

fn missing_sim(value: &str) -> bool {
    matches!(value, "+CME ERROR: SIM not inserted" | "+CME ERROR: 10")
}

fn sim_state(port: &mut (impl Read + Write)) -> Result<String, String> {
    match query(port, "AT+CPIN?", "+CPIN:") {
        Ok(value) => Ok(value),
        Err(e) if missing_sim(&e.to_string()) => Ok("not inserted".into()),
        Err(e) => Err(format!("SIM: {e}")),
    }
}

pub fn status(name: &str) -> Result<String, String> {
    read_status(&mut open(name)?).map(|s| s.to_string())
}

#[cfg(target_os = "linux")]
pub fn probe(name: &str) -> Result<Status, String> {
    let mut port = open(name)?;
    probe_radio(&mut port, || std::thread::sleep(Duration::from_secs(3)))
}

#[cfg(any(target_os = "linux", test))]
fn probe_radio(port: &mut (impl Read + Write), wait: impl FnOnce()) -> Result<Status, String> {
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
    result.map(|mut s| {
        s.details.push_str(&format!("\nRestored CFUN {original}"));
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fake(&'static [u8], Vec<u8>);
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
        let mut p = Fake(b"+CFUN: 0\rOK\r+CME ERROR: SIM not inserted\r\n\r\nOK\r+CFUN: 1\rOK\r+CME ERROR: SIM not inserted\r+CSQ: 22,99\rOK\r+CEREG: 0,4\rOK\r+SIMCARD: NOT AVAILABLE\rOK\r+CFUN: 0\rOK\r",vec![]);
        let status = probe_radio(&mut p, || {}).unwrap();
        assert_eq!(status.sim, "not inserted");
        assert!(status.details.contains("-69 dBm"));
        assert!(status.details.ends_with("Restored CFUN 0"));
        assert!(p.0.is_empty());
    }
}
