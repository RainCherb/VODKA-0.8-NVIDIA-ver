//! Release selection is repeated at install time. The UI supplies a tag, never URLs.
use super::*;
use serde::de::DeserializeOwned;

// Never roll back past the first release of this independent channel.
const FIRST_PAIRED_BUILD: &str = "0.8.0";

fn stable(tag: &str) -> Option<SemVer> {
    let version = parse_semver(tag)?;
    (tag == format!("v{}.{}.{}", version.major, version.minor, version.patch)).then_some(version)
}

pub(super) fn paired_version(tag: &str) -> Result<SemVer> {
    let version = stable(tag).context("Choose a stable release tag such as v0.8.0")?;
    ensure!(
        version >= parse_semver(FIRST_PAIRED_BUILD).unwrap(),
        "Choose a paired VODKA release from v{FIRST_PAIRED_BUILD} onward"
    );
    ensure!([version.major, version.minor, version.patch].into_iter().all(|n| u16::try_from(n).is_ok()),
        "Version is outside the Windows version range");
    Ok(version)
}

fn rollback_version(tag: &str, current: &str) -> Result<SemVer> {
    let version = paired_version(tag)?;
    ensure!(
        version < parse_semver(current).context("Invalid launcher version")?,
        "Choose an older VODKA release from v{FIRST_PAIRED_BUILD} onward"
    );
    Ok(version)
}

/// The asset caller has already checked its origin and any redirect.
pub(super) fn response_text_body(response: reqwest::blocking::Response, limit: u64) -> Result<String> {
    let mut text = String::new();
    response.take(limit + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= limit,
        "Release response exceeds size limit"
    );
    Ok(text)
}

#[derive(Deserialize)]
struct GitHubOwner {
    id: u64,
    login: String,
}

#[derive(Deserialize)]
struct GitHubRepository {
    id: u64,
    owner: GitHubOwner,
    full_name: String,
    html_url: String,
    private: bool,
    fork: bool,
}

impl GitHubRepository {
    fn verify(&self) -> Result<()> {
        ensure!(
            self.id == REPOSITORY_ID
                && self.owner.id == OWNER_ID
                && self.owner.login == "RainCherb"
                && self.full_name == REPO
                && self.html_url == format!("https://github.com/{REPO}")
                && !self.private
                && !self.fork,
            "The GitHub repository does not match this update channel."
        );
        Ok(())
    }
}

fn metadata<T: DeserializeOwned>(client: &Client, endpoint: &str, latest: bool, limit: u64) -> Result<T> {
    let response = client.get(endpoint)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .context("Checking GitHub for releases")?;
    ensure!(response.url().as_str() == endpoint, "Unexpected release metadata URL");
    if latest && response.status() == reqwest::StatusCode::NOT_FOUND {
        bail!("No public stable release found for {REPO}.");
    }
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "GitHub returned HTTP {}",
        response.status()
    );
    serde_json::from_str(&response_text_body(response, limit)?)
        .context("Parsing GitHub release metadata")
}

// Pin both requests to the immutable repository ID. Recheck ownership for
// each operation (including a confirmed install), never following metadata
// redirects or constructing URLs from fields supplied by the API or UI.
fn fetch<T: DeserializeOwned>(source: Source, suffix: &str) -> Result<T> {
    let client = http_client(Duration::from_secs(20))?;
    metadata::<GitHubRepository>(&client, &source.repository_api(), false, 256 * 1024)?.verify()?;
    let endpoint = format!("{}{suffix}", source.api());
    metadata(&client, &endpoint, suffix == "/latest", 8 * 1024 * 1024)
}

