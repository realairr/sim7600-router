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
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut field = None;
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
        if value == "ERROR" || value.starts_with("+CME ERROR:") {
            return Ok("unavailable".into());
        }
        if let Some(data) = value.strip_prefix(prefix) {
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

pub fn status(name: &str) -> Result<String, String> {
    let mut port = serialport::new(name, 115200)
        .timeout(Duration::from_millis(250))
        .open()
        .map_err(|e| format!("{name}: {e}"))?;
    let mut read = |cmd, prefix| query(&mut port, cmd, prefix).map_err(|e| format!("{cmd}: {e}"));
    let sim = read("AT+CPIN?", "+CPIN:")?;
    let signal = read("AT+CSQ", "+CSQ:")?;
    let registration = read("AT+CEREG?", "+CEREG:")?;
    Ok(format!(
        "SIM: {sim}\nSignal (CSQ): {signal}\nLTE registration (CEREG): {registration}"
    ))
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
}
