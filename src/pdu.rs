//! SMS in the binary PDU format. Text mode depends on modem character sets and
//! hides how long messages are split.

const BASIC: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞ\u{1b}ÆæßÉ !\"#¤%&'()*+,-./0123456789:;<=>?\
    ¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà";
const EXTENDED: [(u8, char); 10] = [
    (0x0a, '\u{c}'),
    (0x14, '^'),
    (0x28, '{'),
    (0x29, '}'),
    (0x2f, '\\'),
    (0x3c, '['),
    (0x3d, '~'),
    (0x3e, ']'),
    (0x40, '|'),
    (0x65, '€'),
];
const ESCAPE: u8 = 0x1b;

/// One received message, or a piece of a longer one.
#[derive(Debug, PartialEq, Eq)]
pub struct Part {
    pub from: String,
    pub date: String,
    pub text: String,
    /// Reference, number of parts, this part.
    pub split: Option<(u16, u8, u8)>,
}

/// None for anything that is not a received message.
pub fn decode(hex: &str) -> Option<Part> {
    let bytes = from_hex(hex)?;
    let mut rest = bytes.as_slice();
    let mut take = |count: usize| {
        let (head, tail) = rest.split_at_checked(count)?;
        rest = tail;
        Some(head)
    };
    let service_center = take(1)?[0];
    take(service_center.into())?;
    let first = take(1)?[0];
    if first & 3 != 0 {
        return None;
    }
    let [digits, kind] = *take(2)? else {
        return None;
    };
    let address = take(usize::from(digits).div_ceil(2))?;
    let from = if kind & 0x70 == 0x50 {
        septets_to_text(&unpack(address, usize::from(digits) * 4 / 7, 0))
    } else {
        let plus = if kind & 0x70 == 0x10 { "+" } else { "" };
        let number: String = address
            .iter()
            .flat_map(|b| [b & 15, b >> 4])
            .take(digits.into())
            .map(|n| char::from(b"0123456789*#abc?"[usize::from(n)]))
            .collect();
        format!("{plus}{number}")
    };
    let coding = take(2)?[1];
    let time: Vec<_> = take(7)?
        .iter()
        .map(|b| format!("{}{}", b & 15, b >> 4))
        .collect();
    let date = format!(
        "20{}-{}-{} {}:{}",
        time[0], time[1], time[2], time[3], time[4]
    );
    let length = usize::from(take(1)?[0]);
    let data = rest;

    let mut split = None;
    let mut header = 0;
    if first & 0x40 != 0 {
        header = usize::from(*data.first()?) + 1;
        let mut fields = data.get(1..header)?;
        while let [id, size, tail @ ..] = fields {
            let (value, tail) = tail.split_at_checked(usize::from(*size))?;
            split = match (id, value) {
                (0, [reference, total, part]) => Some((u16::from(*reference), *total, *part)),
                (8, [high, low, total, part]) => {
                    Some((u16::from_be_bytes([*high, *low]), *total, *part))
                }
                _ => split,
            };
            fields = tail;
        }
    }
    let ucs2 = coding & 0xf0 == 0xe0 || (coding & 0xc0 == 0 && coding & 0x0c == 8);
    let binary = (coding & 0xf0 == 0xf0 && coding & 4 != 0) || (coding & 0xcc == 4);
    let text = if ucs2 {
        let units = data
            .get(header..length.min(data.len()))?
            .as_chunks()
            .0
            .iter()
            .map(|b| u16::from_be_bytes(*b));
        char::decode_utf16(units)
            .map(|c| c.unwrap_or('\u{fffd}'))
            .collect()
    } else if binary {
        "(binary message)".into()
    } else {
        let skip = (header * 8).div_ceil(7);
        septets_to_text(&unpack(data, length.saturating_sub(skip), skip))
    };
    Some(Part {
        from,
        date,
        text,
        split,
    })
}