fn info(source: Source, release: GitHubRelease, requested: Option<&str>) -> Result<UpdateInfo> {
    let tag = release.tag_name.as_str();
    paired_version(tag)?;
    ensure!(
        !release.draft && !release.prerelease,
        "Expected a stable release"
    );
    if let Some(expected) = requested {
        ensure!(
            tag == expected,
            "Requested {expected}, but {} returned {tag}",
            source.name()
        );
    }
    let page = source.page();
    let release_url = format!("{page}/tag/{tag}");
    ensure!(release.html_url == release_url, "Unexpected release page");
    let asset = |name: &str| -> Result<&GitHubAsset> {
        let mut matches = release
            .assets
            .iter()
            .filter(|a| a.name.eq_ignore_ascii_case(name));
        let file = matches
            .next()
            .with_context(|| format!("{tag} is missing {name}"))?;
        ensure!(
            matches.next().is_none() && file.name == name,
            "Ambiguous release asset {name}"
        );
        ensure!(
            file.browser_download_url == format!("{page}/download/{tag}/{name}"),
            "Unexpected {name} URL for {tag}"
        );
        Ok(file)
    };
    let zip = asset(ASSET_NAME)?;
    let sums = asset(CHECKSUMS_NAME)?;
    ensure!(
        (1..=MAX_RELEASE_ZIP).contains(&zip.size) && (1..=65536).contains(&sums.size),
        "Invalid release asset size"
    );
    let latest_version = tag[1..].to_owned();
    Ok(UpdateInfo {
        current_version: CURRENT_VERSION.to_owned(),
        update_available: is_newer(CURRENT_VERSION, &latest_version),
        latest_version,
        release_name: release
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| tag.to_owned()),
        release_url,
        notes: release.body.unwrap_or_default(),
        asset_url: Some(zip.browser_download_url.clone()),
        asset_size: Some(zip.size),
        checksums_url: Some(sums.browser_download_url.clone()),
        source: source.name().to_owned(),
        zip_sha256: github_digest(zip)?,
        sums_sha256: github_digest(sums)?,
        sums_size: sums.size,
    })
}

pub(super) fn release(source: Source, tag: Option<&str>) -> Result<UpdateInfo> {
    let suffix = match tag {
        Some(tag) => {
            paired_version(tag)?;
            format!("/tags/{tag}")
        }
        None => "/latest".to_owned(),
    };
    info(source, fetch(source, &suffix)?, tag)
}

pub(super) fn selected_release(tag: &str) -> Result<UpdateInfo> {
    ensure!(
        paired_version(tag)? != parse_semver(CURRENT_VERSION).context("Invalid launcher version")?,
        "VODKA v{CURRENT_VERSION} is already installed"
    );
    release(Source::GitHub, Some(tag))
}

fn eligible(source: Source, releases: Vec<GitHubRelease>, current: &str) -> Vec<UpdateInfo> {
    let mut versions = std::collections::BTreeMap::new();
    for release in releases {
        if let Ok(version) = rollback_version(&release.tag_name, current)
            && let Ok(info) = info(source, release, None)
        {
            versions.entry(version).or_insert(info);
        }
    }
    versions.into_values().rev().collect()
}

fn list(source: Source) -> Result<Vec<UpdateInfo>> {
    Ok(eligible(source, fetch(source, "?per_page=100")?, CURRENT_VERSION))
}

pub fn previous_releases() -> Result<Vec<UpdateInfo>> {
    list(Source::GitHub)
}

// The checksum binds the ZIP to the release metadata. Check the
// actual payload as well to catch mislabelled or mixed release artifacts.
pub(super) fn build_stamp(exe: &[u8]) -> Result<&[u8]> {
    ensure!(exe.starts_with(b"MZ"), "Not a VODKA executable");
    let mut stamp = None;
    for (offset, _) in exe.iter().enumerate().filter(|(_, b)| **b == b'V') {
        let Some(id) = exe[offset..]
            .strip_prefix(b"VODKA-BUILD-ID:")
            .and_then(|tail| tail.get(..28))
        else {
            continue;
        };
        if id[..12].iter().all(u8::is_ascii_hexdigit)
            && id[12] == b'-'
            && id[13..27].iter().all(u8::is_ascii_digit)
            && id[27] == b';'
        {
            ensure!(
                stamp.is_none_or(|prev| prev == id),
                "Conflicting VODKA build IDs"
            );
            stamp = Some(id);
        }
    }
    stamp.context("Missing VODKA build ID")
}

