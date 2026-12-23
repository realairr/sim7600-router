#[cfg(feature = "calls")]
pub mod audio;
pub mod config;
pub mod engine;
pub mod failover;
pub mod modem;
pub mod monitor;
pub mod pdu;
pub mod phone;
pub mod probe;
pub mod usage;

#[cfg_attr(target_os = "linux", path = "linux.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(windows, path = "windows.rs")]
pub mod os;

/// A network interface that currently has an IPv4 default route.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub name: String,
    pub index: u32,
}

/// The modem's network interface. It never counts as the primary connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lte {
    pub link: Link,
    /// The interface is enabled, so it can carry traffic.
    pub up: bool,
    /// It has a default route, so the modem handed out an address.
    pub ready: bool,
    pub received: u64,
    pub sent: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Links {
    pub primary: Option<Link>,
    pub lte: Option<Lte>,
}
