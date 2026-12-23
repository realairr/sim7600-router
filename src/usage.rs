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
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("Could not read the data usage: {e}")),
        }
    }

    fn parse(text: &str) -> Self {
        let line = |line: &str| {
            let mut fields = line.split(',');
            let mut date = fields.next()?.splitn(3, '-');
            let date = (
                date.next()?.parse().ok()?,
                date.next()?.parse().ok().filter(|m| (1..=12).contains(m))?,
                date.next()?.parse().ok()?,
            );
            let mut bytes = || fields.next()?.trim().parse().ok();
            Some((date, (bytes()?, bytes()?)))
        };
        Self {
            days: text.lines().filter_map(line).collect(),
        }
    }

    fn text(&self) -> String {
        let mut text = String::from("date,download,upload\n");
        for ((y, m, d), (down, up)) in &self.days {
            text += &format!("{y:04}-{m:02}-{d:02},{down},{up}\n");
        }
        text
    }

    /// A crash while writing must not lose the month, so replace the file at once.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let new = dir.join("usage.new");
        fs::create_dir_all(dir)
            .and_then(|()| fs::write(&new, self.text()))
            .and_then(|()| fs::rename(&new, dir.join(FILE)))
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
        let mut date = today;
        let mut totals: Vec<_> = (0..count)
            .map(|_| {
                let total = self.days.get(&date).map_or(0, |(d, u)| d + u);
                date = day_before(date);
                total
            })
            .collect();
        totals.reverse();
        totals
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

fn day_before((year, month, day): Date) -> Date {
    if day > 1 {
        return (year, month, day - 1);
    }
    let (year, month) = month_before(year, month);
    (year, month, days_in(year, month))
}

/// First day of the current plan period. Day 31 means the last day of a shorter month.
pub fn period_start((year, month, day): Date, reset_day: u8) -> Date {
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
    assert_eq!(period_start((2026, 12, 23), 5), (2026, 12, 5));
    assert_eq!(period_start((2026, 12, 4), 5), (2026, 11, 5));
    assert_eq!(period_start((2027, 1, 4), 5), (2026, 12, 5));
    assert_eq!(period_start((2027, 2, 28), 31), (2027, 2, 28));
    assert_eq!(period_start((2027, 3, 1), 31), (2027, 2, 28));
    let mut usage = Usage::default();
    usage.add((2026, 11, 30), 5, 5);
    usage.add((2026, 12, 1), 1, 2);
    usage.add((2026, 12, 1), 1, 0);
    assert_eq!(usage.since((2026, 12, 1)), 4);
    assert_eq!(usage.last((2026, 12, 2), 3), [10, 4, 0]);
    assert_eq!(Usage::parse(&usage.text()).days, usage.days);
}

#[test]
fn knows_the_date() {
    let (year, month, day) = today();
    assert!(year >= 2026 && (1..=12).contains(&month) && (1..=31).contains(&day));
}
