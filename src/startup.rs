//! Start at login, hidden in the tray.
use std::path::PathBuf;
#[cfg(not(windows))]
use std::{fs, io};

fn program() -> Result<String, String> {
    std::env::current_exe()
        .map_err(|e| e.to_string())?
        .into_os_string()
        .into_string()
        .map_err(|_| "The program path is not valid text".into())
}

#[cfg(not(target_os = "linux"))]
fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(windows)]
const TASK: &str = "SIM7600 Router";

/// Full path, because a file called schtasks.exe next to this program would
/// otherwise run as administrator.
#[cfg(windows)]
fn schtasks(args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use windows::Win32::UI::Shell::FOLDERID_System;
    const NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(known_folder(&FOLDERID_System)?.join("schtasks.exe"))
        .args(args)
        .creation_flags(NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

#[cfg(windows)]
fn known_folder(id: &windows::core::GUID) -> Result<PathBuf, String> {
    use windows::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    };
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).map_err(|e| e.message())?;
        let path = text.to_string().map_err(|e| e.to_string());
        CoTaskMemFree(Some(text.0.cast()));
        path.map(PathBuf::from)
    }
}

/// The task runs as administrator, so it must not point at a portable file that
/// any program could replace. Only administrators can write to Program Files.
#[cfg(windows)]
fn protected_copy() -> Result<PathBuf, String> {
    use windows::Win32::UI::Shell::FOLDERID_ProgramFiles;
    Ok(known_folder(&FOLDERID_ProgramFiles)?.join(r"SIM7600 Router\router-gui.exe"))
}

#[cfg(windows)]
fn install() -> Result<PathBuf, String> {
    let copy = protected_copy()?;
    let current = PathBuf::from(program()?);
    if current != copy {
        let folder = copy.parent().ok_or("No Program Files folder")?;
        std::fs::create_dir_all(folder)
            .and_then(|()| std::fs::copy(&current, &copy))
            .map_err(|e| e.to_string())?;
    }
    Ok(copy)
}

/// A newer portable file updates the copy that starts at login.
#[cfg(windows)]
pub fn update() {
    if enabled() && sim7600_router::os::is_admin() {
        let _ = install();
    }
}

#[cfg(windows)]
pub fn enabled() -> bool {
    schtasks(&["/query", "/tn", TASK]).is_ok()
}

/// A task can start with administrator rights without asking at every login.
/// The defaults would skip it on battery and stop it after three days.
#[cfg(windows)]
fn task(program: &str, user: &str) -> String {
    let (program, user) = (escape_xml(program), escape_xml(user));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
<Triggers><LogonTrigger><UserId>{user}</UserId></LogonTrigger></Triggers>
<Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
<Settings><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit></Settings>
<Actions Context="Author"><Exec><Command>{program}</Command><Arguments>--hidden</Arguments></Exec></Actions>
</Task>"#
    )
}

#[cfg(windows)]
pub fn set(on: bool) -> Result<(), String> {
    if !on {
        schtasks(&["/delete", "/tn", TASK, "/f"])?;
        // The copy cannot delete itself while it runs. It is harmless then.
        let copy = protected_copy()?;
        if std::fs::remove_file(&copy).is_ok()
            && let Some(folder) = copy.parent()
        {
            let _ = std::fs::remove_dir(folder);
        }
        return Ok(());
    }
    if !sim7600_router::os::is_admin() {
        return Err("run the program as administrator.".into());
    }
    let copy = install()?;
    let name = |key| std::env::var(key).map_err(|_| format!("{key} is not set"));
    let user = format!("{}\\{}", name("USERDOMAIN")?, name("USERNAME")?);
    let text: Vec<u8> = format!("\u{feff}{}", task(&copy.to_string_lossy(), &user))
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let file = copy.with_extension("xml");
    std::fs::write(&file, text).map_err(|e| e.to_string())?;
    let result = schtasks(&[
        "/create",
        "/tn",
        TASK,
        "/xml",
        &file.to_string_lossy(),
        "/f",
    ]);
    let _ = std::fs::remove_file(&file);
    result
}

#[cfg(target_os = "linux")]
fn entry() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("autostart/sim7600-router.desktop"))
}

#[cfg(target_os = "linux")]
fn definition(program: &str) -> String {
    let program = program
        .replace('\\', r"\\\\")
        .replace('"', r#"\\""#)
        .replace('$', r"\\$")
        .replace('`', r"\\`")
        .replace('%', "%%");
    format!("[Desktop Entry]\nType=Application\nName=SIM7600 Router\nExec=\"{program}\" --hidden\n")
}

#[cfg(target_os = "macos")]
fn entry() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/LaunchAgents/cc.realairr.sim7600-router.plist"))
}

#[cfg(target_os = "macos")]
fn definition(program: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>cc.realairr.sim7600-router</string>
<key>ProgramArguments</key><array><string>{}</string><string>--hidden</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#,
        escape_xml(program)
    )
}

#[cfg(not(windows))]
pub fn enabled() -> bool {
    entry().is_some_and(|file| file.exists())
}

#[cfg(not(windows))]
pub fn set(on: bool) -> Result<(), String> {
    let write = |text: String| -> io::Result<()> {
        let file = entry().ok_or_else(|| io::Error::other("no home directory"))?;
        if !on {
            return fs::remove_file(file);
        }
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(file, text)
    };
    write(definition(&program()?)).map_err(|e| e.to_string())
}

#[test]
fn escapes_the_program_path() {
    #[cfg(not(target_os = "linux"))]
    assert_eq!(escape_xml("a&b<c>"), "a&amp;b&lt;c&gt;");
    #[cfg(windows)]
    assert!(task(r"C:\R&D\router-gui.exe", "PC\\me").contains(r"C:\R&amp;D\router-gui.exe"));
    #[cfg(target_os = "linux")]
    assert!(definition("/opt/my app/x").contains("Exec=\"/opt/my app/x\" --hidden"));
}
