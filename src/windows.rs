//! The modem's adapter gets the lowest metric and stays disabled until it is
//! needed. Enabling it is then enough to move the traffic and DNS.
use crate::{Link, Links, Lte, modem};
use std::{os::windows::ffi::OsStrExt, path::PathBuf, thread::sleep, time::Duration};
use windows::{
    Networking::{
        Connectivity::{ConnectionProfile, NetworkInformation},
        NetworkOperators::{
            NetworkOperatorTetheringManager as Tethering, TetheringOperationStatus,
            TetheringOperationalState,
        },
    },
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_Disable_DevNode, CM_Enable_DevNode, CM_GETIDLIST_FILTER_ENUMERATOR,
            CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_Status, CM_Get_Device_ID_ListW,
            CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CM_PROB_DISABLED, CR_ACCESS_DENIED,
            CR_SUCCESS, DI_ENUMSINGLEINF, DI_FLAGSEX_ALLOWEXCLUDEDDRVS, DIIDFLAG_NOFINISHINSTALLUI,
            DiInstallDevice, HDEVINFO, SP_DEVINFO_DATA, SP_DEVINSTALL_PARAMS_W,
            SP_DRVINFO_DATA_V2_W, SPDIT_CLASSDRIVER, SetupDiBuildDriverInfoList,
            SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList, SetupDiEnumDriverInfoW,
            SetupDiGetDeviceInstallParamsW, SetupDiOpenDeviceInfoW, SetupDiSetDeviceInstallParamsW,
        },
        Foundation::E_FAIL,
        NetworkManagement::{
            IpHelper::{
                FreeMibTable, GetIfEntry2, GetIfTable2, GetIpForwardTable2, GetIpInterfaceEntry,
                MIB_IF_ROW2, MIB_IPINTERFACE_ROW, SetIpInterfaceEntry,
            },
            Ndis::IfOperStatusUp,
        },
        Networking::WinSock::{ADDRESS_FAMILY, AF_INET, AF_INET6},
        System::Com::CoTaskMemFree,
        UI::Shell::{
            FOLDERID_Windows, IsUserAnAdmin, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW,
        },
        UI::WindowsAndMessaging::SW_SHOWNORMAL,
    },
    core::{GUID, HSTRING, PCWSTR, w},
};

const ADAPTERS: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}";
const CARD: PCWSTR = w!(r"USB\VID_1E0E&PID_9011&MI_00");
const ADMIN: &str = "Changing the network needs an administrator. Run it as administrator.";

struct Adapter {
    node: u32,
    guid: GUID,
    disabled: bool,
}

/// The modem's adapter by USB ID. The registry also remembers unplugged ones.
fn adapter() -> Option<Adapter> {
    let class = windows_registry::LOCAL_MACHINE.open(ADAPTERS).ok()?;
    class.keys().ok()?.find_map(|name| {
        let key = class.open(name).ok()?;
        let id = key.get_string("DeviceInstanceID").ok()?;
        if !id.to_uppercase().starts_with(r"USB\VID_1E0E") {
            return None;
        }
        let guid = key.get_string("NetCfgInstanceId").ok()?;
        let guid = GUID::try_from(guid.trim_matches(['{', '}'])).ok()?;
        let mut node = 0;
        let (mut status, mut problem) = Default::default();
        unsafe {
            if CM_Locate_DevNodeW(&mut node, &HSTRING::from(id), CM_LOCATE_DEVNODE_NORMAL)
                != CR_SUCCESS
                || CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) != CR_SUCCESS
            {
                return None;
            }
        }
        Some(Adapter {
            node,
            guid,
            disabled: problem == CM_PROB_DISABLED,
        })
    })
}

/// Asks Windows, because a program without administrator rights can change the
/// environment variables that name the same folders.
pub fn known_folder(id: &GUID) -> Result<PathBuf, String> {
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).map_err(|e| e.message())?;
        let path = text.to_string().map_err(|e| e.to_string());
        CoTaskMemFree(Some(text.0.cast()));
        path.map(PathBuf::from)
    }
}

