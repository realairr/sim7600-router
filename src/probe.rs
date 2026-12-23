use crate::Link;
use socket2::{Domain, Protocol, Socket, Type};
use std::{io, net::SocketAddr, time::Duration};

/// Cloudflare and Google. One answer is enough.
const TARGETS: [([u8; 4], u16); 2] = [([1, 1, 1, 1], 443), ([8, 8, 8, 8], 443)];

/// Tests the internet through one interface, whatever the default route says.
/// Without the binding a check of the dead primary would succeed over LTE.
/// An error means the test itself could not run, which is not an outage.
pub fn reachable(link: &Link) -> Result<bool, String> {
    for target in TARGETS {
        if connect(link, target.into())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn connect(link: &Link, target: SocketAddr) -> Result<bool, String> {
    let open = || -> io::Result<Socket> {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        bind(&socket, link)?;
        Ok(socket)
    };
    let socket = match open() {
        Ok(socket) => socket,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            return Err(format!("Cannot test {}: {e}", link.name));
        }
        // The adapter is gone.
        Err(_) => return Ok(false),
    };
    Ok(socket
        .connect_timeout(&target.into(), Duration::from_secs(2))
        .is_ok())
}

#[cfg(target_os = "linux")]
fn bind(socket: &Socket, link: &Link) -> io::Result<()> {
    socket.bind_device(Some(link.name.as_bytes()))
}

#[cfg(target_os = "macos")]
fn bind(socket: &Socket, link: &Link) -> io::Result<()> {
    socket.bind_device_by_index_v4(std::num::NonZeroU32::new(link.index))
}

#[cfg(windows)]
fn bind(socket: &Socket, link: &Link) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{IP_UNICAST_IF, IPPROTO_IP, SOCKET, setsockopt};
    // IPv4 takes the index in network byte order.
    let index = link.index.to_be_bytes();
    let result = unsafe {
        setsockopt(
            SOCKET(socket.as_raw_socket() as usize),
            IPPROTO_IP.0,
            IP_UNICAST_IF,
            Some(&index),
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[test]
fn a_missing_adapter_is_an_outage() {
    let link = Link {
        name: "gone0".into(),
        index: 999_999,
    };
    assert_ne!(reachable(&link), Ok(true));
}
