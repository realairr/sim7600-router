//! Mobile data per day, kept in a small CSV file.
use std::{collections::BTreeMap, fs, io, path::Path};

/// Year, month, day. Tuples already sort by date.
pub type Date = (i32, u8, u8);

#[derive(Default)]
pub struct Usage {
    /// Download and upload in bytes.
    days: BTreeMap<Date, (u64, u64)>,
}

const FILE: &str = "usage.csv";

impl Usage {
    pub fn load(dir: &Path) -> Result<Self, String> {
        match fs::read_to_string(dir.join(FILE)) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                crate::config::check_folder(dir).map(|()| Self::default())
            }
            Err(e) => Err(format!("Could not read the data usage: {e}")),
        }
    }

    fn parse(text: &str) -> Self {
        let line = |line: &str| {
            let mut fields = line.split(',');
            let date = parse_date(fields.next()?)?;
            let mut bytes = || fields.next()?.trim().parse().ok();
            Some((date, (bytes()?, bytes()?)))
        };
        Self {
            days: text.lines().filter_map(line).collect(),
        }
    }

    fn text(&self) -> String {
        let mut text = String::from("date,download,upload\n");
        for (date, (down, up)) in &self.days {
            text += &format!("{},{down},{up}\n", show_date(*date));
        }
        text
    }

    /// A crash while writing must not lose the month, so replace the file at once.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::config::check_folder(dir)?;
        fs::create_dir_all(dir)
            .and_then(|()| crate::config::replace(&dir.join(FILE), self.text().as_bytes()))
            .map_err(|e| format!("Could not save the data usage: {e}"))
    }

    pub fn add(&mut self, date: Date, down: u64, up: u64) {
        let day = self.days.entry(date).or_default();
        day.0 += down;
        day.1 += up;
    }

    pub fn since(&self, date: Date) -> u64 {
        self.days.range(date..).map(|(_, (d, u))| d + u).sum()
    }

    /// Totals of the last days, oldest first.
    pub fn last(&self, today: Date, count: usize) -> Vec<u64> {
        let today = number(today);
        (0..count as i64)
            .rev()
            .map(|ago| self.days.get(&date(today - ago)).map_or(0, |(d, u)| d + u))
            .collect()
    }
}

fn days_in(year: i32, month: u8) -> u8 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

fn month_before(year: i32, month: u8) -> (i32, u8) {
    if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

pub fn parse_date(text: &str) -> Option<Date> {
    let mut part = text.trim().splitn(3, '-');
    let year = part
        .next()?
        .parse()
        .ok()
        .filter(|y| (2000..=9999).contains(y))?;
    let month = part.next()?.parse().ok().filter(|m| (1..=12).contains(m))?;
    let day = part.next()?.parse().ok()?;
    (1..=days_in(year, month))
        .contains(&day)
        .then_some((year, month, day))
}

pub fn show_date((year, month, day): Date) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// Days since an arbitrary start, so dates can be subtracted. Years begin in
/// March here, which puts the leap day at the end.
fn number((year, month, day): Date) -> i64 {
    let (year, month) = if month > 2 {
        (i64::from(year), i64::from(month) - 3)
    } else {
        (i64::from(year) - 1, i64::from(month) + 9)
    };
    year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + i64::from(day) - 1
}

fn date(number: i64) -> Date {
    // The estimate is at most a year too early.
    let mut year = (number * 400 / 146_097) as i32 - 1;
    while number >= self::number((year + 1, 1, 1)) {
        year += 1;
    }
    let mut left = number - self::number((year, 1, 1));
    let mut month = 1;
    while left >= i64::from(days_in(year, month)) {
        left -= i64::from(days_in(year, month));
        month += 1;
    }
    (year, month, left as u8 + 1)
}

/// Accepts a decimal comma, because carriers write it that way.
pub fn parse_gb(text: &str) -> Option<u64> {
    let gb: f64 = text.trim().replace(',', ".").parse().ok()?;
    (0. ..=100_000.).contains(&gb).then_some((gb * 1e9) as u64)
}

/// When the carrier starts counting again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Day of the month. Day 31 means the last day of a shorter month.
    Monthly(u8),
    /// Length in days and the start of any one period, usual for prepaid.
    Days(u16, Date),
}