/// The first connected device that matches, as Windows names it.
fn present_id(filter: PCWSTR) -> Option<Vec<u16>> {
    let mut ids = vec![0; 8192];
    let flags = CM_GETIDLIST_FILTER_PRESENT | CM_GETIDLIST_FILTER_ENUMERATOR;
    let result = unsafe { CM_Get_Device_ID_ListW(filter, &mut ids, flags) };
    (result == CR_SUCCESS && ids[0] != 0).then_some(ids)
}

/// Windows has a driver for RNDIS network cards, but the modem does not say that
/// it is one. This picks that driver, like choosing it by hand in Device Manager.
pub fn install_adapter() -> Result<(), String> {
    if modem::usb_mode() != Some(modem::RNDIS) || adapter().is_some() {
        return Ok(());
    }
    if !is_admin() {
        return Err(ADMIN.into());
    }
    // The card appears a moment after the modem itself.
    let id = (0..40)
        .find_map(|_| {
            let id = present_id(CARD);
            if id.is_none() {
                sleep(Duration::from_millis(250));
            }
            id
        })
        .ok_or("Windows does not see the modem's network card. Plug the modem in again.")?;
    with_rndis_driver(&id, |set, device, driver| unsafe {
        DiInstallDevice(
            None,
            set,
            device,
            Some(driver),
            DIIDFLAG_NOFINISHINSTALLUI,
            None,
        )
    })
    .map_err(|e| format!("Windows did not install the 4G adapter: {}", e.message()))?;
    // It starts connected and would compete with the primary connection.
    for _ in 0..40 {
        if adapter().is_some() {
            return lte_down();
        }
        sleep(Duration::from_millis(250));
    }
    Err("The 4G adapter did not start.".into())
}

/// An empty ID would open the root device of the whole computer.
fn with_rndis_driver(
    id: &[u16],
    action: impl FnOnce(HDEVINFO, &SP_DEVINFO_DATA, &SP_DRVINFO_DATA_V2_W) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    let inf = known_folder(&FOLDERID_Windows)
        .map_err(|e| windows::core::Error::new(E_FAIL, e))?
        .join(r"INF\rndiscmp.inf");
    unsafe {
        let set = SetupDiCreateDeviceInfoList(None, None)?;
        let find = || {
            let mut device = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            SetupDiOpenDeviceInfoW(set, PCWSTR(id.as_ptr()), None, 0, Some(&mut device))?;
            let mut params = SP_DEVINSTALL_PARAMS_W {
                cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
                ..Default::default()
            };
            SetupDiGetDeviceInstallParamsW(set, Some(&device), &mut params)?;
            params.Flags |= DI_ENUMSINGLEINF;
            params.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
            for (to, from) in params
                .DriverPath
                .iter_mut()
                .zip(inf.as_os_str().encode_wide())
            {
                *to = from;
            }
            SetupDiSetDeviceInstallParamsW(set, Some(&device), &params)?;
            SetupDiBuildDriverInfoList(set, Some(&mut device), SPDIT_CLASSDRIVER)?;
            let mut driver = SP_DRVINFO_DATA_V2_W {
                cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
                ..Default::default()
            };
            SetupDiEnumDriverInfoW(set, Some(&device), SPDIT_CLASSDRIVER, 0, &mut driver)?;
            Ok((device, driver))
        };
        let result = find().and_then(|(device, driver)| action(set, &device, &driver));
        let _ = SetupDiDestroyDeviceInfoList(set);
        result
    }
}

fn interface(guid: GUID) -> Option<MIB_IF_ROW2> {
    unsafe {
        let mut table = std::ptr::null_mut();
        GetIfTable2(&mut table).ok().ok()?;
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let row = rows.iter().find(|row| row.InterfaceGuid == guid).copied();
        FreeMibTable(table.cast());
        row
    }
}

/// Default routes as (interface index, total metric).
fn default_routes() -> Result<Vec<(u32, u32)>, String> {
    unsafe {
        let mut table = std::ptr::null_mut();
        GetIpForwardTable2(AF_INET, &mut table)
            .ok()
            .map_err(|e| format!("Cannot read routes: {}", e.message()))?;
        let rows =
            std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let routes = rows
            .iter()
            .filter(|row| row.DestinationPrefix.PrefixLength == 0)
            .map(|row| {
                let mut entry = MIB_IPINTERFACE_ROW {
                    Family: AF_INET,
                    InterfaceIndex: row.InterfaceIndex,
                    ..Default::default()
                };
                let metric = GetIpInterfaceEntry(&mut entry)
                    .ok()
                    .map_or(u32::MAX, |_| entry.Metric);
                (row.InterfaceIndex, metric.saturating_add(row.Metric))
            })
            .collect();
        FreeMibTable(table.cast());
        Ok(routes)
    }
}