// A suffix alone does not prove this is a self-update artifact. The runner
// also carries a build ID, so require the launcher's config filename as well.
pub(super) fn launcher_backup(bytes: &[u8]) -> bool {
    const CONFIG: &[u8] = b"launcher-config.json";
    verify_image(bytes, b"launcher;").is_ok() && build_stamp(bytes).is_ok()
        && bytes.windows(CONFIG.len()).any(|word| word == CONFIG)
}

// A role must be adjacent to this channel marker in a 64-bit executable.
// Keep the role argument separate: the launcher must not embed the complete
// runner marker as a side effect of validating it.
#[inline(never)]
fn verify_image(exe: &[u8], role: &[u8]) -> Result<()> {
    let pe = exe.get(0x3c..0x40).and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes).context("Missing Windows executable header")? as usize;
    let header = exe.get(pe..).and_then(|tail| tail.get(..26)).context("Invalid PE header")?;
    let flags = u16::from_le_bytes([header[22], header[23]]);
    ensure!(exe.starts_with(b"MZ") && pe >= 0x40
        && header.starts_with(b"PE\0\0\x64\x86")
        && flags & 0x2002 == 0x0002 && header[24..26] == [0x0b, 0x02],
        "Expected a Windows x64 executable");
    const CHANNEL: &[u8] = b"VODKA-CHANNEL:RainCherb/vodka-rtx;VODKA-ROLE:";
    ensure!(exe.iter().enumerate().any(|(i, b)| {
        *b == b'V' && exe[i..].strip_prefix(CHANNEL).is_some_and(|tail| tail.starts_with(role))
    }), "Wrong NVIDIA release channel or executable role");
    Ok(())
}

pub(super) fn verify_pair(tag: &str, core: &[u8], launcher: &[u8]) -> Result<()> {
    let version = paired_version(tag)?;
    ensure!(core != launcher, "Launcher and runner must be distinct binaries");
    verify_image(core, b"runner;")?;
    verify_image(launcher, b"launcher;")?;
    ensure!(
        build_stamp(core)? == build_stamp(launcher)?,
        "Launcher and runner builds do not match"
    );
    // Tauri writes both file and product versions in VS_FIXEDFILEINFO.
    // Include its resource key and padding to avoid matching a stray DWORD.
    let ms =
        u32::from(u16::try_from(version.major)?) << 16 | u32::from(u16::try_from(version.minor)?);
    let ls = u32::from(u16::try_from(version.patch)?) << 16;
    let fixed: Vec<u8> = [0xfeef04bd, 0x10000, ms, ls, ms, ls]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let key = b"V\0S\0_\0V\0E\0R\0S\0I\0O\0N\0_\0I\0N\0F\0O\0\0\0\0\0";
    ensure!(
        launcher.iter().enumerate().any(|(i, byte)| *byte == 0xbd
            && launcher[..i].ends_with(key)
            && launcher[i..].starts_with(&fixed)),
        "Downloaded launcher does not report version {tag}"
    );
    Ok(())
}

