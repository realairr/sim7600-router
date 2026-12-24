use crate::{
    modem,
    usage::{Date, Plan, parse_date, show_date},
};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub apn: String,
    pub failover: bool,
    pub ssid: String,
    /// Monthly limit in GB. Zero means none.
    pub limit: u32,
    pub plan: Plan,
    /// Bytes used outside this program, for the period that starts on the date.
    pub correction: Option<(Date, i64)>,
    /// Code that asks the carrier for the balance.
    pub code: String,
    /// Use the network card mode while the program runs.
    pub auto_usb: bool,
    /// The USB mode to return to. It survives a crash.
    pub restore_usb: Option<u16>,
    /// Closing the window keeps the program in the tray.
    pub tray: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            apn: String::new(),
            failover: true,
            ssid: "SIM7600".into(),
            limit: 0,
            plan: Plan::Monthly(1),
            correction: None,
            code: "*100#".into(),
            auto_usb: true,
            restore_usb: None,
            tray: true,
        }
    }
}

/// Fixed place for the lock and the pointer to a folder chosen in Settings.
pub fn root() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SIM7600_ROUTER_DIR") {
        return Some(dir.into());
    }
    // A server has no Documents folder.
    dirs::document_dir()
        .or_else(dirs::config_dir)
        .map(|dir| dir.join("sim7600-router"))
}

/// Where the settings and data usage live.
pub fn dir() -> Option<PathBuf> {
    let root = root()?;
    match fs::read_to_string(root.join("folder")) {
        Ok(path) if Path::new(path.trim()).is_absolute() => Some(path.trim().into()),
        _ => Some(root),
    }
}

/// A chosen folder can be on a drive that is not connected. Starting from zero
/// there would later replace the real settings and data usage.
pub(crate) fn check_folder(dir: &Path) -> Result<(), String> {
    if dir.exists() || root().is_some_and(|root| root == dir) {
        return Ok(());
    }
    Err(format!(
        "The data folder {} is missing. Connect its drive and start the program again.",
        dir.display()
    ))
}

/// Replaces a file without writing through whatever is already there. The
/// program runs as administrator on Windows, while other programs of this user
/// can put links in its data folder.
pub(crate) fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    let mut new = path.as_os_str().to_owned();
    new.push(format!(".{}-{stamp}.new", std::process::id()));
    let written = fs::File::create_new(&new)?.write_all(data);
    written
        .and_then(|()| fs::rename(&new, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&new);
        })
}

/// A second copy asks the running one to open its window.
pub fn request_show() {
    if let Some(root) = root() {
        let _ = replace(&root.join("show"), b"");
    }
}

/// When a second copy last asked. The file stays: deleting it as administrator
/// could be redirected to another file.
pub fn show_requested() -> Option<SystemTime> {
    fs::metadata(root()?.join("show")).ok()?.modified().ok()
}

const FILES: [&str; 2] = ["config", "usage.csv"];

/// Moves the data. The old files go away only after every copy succeeded.
pub fn move_to(new: &Path) -> Result<(), String> {
    let (root, old) = root().zip(dir()).ok_or("No home directory.")?;
    move_files(&root, &old, new)
}

fn move_files(root: &Path, old: &Path, new: &Path) -> Result<(), String> {
    let text = |e: io::Error| format!("Could not use this folder: {e}");
    if new == old {
        return Ok(());
    }
    let path = new
        .to_str()
        .filter(|_| new.is_absolute())
        .ok_or("Choose a folder with a plain full path.")?;
    if FILES.iter().any(|file| new.join(file).exists()) {
        return Err("This folder already has SIM7600 Router data in it.".into());
    }
    fs::create_dir_all(new).map_err(text)?;
    fs::create_dir_all(root).map_err(text)?;
    for file in FILES.iter().filter(|file| old.join(file).exists()) {
        fs::read(old.join(file))
            .and_then(|data| replace(&new.join(file), &data))
            .map_err(text)?;
    }
    replace(&root.join("folder"), path.as_bytes()).map_err(text)?;
    for file in FILES {
        let _ = fs::remove_file(old.join(file));
    }
    Ok(())
}

/// False on the first run. A folder on a missing drive is not a first run.
pub fn exists() -> bool {
    dir().is_some_and(|dir| dir.join("config").exists() || check_folder(&dir).is_err())
}

