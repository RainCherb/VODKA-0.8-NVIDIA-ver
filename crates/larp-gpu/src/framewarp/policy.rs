//! Pure settings and runtime activation policy. No I/O on the input thread.

/// Selection mode (`settings.ini` `frame_warp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// Disabled (default): zero overhead.
    Off = 0,
    /// Enabled: NVIDIA Reflex 2 Frame Warp (`nvngx_latewarp.dll`, NGX Feature 15).
    On = 1,
}

impl Mode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 | 2 => Self::On, // 2 was the old NVIDIA edition’s WithFg variant.
            _ => Self::Off,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" | "disabled" | "default" => Some(Self::Off),
            "1" | "on" | "true" | "yes" | "enabled" | "auto" | "nvidia" | "reflex2" | "reflex 2"
            | "latewarp" | "ngx" | "with_fg" => Some(Self::On),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::On => "Reflex 2",
        }
    }
}

/// A verified local component is necessary but does not imply a successful
/// NGX evaluation. Keep the two facts separate for the F9/F10 status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Runtime {
    Verified,
    Missing,
    Unverified,
    Unsupported,
}

impl Runtime {
    pub(crate) fn check(
        supported: bool,
        found: Result<bool, &'static str>,
        pin: impl FnOnce() -> Result<bool, &'static str>,
    ) -> Self {
        if !supported {
            return Self::Unsupported;
        }
        // Pin *all* copies in NGX's search path, not only the first match.
        // A missing file, an untrusted alias or a failed check is never ready.
        match found.and_then(|present| if present { pin() } else { Ok(false) }) {
            Ok(true) => Self::Verified,
            Ok(false) => Self::Missing,
            Err(_) => Self::Unverified,
        }
    }

    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::Verified => "NVIDIA signature verified; waiting for an eligible view",
            Self::Missing => "Missing nvngx_latewarp.dll: Launcher -> Get Runtimes. Restart.",
            Self::Unverified => "Untrusted latewarp DLL or path. Check signature, then restart.",
            Self::Unsupported => "Reflex 2 requires an RTX GPU on native Windows.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_combination_migrates_without_exposing_a_third_mode() {
        for value in ["on", "1", "reflex 2", "with_fg", " WITH_FG "] {
            assert_eq!(Mode::parse(value), Some(Mode::On));
        }
        assert_eq!(Mode::from_u8(2), Mode::On);
        assert_eq!(Mode::parse("default"), Some(Mode::Off));
        assert_eq!(Mode::parse("bogus"), None);
        assert_eq!(Mode::from_u8(255), Mode::Off);
        for mode in [Mode::On, Mode::Off] {
            assert_eq!(Mode::from_u8(mode as u8), mode);
            assert!(!mode.label().is_empty());
        }
    }

    #[test]
    fn every_search_root_must_pass_even_after_a_matching_first_copy() {
        let skip = || panic!("must not pin other paths");
        assert_eq!(Runtime::check(false, Ok(true), skip), Runtime::Unsupported);
        assert_eq!(Runtime::check(true, Ok(false), skip), Runtime::Missing);
        assert_eq!(Runtime::check(true, Err("invalid path"), skip), Runtime::Unverified);
        assert_eq!(Runtime::check(true, Ok(true), || Err("second copy")), Runtime::Unverified);
        assert_eq!(Runtime::check(true, Ok(true), || Ok(false)), Runtime::Missing);
        assert_eq!(Runtime::check(true, Ok(true), || Ok(true)), Runtime::Verified);
        for state in [Runtime::Missing, Runtime::Unsupported, Runtime::Unverified, Runtime::Verified] {
            assert!(state.detail().len() <= 74);
        }
    }
}
