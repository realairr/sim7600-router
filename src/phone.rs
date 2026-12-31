//! Messages, carrier codes, position and calls. Everything but the sound.
use crate::{
    modem::{Port, lines, query, read_line},
    pdu,
};
use std::{
    io,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sms {
    /// Places in the SIM memory. A long message takes several.
    pub places: Vec<u32>,
    pub from: String,
    pub date: String,
    pub text: String,
    pub unread: bool,
}

/// Newest first.
pub fn sms_list(port: &mut (impl Port + ?Sized)) -> Result<Vec<Sms>, String> {
    let failed = |e: io::Error| format!("Could not read the messages: {e}");
    query(port, "AT+CMGF=0", "").map_err(failed)?;
    let answer = lines(port, "AT+CMGL=4", 20).map_err(failed)?;
    let mut stored = Vec::new();
    for pair in answer.windows(2) {
        let Some(head) = pair[0].strip_prefix("+CMGL:") else {
            continue;
        };
        let mut fields = head.split(',').map(str::trim);
        let place = fields.next().and_then(|v| v.parse().ok());
        let unread = fields.next() == Some("0");
        if let Some((place, part)) = place.zip(pdu::decode(&pair[1])) {
            stored.push((place, unread, part));
        }
    }
    Ok(join(stored))
}

fn join(stored: Vec<(u32, bool, pdu::Part)>) -> Vec<Sms> {
    type Pieces = Vec<(u8, u32, String)>;
    type Message = (Option<(u16, u8)>, Pieces, Sms);
    let mut messages: Vec<Message> = Vec::new();
    for (place, unread, part) in stored {
        let key = part.split.map(|(reference, total, _)| (reference, total));
        let number = part.split.map_or(1, |(_, _, number)| number);
        // References repeat, so a second copy of a piece starts a new message.
        let open = messages.iter_mut().find(|(other, pieces, sms)| {
            key.is_some()
                && *other == key
                && sms.from == part.from
                && pieces.iter().all(|piece| piece.0 != number)
        });
        if let Some((_, pieces, sms)) = open {
            pieces.push((number, place, part.text));
            sms.unread |= unread;
        } else {
            let sms = Sms {
                places: vec![],
                from: part.from,
                date: part.date,
                text: String::new(),
                unread,
            };
            messages.push((key, vec![(number, place, part.text)], sms));
        }
    }
    let mut messages: Vec<_> = messages
        .into_iter()
        .map(|(key, mut pieces, mut sms)| {
            pieces.sort();
            sms.places = pieces.iter().map(|piece| piece.1).collect();
            sms.text = pieces.iter().map(|piece| piece.2.as_str()).collect();
            if key.is_some_and(|(_, total)| pieces.len() < usize::from(total)) {
                sms.text += " (part of this message is missing)";
            }
            sms
        })
        .collect();
    messages.sort_by(|a, b| b.date.cmp(&a.date));
    messages
}

pub fn sms_delete(port: &mut (impl Port + ?Sized), places: &[u32]) -> Result<(), String> {
    for place in places {
        query(port, &format!("AT+CMGD={place}"), "")
            .map_err(|e| format!("Could not delete the message: {e}"))?;
    }
    Ok(())
}

pub fn valid_number(number: &str) -> bool {
    let digits = number.strip_prefix('+').unwrap_or(number);
    (2..=20).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit())
}

/// People paste numbers with spaces and dashes.
pub fn clean_number(number: &str) -> String {
    number
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '(' | ')'))
        .collect()
}

/// Every part costs money, so a pasted book is a mistake.
const MAX_PARTS: usize = 10;

pub fn sms_send(port: &mut (impl Port + ?Sized), number: &str, text: &str) -> Result<(), String> {
    let number = clean_number(number);
    if !valid_number(&number) {
        return Err("Enter a phone number, for example +48123456789.".into());
    }
    if text.trim().is_empty() {
        return Err("Write a message first.".into());
    }
    if pdu::count(text) > MAX_PARTS {
        return Err(format!(
            "The text is too long, the limit is {MAX_PARTS} messages."
        ));
    }
    let failed = |e: io::Error| format!("The message was not sent: {e}");
    query(port, "AT+CMGF=0", "").map_err(failed)?;
    let reference = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as u8);
    let parts = pdu::encode(&number, text, reference);
    let total = parts.len();
    for (i, (length, pdu)) in parts.into_iter().enumerate() {
        send_pdu(port, length, &pdu).map_err(|e| {
            if i == 0 {
                e
            } else {
                format!("Only {i} of {total} parts were sent. {e}")
            }
        })?;
    }
    Ok(())
}