#[cfg(test)]
pub(super) fn fixture_exe(launcher: bool, tag: &str) -> Vec<u8> {
    let mut exe = vec![0u8; 128];
    exe[..2].copy_from_slice(b"MZ");
    exe[0x3c] = 64;
    exe[64..70].copy_from_slice(b"PE\0\0\x64\x86");
    exe[64 + 22] = 2;
    exe[64 + 24..64 + 26].copy_from_slice(&[0x0b, 0x02]);
    exe.extend_from_slice(b"VODKA-BUILD-ID:0123456789ab-20261215012030;");
    exe.extend_from_slice(b"VODKA-CHANNEL:RainCherb/vodka-rtx;VODKA-ROLE:");
    if launcher {
        exe.extend_from_slice(b"launcher;");
        let version = parse_semver(tag).unwrap();
        let ms = (version.major as u32) << 16 | version.minor as u32;
        let ls = (version.patch as u32) << 16;
        for c in "VS_VERSION_INFO\0\0".encode_utf16() {
            exe.extend(c.to_le_bytes());
        }
        for word in [0xfeef04bdu32, 0x10000, ms, ls, ms, ls] {
            exe.extend(word.to_le_bytes());
        }
    } else {
        exe.extend_from_slice(b"runner;");
    }
    exe
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(source: Source, tag: &str) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            name: None,
            body: None,
            html_url: format!("{}/tag/{tag}", source.page()),
            draft: false,
            prerelease: false,
            assets: [ASSET_NAME, CHECKSUMS_NAME]
                .map(|name| GitHubAsset {
                    name: name.into(),
                    size: 42,
                    state: "uploaded".into(),
                    digest: Some(format!("sha256:{}", "a".repeat(64))),
                    browser_download_url: format!("{}/download/{tag}/{name}", source.page()),
                })
                .into(),
        }
    }

    // Projected public GitHub responses from after the rename. Retain all
    // asset entries, including the unrelated source ZIP, but no profile data.
    const REPOSITORY: &str = include_str!("fixtures/repository.json");
    const FIRST_RELEASE: &str = include_str!("fixtures/release-v0.8.0.json");

    #[test]
    fn renamed_repository_keeps_the_original_pair_available_for_rollback() {
        let source = Source::GitHub;
        assert_eq!(source.repository_api(), "https://api.github.com/repositories/1497128153");
        serde_json::from_str::<GitHubRepository>(REPOSITORY).unwrap().verify().unwrap();
        let release = serde_json::from_str(FIRST_RELEASE).unwrap();
        let records = eligible(source, vec![release], "0.8.1");
        assert_eq!(records.len(), 1);
        let old = &records[0];
        assert_eq!(old.latest_version, "0.8.0");
        assert!(!old.update_available);
        assert!(canonical_asset("0.8.0", ASSET_NAME, old.asset_url.as_deref().unwrap()));
        assert!(canonical_asset("0.8.0", CHECKSUMS_NAME, old.checksums_url.as_deref().unwrap()));
        assert_eq!(old.asset_size, Some(22_576_755));
        let sidecar = format!("{}  {ASSET_NAME}\n", old.zip_sha256);
        validate_checksum_sidecar(old, &sidecar).unwrap();
    }

    #[test]
    #[ignore = "Set VODKA_TEST_V080_ZIP to the original GitHub v0.8.0 portable ZIP next to its SHA256SUMS.txt"]
    fn original_archive_matches_the_renamed_release_and_still_unpacks() -> Result<()> {
        let path = PathBuf::from(std::env::var_os("VODKA_TEST_V080_ZIP").context("Missing ZIP path")?);
        let release = serde_json::from_str(FIRST_RELEASE)?;
        let old = info(Source::GitHub, release, Some("v0.8.0"))?;
        let text = fs::read_to_string(path.with_file_name(CHECKSUMS_NAME))?;
        validate_checksum_sidecar(&old, &text)?;
        let mut zip = File::open(&path)?;
        assert_eq!(Some(zip.metadata()?.len()), old.asset_size);
        let mut hash = Sha256::new();
        std::io::copy(&mut zip, &mut hash)?;
        assert_eq!(format!("{:x}", hash.finalize()), old.zip_sha256);
        assert_eq!(shader_inventory(File::open(&path)?)?.len(), 182);
        assert!(install::unpack(File::open(path)?, Some("v0.8.0"))?.paired);
        Ok(())
    }

    #[test]
    fn reject_transfers_name_reuse_old_urls_and_lookalikes() {
        use serde_json::{Value, json};
        for (field, wrong) in [
            ("/id", json!(REPOSITORY_ID + 1)),
            ("/owner/id", json!(OWNER_ID + 1)),
            ("/owner/login", json!("RainCherb-alt")),
            ("/full_name", json!("RainCherb/vodka-rtx")),
            ("/full_name", json!("other/VODKA-0.8-NVIDIA-ver")),
            ("/full_name", json!("RainCherb/VODKA-0.8-NVIDIA-ver-2")),
            ("/html_url", json!(format!("https://github.com.invalid/{REPO}"))),
            ("/private", json!(true)),
            ("/fork", json!(true)),
            ("/owner", Value::Null),
        ] {
            let mut repo: Value = serde_json::from_str(REPOSITORY).unwrap();
            *repo.pointer_mut(field).unwrap() = wrong;
            assert!(!serde_json::from_value::<GitHubRepository>(repo)
                .is_ok_and(|r| r.verify().is_ok()), "{field}");
        }
        for field in ["/html_url", "/assets/0/browser_download_url", "/assets/2/browser_download_url"] {
            let mut release: Value = serde_json::from_str(FIRST_RELEASE).unwrap();
            let url = release.pointer_mut(field).unwrap();
            *url = json!(url.as_str().unwrap().replace(REPO, "RainCherb/vodka-rtx"));
            let release = serde_json::from_value(release).unwrap();
            assert!(info(Source::GitHub, release, Some("v0.8.0")).is_err(), "{field}");
        }
    }

    #[test]
    fn only_canonical_stable_versions_from_the_first_fork_release() {
        for tag in ["0.8.0", "v0.8", "v00.8.0", "V0.8.0", "v0.8.0 ", "v0.8.0/../",
                    "v0.8.0+local", "v0.8.1-beta", "v0.7.99", "v65536.0.0", "v0.8.65536"] {
            assert!(paired_version(tag).is_err(), "{tag}");
            let source = Source::GitHub;
            assert!(info(source, fixture(source, tag), None).is_err(), "{tag}");
        }
        assert!(paired_version("v0.8.0").is_ok());
        assert!(rollback_version("v0.8.0", "0.8.0").is_err());
        assert!(rollback_version("v0.8.0", "0.8.1").is_ok());
    }

    #[test]
    fn install_rejects_unpaired_or_unchanged_tags_before_network_access() {
        for tag in ["v0.7.3", "v0.8.0-rc", "latest", &format!("v{CURRENT_VERSION}")] {
            assert!(selected_release(tag).is_err(), "{tag}");
        }
        let source = Source::GitHub;
        let forward = fixture(source, "v0.101.2");
        assert!(info(source, forward, Some("v0.101.2")).unwrap().update_available);
        let wrong = fixture(source, "v0.101.3");
        assert!(info(source, wrong, Some("v0.101.2")).is_err());
    }

    #[test]
    fn history_excludes_incomplete_drafts_and_duplicates_and_sorts_numerically() {
        let source = Source::GitHub;
        let mut input: Vec<_> = [
            "v0.8.0", "v0.8.10", "v0.8.0", "v0.7.3", "v0.8.1", "v0.8.2", "v0.8.3", "v0.8.4", "v0.8.11",
        ].map(|tag| fixture(source, tag)).into();
        input[4].draft = true;
        input[5].prerelease = true;
        input[6].assets.pop();
        input[7].assets.remove(0);
        assert_eq!(
            eligible(source, input, "0.8.11").into_iter().map(|i| i.latest_version).collect::<Vec<_>>(),
            ["0.8.10", "0.8.0"]
        );
    }

    #[test]
    fn repository_tag_urls_and_digest_fields_must_all_match() {
        let source = Source::GitHub;
        assert_eq!(source.api(), "https://api.github.com/repositories/1497128153/releases");
        let tag = "v0.8.0";
        for mode in 0..10 {
            let mut r = fixture(source, tag);
            match mode {
                0 => r.html_url = r.html_url.replace(REPO, "other/project"),
                1 => r.assets[0].browser_download_url = r.assets[0].browser_download_url.replace(REPO, "other/project"),
                2 => r.assets[1].browser_download_url = r.assets[1].browser_download_url.replace(tag, "v0.8.1"),
                3 => r.assets.push(fixture(source, tag).assets.remove(0)),
                4 => r.assets[0].digest = None,
                5 => r.assets[1].state = "starter".into(),
                6 => r.assets[1].size = 0,
                7 => r.assets[1].name = "sha256sums.txt".into(),
                8 => r.assets[0].digest = Some("sha256:short".into()),
                _ => r.assets[0].size = MAX_RELEASE_ZIP + 1,
            }
            assert!(info(source, r, Some(tag)).is_err(), "{mode}");
        }
    }

    #[test]
    fn sidecar_and_zip_digests_are_bound_to_the_same_api_response() {
        let source = Source::GitHub;
        let mut r = fixture(source, "v0.8.0");
        let text = format!("{}  {ASSET_NAME}\n", "a".repeat(64));
        r.assets[1].size = text.len() as u64;
        r.assets[1].digest = Some(format!("sha256:{:x}", Sha256::digest(text.as_bytes())));
        let mut result = info(source, r, None).unwrap();
        validate_checksum_sidecar(&result, &text).unwrap();
        assert!(validate_checksum_sidecar(&result, &text.to_uppercase()).is_err());
        result.zip_sha256 = "b".repeat(64);
        assert!(validate_checksum_sidecar(&result, &text).is_err());
        let serialized = serde_json::to_value(result).unwrap();
        assert!(serialized.get("zipSha256").is_none());
        assert!(serialized.get("sumsSha256").is_none());
    }

    #[test]
    fn launcher_must_match_tag_core_stamp_channel_and_roles() {
        let core = fixture_exe(false, "v0.8.0");
        let exe = fixture_exe(true, "v0.8.0");
        verify_pair("v0.8.0", &core, &exe).unwrap();
        assert!(verify_pair("v0.8.1", &core, &exe).is_err());
        assert!(verify_pair("v0.8.0", &exe, &core).is_err());
        assert!(verify_pair("v0.8.0", &exe, &exe).is_err());
        for pos in [0, 60, 64, 68, 86, 88, 144, core.len() - 12, core.len() - 1] {
            let mut bad = core.clone();
            bad[pos] ^= 0x02;
            assert!(verify_pair("v0.8.0", &bad, &exe).is_err(), "{pos}");
        }
        assert!(build_stamp(b"MZ...VODKA-BUILD-ID:dev;").is_err());
    }

    #[test]
    fn missing_or_null_title_and_notes_use_the_release_tag() {
        for nullable in [false, true] {
            let mut json = serde_json::json!({
                "tag_name":"v0.8.0", "draft":false, "prerelease":false,
                "html_url":"https://github.com/RainCherb/VODKA-0.8-NVIDIA-ver/releases/tag/v0.8.0"
            });
            if nullable {
                json["name"] = serde_json::Value::Null;
                json["body"] = serde_json::Value::Null;
            }
            let mut release: GitHubRelease = serde_json::from_value(json).unwrap();
            release.assets = fixture(Source::GitHub, "v0.8.0").assets;
            let result = info(Source::GitHub, release, None).unwrap();
            assert_eq!(result.release_name, "v0.8.0");
            assert_eq!(result.notes, "");
        }
    }

    #[test]
    #[ignore = "Live read-only request to the public NVIDIA release channel"]
    fn public_channel_matches_the_exact_tag() {
        let current = check().unwrap();
        let exact = release(Source::GitHub, Some(&format!("v{}", current.latest_version))).unwrap();
        assert_eq!(current.asset_url, exact.asset_url);
        assert_eq!(current.checksums_url, exact.checksums_url);
        assert_eq!(current.zip_sha256, exact.zip_sha256);
        assert_eq!(current.sums_sha256, exact.sums_sha256);
    }
}