pub fn links() -> Result<Links, String> {
    let routes = default_routes()?;
    let modem = adapter();
    let guid = modem.as_ref().map(|adapter| adapter.guid);
    let primary = routes
        .iter()
        .filter_map(|&(index, metric)| {
            let mut row = MIB_IF_ROW2 {
                InterfaceIndex: index,
                ..Default::default()
            };
            unsafe { GetIfEntry2(&mut row) }.ok().ok()?;
            // Ethernet is 6 and Wi-Fi is 71. A VPN would reconnect over LTE and
            // look like a recovered line.
            (matches!(row.Type, 6 | 71)
                && row.OperStatus == IfOperStatusUp
                && Some(row.InterfaceGuid) != guid)
                .then(|| {
                    let end = row.Alias.iter().position(|&c| c == 0).unwrap_or(0);
                    let name = String::from_utf16_lossy(&row.Alias[..end]);
                    (metric, Link { name, index })
                })
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, link)| link);
    let lte = modem.map(|adapter| {
        let Some(row) = interface(adapter.guid).filter(|_| !adapter.disabled) else {
            return Lte::default();
        };
        Lte {
            link: Link {
                name: "4G".into(),
                index: row.InterfaceIndex,
            },
            up: true,
            ready: routes.iter().any(|(index, _)| *index == row.InterfaceIndex),
            received: row.InOctets,
            sent: row.OutOctets,
        }
    });
    Ok(Links { primary, lte })
}

fn prefer(index: u32, family: ADDRESS_FAMILY) -> Result<(), String> {
    let mut row = MIB_IPINTERFACE_ROW {
        Family: family,
        InterfaceIndex: index,
        ..Default::default()
    };
    unsafe {
        GetIpInterfaceEntry(&mut row)
            .ok()
            .map_err(|e| e.message())?;
        // Windows rejects the value it has just returned for IPv4.
        row.SitePrefixLength = 0;
        row.UseAutomaticMetric = false;
        row.Metric = 1;
        SetIpInterfaceEntry(&mut row)
            .ok()
            .map_err(|e| format!("Cannot prefer 4G: {}", e.message()))
    }
}

pub fn lte_up(_apn: &str, _roaming: bool) -> Result<(), String> {
    if !is_admin() {
        return Err(ADMIN.into());
    }
    install_adapter()?;
    let adapter = adapter().ok_or_else(|| match modem::usb_mode() {
        None => "No modem. Connect the SIM7600 over USB.".to_owned(),
        Some(modem::RNDIS) => "The 4G adapter is not ready yet. Try again in a moment.".into(),
        Some(_) => "The modem is not in RNDIS mode yet.".into(),
    })?;
    if adapter.disabled {
        let result = unsafe { CM_Enable_DevNode(adapter.node, 0) };
        if result != CR_SUCCESS {
            return Err(format!("Cannot enable the 4G adapter (code {}).", result.0));
        }
    }
    // The interface appears a moment after the device.
    for _ in 0..40 {
        if let Some(row) = interface(adapter.guid)
            && prefer(row.InterfaceIndex, AF_INET).is_ok()
        {
            // IPv6 may be switched off.
            let _ = prefer(row.InterfaceIndex, AF_INET6);
            return Ok(());
        }
        sleep(Duration::from_millis(250));
    }
    Err("The 4G adapter did not start.".into())
}

pub fn lte_down() -> Result<(), String> {
    let Some(adapter) = adapter().filter(|adapter| !adapter.disabled) else {
        return Ok(());
    };
    // Without the persistent flag a reboot enables it again.
    match unsafe { CM_Disable_DevNode(adapter.node, 0) } {
        CR_SUCCESS => Ok(()),
        CR_ACCESS_DENIED => Err(ADMIN.into()),
        other => Err(format!("Cannot disable the 4G adapter (code {}).", other.0)),
    }
}

pub fn modem_status() -> Result<modem::Status, String> {
    modem::status(None)
}

