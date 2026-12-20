//! "Start Limedrop when Windows starts", stored as a per-user Run entry:
//! HKCU\Software\Microsoft\Windows\CurrentVersion\Run  Limedrop = "<exe>" --autostart
//! No admin rights needed. When launched with `--autostart` the app starts in the tray.

use std::path::Path;

pub const RUN_VALUE_NAME: &str = "Limedrop";
pub const AUTOSTART_ARG: &str = "--autostart";
#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The command line stored in the Run key.
pub fn run_command_for(exe: &Path) -> String {
    format!("\"{}\" {}", exe.display(), AUTOSTART_ARG)
}

/// True when this process was started by Windows at sign-in.
pub fn launched_by_autostart<I: IntoIterator<Item = String>>(args: I) -> bool {
    args.into_iter().any(|a| a == AUTOSTART_ARG)
}

/// True when the stored entry starts this executable (not an old copy elsewhere).
pub fn entry_points_to(entry: &str, exe: &Path) -> bool {
    let wanted = exe.display().to_string().to_lowercase();
    let entry = entry.trim().to_lowercase();
    let path = entry
        .strip_prefix('"')
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| entry.split(' ').next().unwrap_or(""));
    path == wanted
}

#[cfg(windows)]
pub fn is_enabled() -> std::io::Result<bool> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    use winreg::RegKey;
    let exe = std::env::current_exe()?;
    let key = match RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_READ) {
        Ok(key) => key,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    match key.get_value::<String, _>(RUN_VALUE_NAME) {
        Ok(entry) => Ok(entry_points_to(&entry, &exe)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
pub fn set_enabled(enabled: bool) -> std::io::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
    if enabled {
        let exe = std::env::current_exe()?;
        key.set_value(RUN_VALUE_NAME, &run_command_for(&exe))
    } else {
        match key.delete_value(RUN_VALUE_NAME) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

#[cfg(not(windows))]
pub fn is_enabled() -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn set_enabled(_enabled: bool) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "start at login is only available on Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn builds_and_recognises_the_run_command() {
        let exe = PathBuf::from(r"C:\Users\me\AppData\Local\Limedrop\tool53-desktop.exe");
        let cmd = run_command_for(&exe);
        assert_eq!(cmd, r#""C:\Users\me\AppData\Local\Limedrop\tool53-desktop.exe" --autostart"#);
        assert!(entry_points_to(&cmd, &exe));
        assert!(entry_points_to(&cmd.to_uppercase(), &exe));
        assert!(!entry_points_to(r#""C:\old\tool53-desktop.exe" --autostart"#, &exe));
    }

    #[test]
    fn detects_the_autostart_flag() {
        assert!(launched_by_autostart(vec!["app.exe".into(), "--autostart".into()]));
        assert!(!launched_by_autostart(vec!["app.exe".into()]));
    }
}