impl Plan {
    /// First day of the current period.
    pub fn start(self, today: Date) -> Date {
        match self {
            Self::Monthly(day) => month_start(today, day),
            Self::Days(length, first) => {
                let length = i64::from(length.max(1));
                let today = number(today);
                date(today - (today - number(first)).rem_euclid(length))
            }
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().split_once(' ') {
            None => text
                .trim()
                .parse()
                .ok()
                .filter(|day| (1..=31).contains(day))
                .map(Self::Monthly),
            Some((length, first)) => Some(Self::Days(
                length.parse().ok().filter(|n| (1..=366).contains(n))?,
                parse_date(first)?,
            )),
        }
    }
}

impl std::fmt::Display for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Monthly(day) => write!(f, "{day}"),
            Self::Days(length, first) => write!(f, "{length} {}", show_date(*first)),
        }
    }
}

fn month_start((year, month, day): Date, reset_day: u8) -> Date {
    let reset = reset_day.min(days_in(year, month));
    if day >= reset {
        return (year, month, reset);
    }
    let (year, month) = month_before(year, month);
    (year, month, reset_day.min(days_in(year, month)))
}

#[cfg(windows)]
pub fn today() -> Date {
    let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (now.wYear.into(), now.wMonth as u8, now.wDay as u8)
}

#[cfg(unix)]
pub fn today() -> Date {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut local = std::mem::zeroed();
        libc::localtime_r(&now, &mut local);
        (
            local.tm_year + 1900,
            local.tm_mon as u8 + 1,
            local.tm_mday as u8,
        )
    }
}

#[test]
fn counts_from_the_reset_day() {
    assert_eq!(month_start((2026, 12, 23), 5), (2026, 12, 5));
    assert_eq!(month_start((2026, 12, 4), 5), (2026, 11, 5));
    assert_eq!(month_start((2027, 1, 4), 5), (2026, 12, 5));
    assert_eq!(month_start((2027, 2, 28), 31), (2027, 2, 28));
    assert_eq!(month_start((2027, 3, 1), 31), (2027, 2, 28));
    let mut usage = Usage::default();
    usage.add((2026, 11, 30), 5, 5);
    usage.add((2026, 12, 1), 1, 2);
    usage.add((2026, 12, 1), 1, 0);
    assert_eq!(usage.since((2026, 12, 1)), 4);
    assert_eq!(usage.last((2026, 12, 2), 3), [10, 4, 0]);
    assert_eq!(Usage::parse(&usage.text()).days, usage.days);
}

#[test]
fn reads_gigabytes() {
    assert_eq!(parse_gb(" 12,5 "), Some(12_500_000_000));
    assert_eq!(parse_gb("-1"), None);
    assert_eq!(parse_gb("nan"), None);
}

#[test]
fn knows_the_date() {
    let (year, month, day) = today();
    assert!(year >= 2026 && (1..=12).contains(&month) && (1..=31).contains(&day));
}

#[test]
fn prepaid_periods_repeat() {
    for (text, today, start) in [
        ("30 2026-12-05", (2026, 12, 23), (2026, 12, 5)),
        ("30 2026-12-05", (2027, 1, 4), (2027, 1, 4)),
        ("30 2026-12-05", (2026, 12, 4), (2026, 11, 5)),
        ("5", (2026, 12, 23), (2026, 12, 5)),
    ] {
        let plan = Plan::parse(text).unwrap();
        assert_eq!(plan.start(today), start);
        assert_eq!(plan.to_string(), text);
    }
    for bad in ["0", "32", "x", "30 2026-02-30", "0 2026-01-01"] {
        assert_eq!(Plan::parse(bad), None);
    }
    let new_year = number((2024, 1, 1));
    assert_eq!(date(new_year - 1), (2023, 12, 31));
    assert_eq!(date(new_year), (2024, 1, 1));
    for day in number((2000, 1, 1))..number((2101, 1, 1)) {
        assert_eq!(number(date(day)), day);
    }
}

#[test]
fn a_missing_folder_is_not_an_empty_history() {
    let base = std::env::temp_dir().join(format!("sim7600-gone-{}", std::process::id()));
    assert!(Usage::load(&base).is_err());
    assert!(Usage::default().save(&base).is_err() && !base.exists());
    fs::create_dir_all(&base).unwrap();
    assert!(Usage::load(&base).is_ok());
    fs::remove_dir_all(base).unwrap();
}