fn on(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

impl Config {
    pub fn load() -> Self {
        dir()
            .and_then(|dir| fs::read_to_string(dir.join("config")).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let mut config = Self::default();
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "apn" if valid_apn(value) => config.apn = value.into(),
                "failover" => config.failover = value != "off",
                "ssid" => config.ssid = value.into(),
                "limit_gb" => config.limit = value.parse().unwrap_or(0),
                "plan" => config.plan = Plan::parse(value).unwrap_or(config.plan),
                "correction" => {
                    config.correction = value
                        .split_once(' ')
                        .and_then(|(date, bytes)| Some((parse_date(date)?, bytes.parse().ok()?)));
                }
                "code" if crate::phone::valid_code(value) => config.code = value.into(),
                "auto_usb" => config.auto_usb = value != "off",
                "restore_usb" => {
                    config.restore_usb = u16::from_str_radix(value, 16)
                        .ok()
                        .filter(|mode| matches!(*mode, modem::QMI | modem::RNDIS | modem::ECM));
                }
                "tray" => config.tray = value != "off",
                _ => {}
            }
        }
        config
    }

    fn text(&self) -> String {
        format!(
            "apn={}\nfailover={}\nssid={}\nlimit_gb={}\nplan={}\ncorrection={}\ncode={}\nauto_usb={}\nrestore_usb={}\ntray={}\n",
            self.apn,
            on(self.failover),
            self.ssid,
            self.limit,
            self.plan,
            self.correction
                .map_or(String::new(), |(date, bytes)| format!(
                    "{} {bytes}",
                    show_date(date)
                )),
            self.code,
            on(self.auto_usb),
            self.restore_usb
                .map_or(String::new(), |mode| format!("{mode:x}")),
            on(self.tray),
        )
    }

    pub fn save(&self) -> Result<(), String> {
        let write = || -> io::Result<()> {
            let dir = dir().ok_or_else(|| io::Error::other("no home directory"))?;
            check_folder(&dir).map_err(io::Error::other)?;
            fs::create_dir_all(&dir)?;
            replace(&dir.join("config"), self.text().as_bytes())
        };
        write().map_err(|e| format!("Could not save settings: {e}"))
    }
}

impl Config {
    /// Bytes used in the current plan period.
    pub fn used(&self, usage: &crate::usage::Usage, today: Date) -> u64 {
        let start = self.plan.start(today);
        let correction = self
            .correction
            .filter(|(date, _)| *date == start)
            .map_or(0, |(_, bytes)| bytes);
        usage.since(start).saturating_add_signed(correction)
    }

    /// Makes the total match what the carrier says. It lasts until the plan renews.
    pub fn set_used(&mut self, usage: &crate::usage::Usage, today: Date, bytes: u64) {
        let start = self.plan.start(today);
        self.correction = Some((start, bytes as i64 - usage.since(start) as i64));
    }
}

/// An empty APN means the carrier default.
pub fn valid_apn(apn: &str) -> bool {
    apn.len() <= 100
        && apn
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
}

pub fn check_hotspot(ssid: &str, password: &str) -> Result<(), String> {
    if ssid.is_empty() || ssid.len() > 32 || ssid.chars().any(char::is_control) {
        return Err("The hotspot name needs 1 to 32 characters.".into());
    }
    if !(8..=63).contains(&password.len()) || !password.bytes().all(|c| matches!(c, 32..=126)) {
        return Err("The hotspot password needs 8 to 63 plain characters.".into());
    }
    Ok(())
}

#[test]
fn settings_round_trip_and_ignore_a_bad_apn() {
    let config = Config {
        apn: "internet".into(),
        failover: false,
        ssid: "a=b c".into(),
        limit: 50,
        plan: Plan::Days(30, (2026, 12, 5)),
        correction: Some(((2026, 12, 5), -7)),
        code: "*101#".into(),
        auto_usb: false,
        restore_usb: Some(modem::QMI),
        tray: false,
    };
    assert_eq!(Config::parse(&config.text()), config);
    assert_eq!(
        Config::parse("apn=x\";AT\nnonsense\nrestore_usb=1234\nplan=0\ncode=x"),
        Config::default()
    );
}

#[test]
fn hotspot_limits() {
    assert!(check_hotspot("Home", "12345678").is_ok());
    assert!(check_hotspot("", "12345678").is_err());
    assert!(check_hotspot("Home", "1234567").is_err());
    assert!(check_hotspot("Home", "1234567\n8").is_err());
}

#[test]
fn replacing_a_file_leaves_its_link_target_alone() {
    let base = std::env::temp_dir().join(format!("sim7600-link-{}", std::process::id()));
    fs::create_dir_all(&base).unwrap();
    let (other, file) = (base.join("other"), base.join("config"));
    fs::write(&other, "keep").unwrap();
    fs::hard_link(&other, &file).unwrap();
    replace(&file, b"new").unwrap();
    assert_eq!(fs::read_to_string(&other).unwrap(), "keep");
    assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    assert_eq!(fs::read_dir(&base).unwrap().count(), 2);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn moves_the_data_and_never_overwrites() {
    let base = std::env::temp_dir().join(format!("sim7600-move-{}", std::process::id()));
    let (old, new) = (base.join("old"), base.join("new"));
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("usage.csv"), "first").unwrap();
    move_files(&old, &old, &new).unwrap();
    assert_eq!(fs::read_to_string(new.join("usage.csv")).unwrap(), "first");
    assert!(!old.join("usage.csv").exists());
    assert_eq!(
        fs::read_to_string(old.join("folder")).unwrap(),
        new.to_str().unwrap()
    );
    fs::write(old.join("usage.csv"), "second").unwrap();
    assert!(move_files(&old, &old, &new).is_err());
    assert_eq!(fs::read_to_string(new.join("usage.csv")).unwrap(), "first");
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_correction_ends_with_its_period() {
    let mut usage = crate::usage::Usage::default();
    let mut config = Config::default();
    usage.add((2026, 12, 3), 100, 0);
    config.set_used(&usage, (2026, 12, 10), 40);
    assert_eq!(config.used(&usage, (2026, 12, 10)), 40);
    usage.add((2026, 12, 11), 5, 0);
    assert_eq!(config.used(&usage, (2026, 12, 11)), 45);
    usage.add((2027, 1, 1), 9, 0);
    assert_eq!(config.used(&usage, (2027, 1, 1)), 9);
}
