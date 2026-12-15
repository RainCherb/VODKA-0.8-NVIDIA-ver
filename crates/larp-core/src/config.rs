//! Where the user's files live: each from its environment variable, else
//! the default.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::policy::{ensure_outside_repo, resolve};

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title (`LARP_GAME_DIR`).
    pub game_dir: Option<PathBuf>,
    /// Root for all derived data (`LARP_CACHE_DIR`). Always outside the
    /// repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep, persistent local storage
    /// (`LARP_DATA_DIR`). Never inside the cache, which may be deleted at
    /// any time.
    pub data_dir: PathBuf,
}

impl Config {
    /// Loads configuration from the environment.
    pub fn load() -> Result<Self> {
        let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let cache_dir = env_path("LARP_CACHE_DIR").map_or_else(|| default_dir("cache"), Ok)?;
        let data_dir = env_path("LARP_DATA_DIR").map_or_else(|| default_dir("data"), Ok)?;
        Ok(Config { game_dir: env_path("LARP_GAME_DIR"), cache_dir, data_dir })
    }

    /// Direct game runs must not place persistent saves under a disposable cache.
    /// Resolve existing prefixes first, without creating or changing any directory.
    pub fn validate_storage_layout(&self) -> Result<()> {
        let data = resolve(&self.data_dir)?;
        let cache = resolve(&self.cache_dir)?;
        #[cfg(not(windows))]
        let under_cache = data.starts_with(&cache);
        #[cfg(windows)]
        let under_cache = data.ancestors().any(|ancestor| {
            let a = ancestor.components();
            let b = cache.components();
            a.clone().count() == b.clone().count()
                && a.zip(b).all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
        });
        anyhow::ensure!(
            !under_cache,
            "LARP_DATA_DIR ({}) must be outside LARP_CACHE_DIR ({}). Choose a separate folder for persistent saves.",
            self.data_dir.display(), self.cache_dir.display(),
        );
        Ok(())
    }

    /// Returns `<cache>/<sub>`, creating it, after checking that it is outside the source tree.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking that it is outside the source tree.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// `<name>` beside the running executable when that folder already exists
/// (a portable install keeps `data` and `cache` there), else
/// `%LOCALAPPDATA%/larp/<name>` (elsewhere the XDG or home cache).
fn default_dir(name: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe().ok();
    if let Some(dir) = exe
        .as_deref()
        .and_then(Path::parent)
        .and_then(|dir| portable_dir(dir, name))
    {
        return Ok(dir);
    }
    default_dir_from(name, |key| std::env::var_os(key))
}

fn default_dir_from(name: &str, var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    // An empty base would put user data in the current working directory.
    let var = |key| var(key).filter(|value| !value.is_empty());
    let base = var("LOCALAPPDATA")
        .or_else(|| var("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .context("cannot determine a user directory; set LARP_CACHE_DIR and LARP_DATA_DIR")?;
    Ok(base.join("larp").join(name))
}

/// `<dir>/<name>` when it is an existing folder outside the source tree.
/// A build run from the repository never picks up a folder inside it.
fn portable_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let candidate = dir.join(name);
    (candidate.is_dir() && ensure_outside_repo(&candidate).is_ok()).then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::Scratch;

    fn dir(vars: &[(&str, &str)]) -> Option<PathBuf> {
        let var = |k: &str| {
            vars.iter()
                .find(|(name, _)| *name == k)
                .map(|(_, v)| OsString::from(v))
        };
        default_dir_from("cache", var).ok()
    }

    #[test]
    fn persistent_data_cannot_be_derived_from_the_cache_directory() {
        let root = Scratch::new("storage-layout");
        let mut config = Config {
            cache_dir: root.0.join("cache"),
            data_dir: root.0.join("cache-backup"),
            ..Config::default()
        };
        assert!(config.validate_storage_layout().is_ok());
        config.data_dir = config.cache_dir.clone();
        assert!(config.validate_storage_layout().is_err());
        config.data_dir = config.cache_dir.join("saves");
        assert!(config.validate_storage_layout().is_err());
        config.data_dir = root.0.join("unused").join("..").join("cache").join("saves");
        assert!(config.validate_storage_layout().is_err());
        assert!(!config.cache_dir.exists(), "layout validation must not create output");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_cache_does_not_make_saves_persistent() {
        let root = Scratch::new("storage-link");
        let cache = root.0.join("cache");
        std::fs::create_dir(&cache).unwrap();
        let link = root.0.join("other");
        std::os::unix::fs::symlink(&cache, &link).unwrap();
        let config = Config { cache_dir: cache, data_dir: link.join("saves"), ..Config::default() };
        assert!(config.validate_storage_layout().is_err());
    }

    #[test]
    fn the_default_directory_is_the_first_base_that_is_set() {
        let all = [
            ("HOME", "/home/u"),
            ("XDG_CACHE_HOME", "/xdg"),
            ("LOCALAPPDATA", "/local"),
        ];
        assert_eq!(
            dir(&all).unwrap(),
            Path::new("/local").join("larp").join("cache")
        );
        assert_eq!(
            dir(&all[..2]).unwrap(),
            Path::new("/xdg").join("larp").join("cache")
        );
        assert_eq!(
            dir(&all[..1]).unwrap(),
            Path::new("/home/u")
                .join(".cache")
                .join("larp")
                .join("cache")
        );
        assert_eq!(dir(&[]), None);
    }

    #[test]
    fn an_empty_base_is_read_as_unset() {
        // An empty value would otherwise make the directory relative to
        // wherever the program was started.
        assert_eq!(
            dir(&[
                ("LOCALAPPDATA", ""),
                ("XDG_CACHE_HOME", ""),
                ("HOME", "/home/u")
            ])
            .unwrap(),
            Path::new("/home/u")
                .join(".cache")
                .join("larp")
                .join("cache")
        );
        assert_eq!(dir(&[("XDG_CACHE_HOME", "")]), None);
        assert_eq!(dir(&[("HOME", "")]), None);
    }

    #[test]
    fn portable_dir_uses_an_existing_folder_beside_the_executable() {
        let install = Scratch::new("existing");
        std::fs::create_dir(install.0.join("data")).unwrap();

        assert_eq!(
            portable_dir(&install.0, "data"),
            Some(install.0.join("data"))
        );
        assert_eq!(
            portable_dir(&install.0, "cache"),
            None,
            "a missing folder falls back to the default"
        );
    }

    #[test]
    fn portable_dir_ignores_a_file_with_the_folder_name() {
        let install = Scratch::new("file");
        std::fs::write(install.0.join("cache"), b"").unwrap();

        assert_eq!(portable_dir(&install.0, "cache"), None);
    }

    #[test]
    fn portable_dir_never_picks_a_folder_inside_the_source_tree() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        // `crates` always exists in the workspace; it stands in for a `data`
        // folder next to a binary built into the checkout.
        assert_eq!(portable_dir(&root, "crates"), None);
    }
}