fn send_pdu(port: &mut (impl Port + ?Sized), length: usize, pdu: &str) -> Result<(), String> {
    let failed = |e: io::Error| format!("The message was not sent: {e}");
    open_prompt(port, length).map_err(failed)?;
    // The network can take a minute. Sending again could charge twice.
    match lines(port, &format!("{pdu}\x1a"), 60) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => Err(
            "The network did not confirm the message. It may still arrive, so do not send it again at once."
                .into(),
        ),
        Err(e) => Err(failed(e)),
    }
}

fn open_prompt(port: &mut (impl Port + ?Sized), length: usize) -> io::Result<()> {
    write!(port, "AT+CMGS={length}\r")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    loop {
        let mut byte = [0];
        match port.read_exact(&mut byte) {
            Err(e) if e.kind() == io::ErrorKind::TimedOut && Instant::now() < deadline => continue,
            Err(e) => {
                // Escape leaves the prompt, or the next command would become a message.
                let _ = write!(port, "\x1b");
                return Err(e);
            }
            Ok(()) => {}
        }
        if byte[0] == b'>' {
            return Ok(());
        }
        seen.push(byte[0]);
        let text = String::from_utf8_lossy(&seen);
        if text.contains("ERROR") && text.ends_with(['\r', '\n']) {
            return Err(io::Error::other(text.trim().to_owned()));
        }
    }
}

pub fn valid_code(code: &str) -> bool {
    (2..=40).contains(&code.len())
        && code
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'*' | b'#'))
}

/// Asks the carrier, for example *100#. The answer has no fixed format.
pub fn ussd(port: &mut (impl Port + ?Sized), code: &str) -> Result<String, String> {
    if !valid_code(code) {
        return Err("A carrier code looks like *100#.".into());
    }
    let failed = |e: io::Error| match e.kind() {
        io::ErrorKind::TimedOut => "The carrier did not answer.".into(),
        _ => format!("The carrier refused the code: {e}"),
    };
    let _ = query(port, "AT+CSCS=\"GSM\"", "");
    let early = lines(port, &format!("AT+CUSD=1,\"{code}\",15"), 15).map_err(failed)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut answer = String::new();
    let mut early = early.into_iter();
    loop {
        let line = match early.next() {
            Some(line) => line,
            None => read_line(port, deadline).map_err(failed)?,
        };
        if answer.is_empty() && !line.starts_with("+CUSD:") {
            continue;
        }
        if !answer.is_empty() {
            answer.push('\n');
        }
        answer += &line;
        if let Some(text) = parse_ussd(&answer) {
            // A menu would keep the session open and block the next code.
            let _ = query(port, "AT+CUSD=2", "");
            return text;
        }
    }
}

/// None until the closing quote arrives. Answers can have several lines.
fn parse_ussd(answer: &str) -> Option<Result<String, String>> {
    let fields = answer.strip_prefix("+CUSD:")?.trim();
    let Some((_, quoted)) = fields.split_once(",\"") else {
        return Some(Err("The carrier does not support this code.".into()));
    };
    let (text, coding) = quoted.rsplit_once('"')?;
    let coding = coding.trim_start_matches(',').trim().parse().unwrap_or(15);
    if !(coding == 72 || coding & 0xf0 == 0x10 || text.len() >= 8) {
        return Some(Ok(text.to_owned()));
    }
    // Some firmware prints 16-bit text as hex.
    let units = pdu::from_hex(text).filter(|bytes| {
        bytes.len() % 2 == 0 && (coding == 72 || bytes.first().is_some_and(|b| *b < 5))
    });
    Some(Ok(units.map_or(text.to_owned(), |bytes| {
        let units: Vec<_> = bytes
            .as_chunks()
            .0
            .iter()
            .map(|b| u16::from_be_bytes(*b))
            .collect();
        String::from_utf16_lossy(&units)
    })))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: f64,
    /// Kilometres per hour.
    pub speed: f64,
    pub time: String,
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.6}, {:.6}", self.latitude, self.longitude)
    }
}

pub fn gps_power(port: &mut (impl Port + ?Sized), on: bool) -> Result<(), String> {
    let failed = |e: io::Error| format!("GPS does not respond: {e}");
    // Switching it to the state it already has is an error.
    let now = query(port, "AT+CGPS?", "+CGPS:").map_err(failed)?;
    if now.starts_with('1') == on {
        return Ok(());
    }
    query(port, if on { "AT+CGPS=1" } else { "AT+CGPS=0" }, "")
        .map(drop)
        .map_err(failed)
}

