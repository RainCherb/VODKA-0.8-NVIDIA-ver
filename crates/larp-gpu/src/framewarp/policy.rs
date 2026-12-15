//! Pure selection and presentation policy. No runtime probing on input threads.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// Disabled, including in the presence of the legacy FG environment variable.
    Off = 0,
    /// Direct presentation only, unless the old developer override is present.
    On = 1,
    /// Also warp the input picture before DLSS-G. Not per-generated-frame warp.
    WithFg = 2,
}

impl Mode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::On,
            2 => Self::WithFg,
            _ => Self::Off,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" | "disabled" | "default" => Some(Self::Off),
            "1" | "on" | "true" | "yes" | "enabled" | "auto" | "nvidia" | "reflex2" | "reflex 2"
            | "latewarp" | "ngx" => Some(Self::On),
            "with_fg" => Some(Self::WithFg),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::On => "Reflex 2",
            Self::WithFg => "Reflex 2 + DLSS-G input (experimental)",
        }
    }

    pub(super) fn with_fg(self, legacy: bool) -> bool {
        self == Self::WithFg || (self == Self::On && legacy)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Issue {
    Platform,
    Missing,
    Unverified,
    Ngx,
    Generation,
    OtherFg,
    Parameters,
    Output,
    Create,
    Evaluate,
}

impl Issue {
    pub(crate) fn compact(self) -> &'static str {
        match self {
            Self::Platform => "Windows RTX only",
            Self::Missing => "no latewarp DLL",
            Self::Unverified => "DLL not trusted",
            Self::Ngx => "NGX unavailable",
            Self::Generation => "DLSS FG paused FW",
            Self::OtherFg => "other FG active",
            Self::Parameters => "NGX params failed",
            Self::Output => "no warp output",
            Self::Create => "NGX refused warp",
            Self::Evaluate => "NGX warp failed",
        }
    }

    pub(super) fn detail(self) -> &'static str {
        match self {
            Self::Platform => "Needs an NVIDIA RTX GPU on native Windows.",
            Self::Missing => "Missing nvngx_latewarp.dll in dlss/ or streamline/. Restart after adding.",
            Self::Unverified => "Unverified local path or NVIDIA signature. Frame Warp disabled.",
            Self::Ngx => "NVIDIA NGX unavailable. Check the DLSS runtime and driver.",
            Self::Generation => "Paused during DLSS FG. Use With FG only for experimental input warp.",
            Self::OtherFg => "Paused: Frame Warp cannot run with FSR or XeSS generation.",
            Self::Parameters => "NGX parameters unavailable. Frame Warp disabled until restart.",
            Self::Output => "Cannot allocate warp output. Frame Warp disabled until restart.",
            Self::Create => "NGX refused Frame Warp. Check GPU, driver and runtime; restart.",
            Self::Evaluate => "NGX evaluation failed. Frame Warp disabled until restart.",
        }
    }
}

/// A dynamic incompatibility is not a permanent failure. Switching FG off
/// must resume direct warp without changing any saved option.
pub(super) fn conflict(allow_dlss: bool, dlss: bool, other: bool) -> Option<Issue> {
    if other {
        Some(Issue::OtherFg)
    } else if dlss && !allow_dlss {
        Some(Issue::Generation)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectable_mode_round_trips_and_fails_closed() {
        for (text, mode) in [("off", Mode::Off), ("on", Mode::On), ("with_fg", Mode::WithFg)] {
            assert_eq!(Mode::parse(text), Some(mode));
            assert_eq!(Mode::from_u8(mode as u8), mode);
            assert!(!mode.label().is_empty());
        }
        assert_eq!(Mode::parse("  WITH_FG "), Some(Mode::WithFg));
        assert_eq!(Mode::parse("default"), Some(Mode::Off));
        assert_eq!(Mode::parse("bogus"), None);
        assert_eq!(Mode::parse("2"), None);
        assert_eq!(Mode::from_u8(255), Mode::Off);
        assert!(!Mode::Off.with_fg(true));
        assert!(Mode::On.with_fg(true));
        assert!(!Mode::On.with_fg(false));
        assert!(Mode::WithFg.with_fg(false));
    }

    #[test]
    fn experimental_mode_never_claims_other_generators() {
        for enabled in [false, true] {
            assert_eq!(conflict(enabled, false, false), None);
            assert_eq!(conflict(enabled, false, true), Some(Issue::OtherFg));
            assert_eq!(conflict(enabled, true, true), Some(Issue::OtherFg));
        }
        assert_eq!(conflict(false, true, false), Some(Issue::Generation));
        assert_eq!(conflict(true, true, false), None);
    }

    #[test]
    fn switching_modes_and_generation_preserves_the_direct_path() {
        let eligible = |chosen: Mode, dlss, other| {
            chosen != Mode::Off && conflict(chosen.with_fg(false), dlss, other).is_none()
        };
        assert!(!eligible(Mode::Off, false, false));
        assert!(eligible(Mode::On, false, false));
        assert!(!eligible(Mode::On, true, false));
        assert!(eligible(Mode::WithFg, true, false));
        assert!(!eligible(Mode::WithFg, false, true));
        assert!(eligible(Mode::WithFg, false, false));
        assert!(eligible(Mode::On, false, false));
        assert!(!eligible(Mode::Off, true, false));
    }

    #[test]
    fn error_messages_fit_without_exposing_a_path() {
        for issue in [
            Issue::Platform, Issue::Missing, Issue::Unverified, Issue::Ngx, Issue::Generation,
            Issue::OtherFg, Issue::Parameters, Issue::Output, Issue::Create, Issue::Evaluate,
        ] {
            assert!(issue.compact().len() <= 17, "{issue:?}");
            assert!(issue.detail().len() <= 74, "{issue:?}");
            assert!(!issue.detail().contains(":\\"));
        }
    }
}
