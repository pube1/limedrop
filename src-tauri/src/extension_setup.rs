//! One-click helper for loading the unpacked Limedrop browser extension.
//!
//! Chrome/Edge only accept an off-store extension through Developer mode +
//! "Load unpacked". This module removes the fiddly parts: the extension is embedded
//! in the desktop binary, unpacked to a stable folder (`<data_dir>/extension`), that
//! folder is opened in Explorer and the browser is launched.
//!
//! Chrome and Edge ignore `chrome://` / `edge://` URLs passed on the command line
//! (a Chromium security rule), so the extensions page cannot be opened from here.
//! Instead its address is copied to the clipboard and the user pastes it into the
//! address bar.

use std::path::{Path, PathBuf};

use serde::Serialize;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/extension_files.rs"));
}

pub use embedded::{EXTENSION_BUILD_ID, EXTENSION_FILES};

/// Fingerprint of the unpacked files; the running extension watches it to know
/// when to reload itself.
pub const BUILD_ID_FILE: &str = "build_id.txt";

pub const EXTENSION_DIR_NAME: &str = "extension";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    Chrome,
    Edge,
}

impl Browser {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "chrome" => Some(Self::Chrome),
            "edge" | "msedge" => Some(Self::Edge),
            _ => None,
        }
    }

    pub fn extensions_page(self) -> &'static str {
        match self {
            Self::Chrome => "chrome://extensions/",
            Self::Edge => "edge://extensions/",
        }
    }

    fn exe_name(self) -> &'static str {
        match self {
            Self::Chrome => "chrome.exe",
            Self::Edge => "msedge.exe",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExtensionSetupResult {
    /// Folder to load with "Load unpacked" (or drag onto the extensions page).
    pub path: String,
    /// The extensions page that should be opened manually if the browser was not found.
    pub extensions_page: String,
    pub browser_opened: bool,
    /// The extensions page address was copied to the clipboard.
    pub copied_to_clipboard: bool,
}

pub fn extension_install_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(EXTENSION_DIR_NAME)
}

/// Writes the embedded extension into `target` in place: files are overwritten,
/// files from older versions are removed, and `build_id.txt` is written last so a
/// running extension only sees the new id once every file is in place. The folder
/// itself is never removed, because Chrome keeps it registered by path.
pub fn write_extension_files(target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    let mut wanted = std::collections::HashSet::new();
    for (rel, bytes) in EXTENSION_FILES {
        let dest = rel
            .split('/')
            .fold(target.to_path_buf(), |acc, part| acc.join(part));
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, bytes)?;
        wanted.insert(dest);
    }
    wanted.insert(target.join(BUILD_ID_FILE));
    remove_stale_files(target, &wanted)?;
    std::fs::write(target.join(BUILD_ID_FILE), EXTENSION_BUILD_ID)
}