/// Reads packed 7-bit values, starting after `skip` of them.
fn unpack(bytes: &[u8], count: usize, skip: usize) -> Vec<u8> {
    (skip..skip + count)
        .map_while(|i| {
            let bit = i * 7;
            let low = u16::from(*bytes.get(bit / 8)?);
            let high = u16::from(bytes.get(bit / 8 + 1).copied().unwrap_or(0));
            Some(((low | high << 8) >> (bit % 8)) as u8 & 0x7f)
        })
        .collect()
}

fn pack(septets: &[u8], skip: usize) -> Vec<u8> {
    let mut bytes = vec![0; ((skip + septets.len()) * 7).div_ceil(8)];
    for (i, septet) in septets.iter().enumerate() {
        let bit = (skip + i) * 7;
        let value = u16::from(*septet) << (bit % 8);
        bytes[bit / 8] |= value as u8;
        if value > 0xff {
            bytes[bit / 8 + 1] |= (value >> 8) as u8;
        }
    }
    bytes
}

fn septets_to_text(septets: &[u8]) -> String {
    let mut text = String::new();
    let mut values = septets.iter();
    while let Some(&value) = values.next() {
        if value == ESCAPE {
            let next = values.next();
            text.extend(EXTENDED.iter().find(|(v, _)| Some(v) == next).map(|e| e.1));
        } else {
            text.extend(BASIC.chars().nth(value.into()));
        }
    }
    text
}

fn septets(c: char) -> Option<Vec<u8>> {
    if let Some((value, _)) = EXTENDED.iter().find(|(_, e)| *e == c) {
        return Some(vec![ESCAPE, *value]);
    }
    BASIC
        .chars()
        .position(|b| b == c && c != '\u{1b}')
        .map(|i| vec![i as u8])
}

/// Splits text without cutting a character in half.
fn chunks<T: Clone>(characters: &[Vec<T>], single: usize, part: usize) -> Vec<Vec<T>> {
    if characters.iter().map(Vec::len).sum::<usize>() <= single {
        return vec![characters.concat()];
    }
    let mut parts = vec![vec![]];
    for character in characters {
        if parts.last().map_or(0, Vec::len) + character.len() > part {
            parts.push(vec![]);
        }
        if let Some(last) = parts.last_mut() {
            last.extend_from_slice(character);
        }
    }
    parts
}

enum Body {
    Gsm(Vec<Vec<u8>>),
    Ucs2(Vec<Vec<u16>>),
}

fn body(text: &str) -> Body {
    match text.chars().map(septets).collect::<Option<Vec<_>>>() {
        Some(characters) => Body::Gsm(chunks(&characters, 160, 153)),
        None => {
            let characters: Vec<_> = text
                .chars()
                .map(|c| c.encode_utf16(&mut [0; 2]).to_vec())
                .collect();
            Body::Ucs2(chunks(&characters, 70, 67))
        }
    }
}

/// How many messages the carrier will charge for.
pub fn count(text: &str) -> usize {
    match body(text) {
        Body::Gsm(parts) => parts.len(),
        Body::Ucs2(parts) => parts.len(),
    }
}