pub fn serial_free() -> Result<(), String> {
    Ok(())
}

fn tethering() -> Result<Tethering, String> {
    let profile: ConnectionProfile = NetworkInformation::GetInternetConnectionProfile()
        .map_err(|_| "The hotspot needs an internet connection first.")?;
    Tethering::CreateFromConnectionProfile(&profile)
        .map_err(|e| format!("This computer cannot run a hotspot: {}", e.message()))
}

pub fn hotspot_start(ssid: &str, password: &str) -> Result<(), String> {
    let manager = tethering()?;
    let start = || -> windows::core::Result<TetheringOperationStatus> {
        let access_point = manager.GetCurrentAccessPointConfiguration()?;
        access_point.SetSsid(&HSTRING::from(ssid))?;
        access_point.SetPassphrase(&HSTRING::from(password))?;
        manager.ConfigureAccessPointAsync(&access_point)?.join()?;
        manager.StartTetheringAsync()?.join()?.Status()
    };
    match start().map_err(|e| format!("The hotspot did not start: {}", e.message()))? {
        TetheringOperationStatus::Success => Ok(()),
        TetheringOperationStatus::WiFiDeviceOff => {
            Err("Turn Wi-Fi on first, the hotspot uses it.".into())
        }
        other => Err(format!(
            "The hotspot did not start (Windows status {}).",
            other.0
        )),
    }
}

pub fn hotspot_stop() -> Result<(), String> {
    let manager = tethering()?;
    if manager.TetheringOperationalState() != Ok(TetheringOperationalState::On) {
        return Ok(());
    }
    manager
        .StopTetheringAsync()
        .and_then(|operation| operation.join())
        .map(drop)
        .map_err(|e| format!("The hotspot did not stop: {}", e.message()))
}

pub fn hotspot_clients() -> Option<u32> {
    tethering().ok()?.ClientCount().ok()
}

/// Windows remembers the name and password on its own.
pub fn hotspot_saved() -> Option<(String, String)> {
    let access_point = tethering()
        .ok()?
        .GetCurrentAccessPointConfiguration()
        .ok()?;
    Some((
        access_point.Ssid().ok()?.to_string(),
        access_point.Passphrase().ok()?.to_string(),
    ))
}

/// Later loads by name come from System32 only. build.rs covers the DLLs that
/// are loaded before main.
pub fn system_dlls_only() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetDefaultDllDirectories(flags: u32) -> i32;
    }
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() }.as_bool()
}

/// Starts this program again with administrator rights. False when declined.
pub fn relaunch_as_admin(args: &str) -> bool {
    let Ok(program) = std::env::current_exe() else {
        return false;
    };
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            &HSTRING::from(program.as_os_str()),
            &HSTRING::from(args),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Anything up to 32 is an error code.
    result.0 as usize > 32
}

#[test]
#[ignore = "needs the modem in RNDIS mode and an administrator"]
fn installs_the_adapter() {
    with_rndis_driver(&present_id(CARD).unwrap(), |_, _, driver| {
        println!("{}", String::from_utf16_lossy(&driver.Description));
        Ok(())
    })
    .unwrap();
    install_adapter().unwrap();
    assert!(adapter().unwrap().disabled);
}

#[test]
fn a_missing_device_has_no_id() {
    assert_eq!(present_id(w!(r"USB\VID_0000&PID_0000&MI_00")), None);
    assert!(present_id(w!("ROOT")).is_some());
}

#[test]
fn ignores_a_dll_next_to_the_program() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> isize;
    }
    let name = format!("sim7600-planted-{}.dll", std::process::id());
    let planted = std::env::current_exe().unwrap().with_file_name(&name);
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    std::fs::copy(system.join(r"System32\version.dll"), &planted).unwrap();
    system_dlls_only();
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let loaded = unsafe { LoadLibraryW(wide.as_ptr()) };
    // A loaded file cannot be deleted, so this only works after a refusal.
    let _ = std::fs::remove_file(planted);
    assert_eq!(loaded, 0);
}

#[test]
fn reads_this_computer_without_changing_it() {
    let links = links().unwrap();
    if let Some(primary) = links.primary {
        assert!(primary.index > 0 && !primary.name.is_empty());
    }
}