fn remove_stale_files(
    dir: &Path,
    wanted: &std::collections::HashSet<PathBuf>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            remove_stale_files(&path, wanted)?;
            // Drop folders that ended up empty (left over from an older version).
            if std::fs::read_dir(&path)?.next().is_none() {
                std::fs::remove_dir(&path)?;
            }
        } else if !wanted.contains(&path) {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Called at app startup: if the extension was unpacked before and the copy on
/// disk is from another build, rewrite it. Returns true when files were updated.
/// Nothing happens when the user never set the extension up.
pub fn refresh_installed_extension(data_dir: &Path) -> std::io::Result<bool> {
    let target = extension_install_dir(data_dir);
    if !target.join("manifest.json").is_file() {
        return Ok(false);
    }
    let current = std::fs::read_to_string(target.join(BUILD_ID_FILE)).unwrap_or_default();
    if current.trim() == EXTENSION_BUILD_ID {
        return Ok(false);
    }
    write_extension_files(&target)?;
    Ok(true)
}

/// Locates the browser executable via the Windows "App Paths" registry entries,
/// falling back to the default install locations.
pub fn find_browser_exe(browser: Browser) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        use winreg::RegKey;

        let subkey = format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{}",
            browser.exe_name()
        );
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Ok(key) = RegKey::predef(hive).open_subkey(&subkey) {
                if let Ok(value) = key.get_value::<String, _>("") {
                    let p = PathBuf::from(value.trim().trim_matches('"'));
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }

        let vendor_dir = match browser {
            Browser::Chrome => [r"Google\Chrome\Application"],
            Browser::Edge => [r"Microsoft\Edge\Application"],
        };
        for base_var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(base_var) {
                for dir in vendor_dir {
                    let p = PathBuf::from(&base).join(dir).join(browser.exe_name());
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
        None
    }

    #[cfg(not(windows))]
    {
        let _ = browser;
        None
    }
}

/// Puts `text` on the Windows clipboard using the built-in `clip.exe`.
fn copy_to_clipboard(text: &str) -> bool {
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = Command::new("clip.exe")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        let Ok(mut child) = child else {
            return false;
        };
        let wrote = child
            .stdin
            .take()
            .map(|mut stdin| stdin.write_all(text.as_bytes()).is_ok())
            .unwrap_or(false);
        wrote && child.wait().map(|s| s.success()).unwrap_or(false)
    }

    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

pub fn prepare_extension_install(
    data_dir: &Path,
    browser: Browser,
) -> Result<ExtensionSetupResult, String> {
    let target = extension_install_dir(data_dir);
    write_extension_files(&target)
        .map_err(|e| format!("Failed to unpack the extension to {}: {e}", target.display()))?;

    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer.exe").arg(&target).spawn();
    }

    // Copy before launching so the address is ready when the window appears.
    let copied_to_clipboard = copy_to_clipboard(browser.extensions_page());

    let browser_opened = find_browser_exe(browser)
        .map(|exe| std::process::Command::new(exe).spawn().is_ok())
        .unwrap_or(false);

    Ok(ExtensionSetupResult {
        path: target.to_string_lossy().into_owned(),
        extensions_page: browser.extensions_page().to_string(),
        browser_opened,
        copied_to_clipboard,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_the_extension_without_tests() {
        let names: Vec<&str> = EXTENSION_FILES.iter().map(|(n, _)| *n).collect();
        for required in ["manifest.json", "background.js", "content.js", "lib/capture.js", "icons/icon128.png"] {
            assert!(names.contains(&required), "missing embedded file {required}: {names:?}");
        }
        assert!(names.iter().all(|n| !n.starts_with("tests/")), "tests must not be embedded");
    }

    #[test]
    fn unpacks_files_and_replaces_stale_copy() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = extension_install_dir(dir.path());
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("stale.css"), b"old").unwrap();

        write_extension_files(&target).unwrap();

        assert!(!target.join("stale.css").exists());
        assert_eq!(
            std::fs::read_to_string(target.join(BUILD_ID_FILE)).unwrap(),
            EXTENSION_BUILD_ID
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(target.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["manifest_version"], 3);
        assert!(target.join("lib").join("capture.js").is_file());
    }

    #[test]
    fn startup_refresh_only_touches_an_outdated_existing_install() {
        let dir = tempfile::TempDir::new().unwrap();
        // Never set up: nothing is created.
        assert!(!refresh_installed_extension(dir.path()).unwrap());
        assert!(!extension_install_dir(dir.path()).exists());

        // Old copy from a previous build gets replaced.
        let target = extension_install_dir(dir.path());
        std::fs::create_dir_all(target.join("old_dir")).unwrap();
        std::fs::write(target.join("manifest.json"), b"{}").unwrap();
        std::fs::write(target.join("old_dir").join("gone.js"), b"x").unwrap();
        std::fs::write(target.join(BUILD_ID_FILE), b"0000").unwrap();
        assert!(refresh_installed_extension(dir.path()).unwrap());
        assert!(!target.join("old_dir").exists());
        assert!(target.join("popup.html").is_file());

        // Already current: left alone.
        assert!(!refresh_installed_extension(dir.path()).unwrap());
    }

    #[test]
    fn parses_browser_names() {
        assert_eq!(Browser::parse("Chrome"), Some(Browser::Chrome));
        assert_eq!(Browser::parse("edge"), Some(Browser::Edge));
        assert_eq!(Browser::parse("firefox"), None);
        assert_eq!(Browser::Edge.extensions_page(), "edge://extensions/");
    }
}