/// The length for AT+CMGS and the PDU, one for every part.
pub fn encode(number: &str, text: &str, reference: u8) -> Vec<(usize, String)> {
    let digits: Vec<u8> = number
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|c| c - b'0')
        .collect();
    let kind = if number.starts_with('+') { 0x91 } else { 0x81 };
    let mut address = vec![digits.len() as u8, kind];
    address.extend(
        digits
            .chunks(2)
            .map(|pair| pair[0] | pair.get(1).unwrap_or(&15) << 4),
    );
    let total = count(text);
    let message = |index: usize, coding: u8, length: usize, data: Vec<u8>| {
        let split = total > 1;
        // The modem's own service center, then a submit valid for a day.
        let mut pdu = vec![0, 0x11 | if split { 0x40 } else { 0 }, 0];
        pdu.extend(&address);
        pdu.extend([0, coding, 0xa7, length as u8]);
        let mut data = data;
        if split {
            data[..6].copy_from_slice(&[5, 0, 3, reference, total as u8, index as u8 + 1]);
        }
        pdu.extend(data);
        let hex = pdu.iter().map(|b| format!("{b:02X}")).collect();
        (pdu.len() - 1, hex)
    };
    // Six header bytes take the room of seven 7-bit characters.
    let split = total > 1;
    match body(text) {
        Body::Gsm(parts) => {
            let skip = if split { 7 } else { 0 };
            let encode =
                |(i, part): (usize, &Vec<u8>)| message(i, 0, part.len() + skip, pack(part, skip));
            parts.iter().enumerate().map(encode).collect()
        }
        Body::Ucs2(parts) => {
            let encode = |(i, part): (usize, &Vec<u16>)| {
                let mut data = vec![0; if split { 6 } else { 0 }];
                data.extend(part.iter().flat_map(|unit| unit.to_be_bytes()));
                message(i, 8, data.len(), data)
            };
            parts.iter().enumerate().map(encode).collect()
        }
    }
}

pub fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || !hex.is_ascii() {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_published_examples() {
        let part =
            decode("07911326040000F0040B911346610089F60000208062917314080CC8F71D14969741F977FD07")
                .unwrap();
        assert_eq!(part.from, "+31641600986");
        assert_eq!(part.text, "How are you?");
        assert_eq!(part.date, "2002-08-26 19:37");
        let part =
            decode("07917283010010F5040BC87238880900F10000993092516195800AE8329BFD4697D9EC37")
                .unwrap();
        assert_eq!(
            (part.from.as_str(), part.text.as_str()),
            ("27838890001", "hellohello")
        );
    }

    /// Turns our own submit into the message the other phone receives.
    fn deliver(submit: &str) -> Part {
        let bytes = from_hex(submit).unwrap();
        let address = 3 + 2 + usize::from(bytes[3]).div_ceil(2);
        let mut hex = format!("00{:02X}", bytes[1] & 0x40);
        let add = |hex: &mut String, bytes: &[u8]| {
            for b in bytes {
                *hex += &format!("{b:02X}");
            }
        };
        add(&mut hex, &bytes[3..address + 2]);
        hex += "62213291210040";
        add(&mut hex, &bytes[address + 3..]);
        decode(&hex).unwrap()
    }

    #[test]
    fn long_and_polish_texts_survive() {
        for text in [
            "Zażółć gęślą jaźń 😀".to_owned(),
            "Price: 5€ [ok] {x}".to_owned(),
            "a€".repeat(120),
            "ąb😀".repeat(60),
            "x".repeat(160),
        ] {
            let sent = encode("+48123456789", &text, 7);
            assert_eq!(sent.len(), count(&text));
            let parts: Vec<_> = sent.iter().map(|(_, hex)| deliver(hex)).collect();
            assert_eq!(parts[0].from, "+48123456789");
            assert_eq!(
                parts.iter().map(|p| p.text.as_str()).collect::<String>(),
                text
            );
            for (i, part) in parts.iter().enumerate() {
                let split = (parts.len() > 1).then_some((7, parts.len() as u8, i as u8 + 1));
                assert_eq!(part.split, split);
            }
            for (length, hex) in sent {
                assert_eq!(hex.len(), (length + 1) * 2);
                assert!(length <= 164);
            }
        }
        assert_eq!((count(&"x".repeat(161)), count(&"ą".repeat(71))), (2, 2));
    }

    #[test]
    fn broken_messages_do_not_crash() {
        let good = "07911326040000F0440B911346610089F60000208062917314080CC8F71D14969741F977FD07";
        for end in 0..good.len() {
            let _ = decode(&good[..end]);
        }
        assert_eq!(decode("zz"), None);
        assert_eq!(BASIC.chars().count(), 128);
    }
}