/// None while it still looks for satellites.
pub fn gps_read(port: &mut (impl Port + ?Sized)) -> Result<Option<Position>, String> {
    query(port, "AT+CGPSINFO", "+CGPSINFO:")
        .map(|value| parse_position(&value))
        .map_err(|e| format!("GPS does not respond: {e}"))
}

fn parse_position(value: &str) -> Option<Position> {
    let field: Vec<_> = value.split(',').map(str::trim).collect();
    // ddmm.mmmm: the last two digits before the point are already minutes.
    let degrees = |value: &str, negative: bool| {
        let value: f64 = value.parse().ok()?;
        let degrees = (value / 100.).trunc();
        let result = degrees + (value - degrees * 100.) / 60.;
        Some(if negative { -result } else { result })
    };
    let (date, time) = (field.get(4)?, field.get(5)?);
    let pair = |text: &str, i: usize| text.get(i..i + 2).map(str::to_owned);
    Some(Position {
        latitude: degrees(field[0], field[1] == "S")?,
        longitude: degrees(field[2], field[3] == "W")?,
        altitude: field.get(6)?.parse().ok()?,
        speed: field.get(7)?.parse::<f64>().unwrap_or(0.) * 1.852,
        time: format!(
            "20{}-{}-{} {}:{}:{} UTC",
            pair(date, 4)?,
            pair(date, 2)?,
            pair(date, 0)?,
            pair(time, 0)?,
            pair(time, 2)?,
            pair(time, 4)?
        ),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallState {
    Incoming,
    Dialing,
    /// The other phone rings.
    Ringing,
    Active,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub number: String,
    pub state: CallState,
    /// Started from this side.
    pub outgoing: bool,
}

pub fn call(port: &mut (impl Port + ?Sized)) -> Result<Option<Call>, String> {
    let answer = lines(port, "AT+CLCC", 4).map_err(|e| e.to_string())?;
    let calls: Vec<_> = answer.iter().filter_map(|line| parse_call(line)).collect();
    // A second caller who waits must not hide the call that is going on.
    let ongoing = calls.iter().find(|call| call.state != CallState::Incoming);
    Ok(ongoing.or(calls.first()).cloned())
}

fn parse_call(line: &str) -> Option<Call> {
    let field: Vec<_> = line.strip_prefix("+CLCC:")?.split(',').collect();
    // Mode 0 is voice. Data connections can be on the same list.
    if field.get(3)?.trim() != "0" {
        return None;
    }
    let state = match field.get(2)?.trim() {
        "0" | "1" => CallState::Active,
        "2" => CallState::Dialing,
        "3" => CallState::Ringing,
        _ => CallState::Incoming,
    };
    let number = field.get(5).map_or("", |v| v.trim().trim_matches('"'));
    Some(Call {
        number: if number.is_empty() {
            "Unknown number"
        } else {
            number
        }
        .into(),
        state,
        outgoing: field.get(1)?.trim() == "0",
    })
}

pub fn dial(port: &mut (impl Port + ?Sized), number: &str) -> Result<(), String> {
    let number = clean_number(number);
    if !valid_number(&number) {
        return Err("Enter a phone number, for example +48123456789.".into());
    }
    // Without the semicolon the modem would start a data call.
    query(port, &format!("ATD{number};"), "")
        .map(drop)
        .map_err(|e| format!("The call did not start: {e}"))
}

pub fn answer(port: &mut (impl Port + ?Sized)) -> Result<(), String> {
    query(port, "ATA", "")
        .map(drop)
        .map_err(|e| format!("Could not answer: {e}"))
}

pub fn hang_up(port: &mut (impl Port + ?Sized)) -> Result<(), String> {
    query(port, "AT+CHUP", "")
        .map(drop)
        .map_err(|e| format!("Could not hang up: {e}"))
}

/// A keypad tone for voice menus.
pub fn tone(port: &mut (impl Port + ?Sized), key: char) -> Result<(), String> {
    if !matches!(key, '0'..='9' | '*' | '#') {
        return Err("Not a phone key.".into());
    }
    query(port, &format!("AT+VTS={key}"), "")
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Routes the call through USB as 16 kHz samples. The rate resets with the modem.
pub fn sound(port: &mut (impl Port + ?Sized), on: bool) -> Result<(), String> {
    if on {
        query(port, "AT+CPCMFRM=1", "").map_err(|e| e.to_string())?;
        let _ = query(port, "AT+CMUT=0", "");
    }
    query(port, if on { "AT+CPCMREG=1" } else { "AT+CPCMREG=0" }, "")
        .map(drop)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modem::tests::Fake;

    #[test]
    fn reads_messages_newest_first() {
        let mut port = Fake::new(
            b"OK\r\n+CMGL: 1,1,,29\r\n07911326040000F0040B911346610089F60000208062917314080CC8F71D14969741F977FD07\r\n\
              +CMGL: 4,0,,26\r\n07917283010010F5040BC87238880900F10000993092516195800AE8329BFD4697D9EC37\r\n\r\nOK\r\n",
        );
        let list = sms_list(&mut port).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(
            (list[0].text.as_str(), list[0].unread),
            ("hellohello", true)
        );
        assert_eq!((list[1].places.clone(), list[1].unread), (vec![1], false));
    }

    #[test]
    fn joins_pieces_in_order() {
        let part = |number, text: &str| pdu::Part {
            from: "+48".into(),
            date: "2026-12-23 19:00".into(),
            text: text.into(),
            split: Some((9, 2, number)),
        };
        let list = join(vec![
            (5, false, part(2, "world")),
            (6, true, part(1, "hello ")),
        ]);
        assert_eq!((list.len(), list[0].text.as_str()), (1, "hello world"));
        assert_eq!((list[0].places.clone(), list[0].unread), (vec![6, 5], true));
        let list = join(vec![(5, false, part(2, "world"))]);
        assert!(list[0].text.contains("missing"));
    }

    #[test]
    fn sends_a_message_after_the_prompt() {
        let mut port = Fake::new(b"OK\r\n\r\n> \r\n+CMGS: 5\r\n\r\nOK\r\n");
        sms_send(&mut port, "+48 123-456-789", "hello").unwrap();
        let sent = String::from_utf8(port.1).unwrap();
        assert!(sent.starts_with("AT+CMGF=0\rAT+CMGS="));
        assert!(sent.contains("0B918421436587F9") && sent.contains('\x1a'));
        let mut port = Fake::new(b"OK\r\n\r\n+CMS ERROR: 304\r\n");
        assert!(
            sms_send(&mut port, "123", "hello")
                .unwrap_err()
                .contains("304")
        );
        let mut port = Fake::new(b"");
        assert!(sms_send(&mut port, "12\";AT", "x").is_err());
        assert!(port.1.is_empty());
    }

    #[test]
    fn reads_carrier_answers() {
        let mut port = Fake::new(
            b"OK\r\n\r\nOK\r\n\r\n+CUSD: 0,\"Balance 12,50\r\nLeft \"7 GB\"\",15\r\nOK\r\n",
        );
        assert_eq!(
            ussd(&mut port, "*100#").unwrap(),
            "Balance 12,50\nLeft \"7 GB\""
        );
        let text = parse_ussd("+CUSD: 0,\"004B006F006E0074006F\",72").unwrap();
        assert_eq!(text.unwrap(), "Konto");
        assert_eq!(
            parse_ussd("+CUSD: 0,\"12345678\",15").unwrap().unwrap(),
            "12345678"
        );
        assert!(parse_ussd("+CUSD: 4").unwrap().is_err());
        assert!(ussd(&mut Fake::new(b""), "*1\"#").is_err());
    }

    #[test]
    fn reads_a_position() {
        let position =
            parse_position("5213.784000,N,02100.732000,W,231226,191230.0,113.2,10.0,").unwrap();
        assert_eq!(position.to_string(), "52.229733, -21.012200");
        assert_eq!(position.time, "2026-12-23 19:12:30 UTC");
        assert!((position.speed - 18.52).abs() < 0.001);
        assert_eq!(parse_position(",,,,,,,,"), None);
    }

    #[test]
    fn reads_calls() {
        let call = parse_call("+CLCC: 1,1,4,0,0,\"+48123456789\",145").unwrap();
        assert_eq!(
            (call.number.as_str(), call.state),
            ("+48123456789", CallState::Incoming)
        );
        assert_eq!(parse_call("+CLCC: 2,0,0,1,0,\"\",128"), None);
        let mut port = Fake::new(
            b"+CLCC: 1,1,5,0,0,\"+48111\",145\r\n+CLCC: 2,0,0,0,0,\"+48222\",145\r\nOK\r\n",
        );
        let current = super::call(&mut port).unwrap().unwrap();
        assert_eq!(current.state, CallState::Active);
        let mut port = Fake::new(b"OK\r\n");
        dial(&mut port, "+48 123 456 789").unwrap();
        assert_eq!(port.1, b"ATD+48123456789;\r");
        assert!(dial(&mut port, "*21*123#").is_err());
    }
}
