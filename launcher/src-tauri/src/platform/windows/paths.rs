use crate::config::{Config, GAME_EXE, Paths};
use std::{
    env,
    path::{Path, PathBuf},
};
/// Use the Windows display language, which may differ from the regional format.
pub fn system_language() -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
        let mut name = [0u16; 85];
        // SAFETY: the default sort ID is zero. The binding supplies the buffer length.
        let n =
            unsafe { LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut name), 0) };
        if n > 1 {
            return String::from_utf16(&name[..n as usize - 1]).ok();
        }
    }
    None
}

pub fn initial(base: &Path) -> Config {
    let from_env = |key| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let cwd = env::current_dir().ok();
    let launcher = env::current_exe().ok();
    let beside = launcher.as_deref().and_then(Path::parent);
    let game_dir = from_env("LARP_GAME_DIR")
        .or_else(|| {
            [cwd.as_deref(), beside, beside.and_then(Path::parent)]
                .into_iter()
                .flatten()
                .find(|dir| dir.join(GAME_EXE).is_file())
                .map(Path::to_owned)
        })
        .unwrap_or_default();
    // A fresh NVIDIA launcher must not inherit a runner from the game
    // folder, launcher's working directory or a different distribution.
    // Saved explicit paths are handled by Config::load, not by discovery.
    let larp_exe = beside
        .map(|dir| dir.join("vodka.exe"))
        .filter(|file| file.is_file())
        .unwrap_or_default();
    let bindings = from_env("LARP_MNK_BINDINGS").unwrap_or_else(|| {
        let file = game_dir.join("bindings.ini");
        if file.is_absolute() && file.is_file() {
            file
        } else {
            PathBuf::new()
        }
    });
    let data_dir = from_env("LARP_DATA_DIR")
        .or_else(|| beside.and_then(|dir| existing_subdir(dir, "data")))
        .unwrap_or_else(|| base.join("data"));
    // A portable install keeps its cache beside the launcher (#709).
    let cache_dir = from_env("LARP_CACHE_DIR")
        .or_else(|| beside.and_then(|dir| existing_subdir(dir, "cache")))
        .unwrap_or_else(|| base.join("cache"));
    Config {
        paths: Paths {
            game_dir,
            larp_exe,
            data_dir,
            bindings,
            cache_dir,
            shader_replace: from_env("LARP_SHADER_REPLACE").unwrap_or_default(),
            mods_dir: PathBuf::new(),
        },
        ..Config::default()
    }
}
/// `<dir>/<name>` when `dir` is absolute and already holds that folder:
/// the `data` and `cache` folders of a packaged or portable install.
pub(crate) fn existing_subdir(dir: &Path, name: &str) -> Option<PathBuf> {
    let sub = dir.join(name);
    (sub.is_absolute() && sub.is_dir()).then_some(sub)
}

pub(crate) fn save_candidates() -> Vec<(PathBuf, String)> {
    use std::fs;
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        candidates.push((local.join("larp").join("data"), "LarpCity (AppData)".into()));
        for entry in fs::read_dir(&local).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !(name.contains("larp") || name.contains("americas") || name.contains("gta")) {
                continue;
            }
            for sub in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                candidates.push((
                    sub.path().join("data"),
                    entry.file_name().to_string_lossy().into_owned(),
                ));
                for deeper in fs::read_dir(sub.path()).into_iter().flatten().flatten() {
                    candidates.push((
                        deeper.path().join("data"),
                        entry.file_name().to_string_lossy().into_owned(),
                    ));
                }
            }
        }
    }
    candidates
}

pub(crate) fn base_dir(
    launcher: &Path,
    fallback: impl FnOnce() -> anyhow::Result<PathBuf>,
) -> anyhow::Result<PathBuf> {
    use crate::{portable_directory, use_legacy_directory};
    let legacy = Path::new("F:/UserData/larp-launcher");
    let portable = launcher.parent().map(Path::to_owned)
        .filter(|dir| portable_directory(dir));
    let base = if let Some(dir) = portable {
        dir
    } else if use_legacy_directory(legacy, cfg!(debug_assertions)) {
        legacy.to_owned()
    } else {
        fallback()?
    };
    Ok(base)
}

/// Only called on a confirmed pre-v0.8.5 updater handoff, with both owner
/// locks held. Never adopt another installation's saved configuration or
/// overwrite an existing profile. Preserve all explicit data/cache paths.
pub(crate) fn recover_profile(old: &Path, base: &Path, launcher: &Path) -> anyhow::Result<()> {
    use std::{fs, io::Write};
    let name = "launcher-config.json";
    let target = base.join(name);
    if !crate::first_run::no_config(&target) || !old.join(name).is_file() {
        return Ok(());
    }
    let source = fs::symlink_metadata(old.join(name))?;
    if !source.is_file() || source.len() > 1024 * 1024 {
        return Ok(());
    }
    let bytes = fs::read(old.join(name))?;
    let json = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let Ok(config) = serde_json::from_slice::<Config>(json) else {
        return Ok(());
    };
    let paired = launcher.with_file_name("vodka.exe");
    if !paired.is_file() || config.paths.larp_exe != paired {
        return Ok(());
    }
    fs::create_dir_all(base)?;
    let mut copy = tempfile::NamedTempFile::new_in(base)?;
    copy.write_all(&bytes)?;
    copy.persist_noclobber(target)?;
    Ok(())
}

/// An explicitly selected external executable remains available through the
/// full launcher. Quick play must not silently run a different installation.
pub(crate) fn external_core(paths: &Paths) -> Option<String> {
    let selected = &paths.larp_exe;
    let bundled = env::current_exe().ok()?.with_file_name("vodka.exe");
    if selected.as_os_str().is_empty() || selected == &bundled {
        return None;
    }
    if selected.is_absolute()
        && selected
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("vodka.exe"))
        && let (Some(a), Some(b)) = (selected.parent(), bundled.parent())
        && same_file::is_same_file(a, b).unwrap_or(false)
    {
        return None;
    }
    Some(format!(
        "The selected core differs from this installation. Select {}.",
        bundled.display()
    ))
}

pub(crate) fn shader_dir(root: &Path) -> Option<PathBuf> {
    let beside = root.join("shader-replace");
    if beside.is_dir() {
        return Some(beside);
    }
    // Never use the build machine's uncompiled shaders/replace sources.
    // In a local Cargo target/<triple>/<profile> build, larp's build.rs
    // produces DXIL in target/shader-replace instead of staging it beside us.
    let target = root.ancestors().nth(2)?;
    if env!("VODKA_BUILD_ID") == "dev" && target.ends_with("target") {
        let compiled = target.join("shader-replace");
        return compiled.is_dir().then_some(compiled);
    }
    None
}

pub(crate) use crate::config::validate_path as check_path;

pub(crate) use crate::config::migrate_core_exe as migrate_core;
