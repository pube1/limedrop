//! Picks the UI language from the Windows display language: Turkish when the
//! system is Turkish, English for everything else.

/// Supported UI languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLanguage {
    English,
    Turkish,
}

impl UiLanguage {
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Turkish => "tr",
        }
    }

    /// Maps a Windows LANGID (`GetUserDefaultUILanguage`) to a UI language.
    pub fn from_langid(langid: u16) -> Self {
        const LANG_TURKISH: u16 = 0x1F;
        if langid & 0x3FF == LANG_TURKISH {
            Self::Turkish
        } else {
            Self::English
        }
    }

    /// Text for the tray menu.
    pub fn tray_show(self) -> &'static str {
        match self {
            Self::English => "Show Limedrop",
            Self::Turkish => "Limedrop'u Göster",
        }
    }

    pub fn tray_quit(self) -> &'static str {
        match self {
            Self::English => "Quit",
            Self::Turkish => "Çıkış",
        }
    }

    pub fn tray_tooltip(self) -> &'static str {
        match self {
            Self::English => "Limedrop — Video Downloader",
            Self::Turkish => "Limedrop — Video İndirici",
        }
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

/// The language of the Windows user interface for the current user.
pub fn system_ui_language() -> UiLanguage {
    #[cfg(windows)]
    {
        // SAFETY: GetUserDefaultUILanguage takes no arguments and has no preconditions.
        UiLanguage::from_langid(unsafe { GetUserDefaultUILanguage() })
    }

    #[cfg(not(windows))]
    {
        let lang = std::env::var("LANG").unwrap_or_default().to_ascii_lowercase();
        if lang.starts_with("tr") {
            UiLanguage::Turkish
        } else {
            UiLanguage::English
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_langids() {
        assert_eq!(UiLanguage::from_langid(0x041F), UiLanguage::Turkish); // tr-TR
        assert_eq!(UiLanguage::from_langid(0x0409), UiLanguage::English); // en-US
        assert_eq!(UiLanguage::from_langid(0x0407), UiLanguage::English); // de-DE
        assert_eq!(UiLanguage::Turkish.code(), "tr");
    }

    #[test]
    fn detects_some_language() {
        let lang = system_ui_language();
        assert!(matches!(lang.code(), "en" | "tr"));
    }
}
