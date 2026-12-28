//! Optional release notifications and explicit, checksum-verified self updates.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const METADATA_LIMIT: usize = 2 * 1024 * 1024;
const BINARY_LIMIT: usize = 256 * 1024 * 1024;
static NOTICE: LazyLock<RwLock<Option<String>>> = LazyLock::new(|| RwLock::new(None));

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    pub enabled: bool,
    pub check_interval_hours: u64,
    pub repository: String,
    pub assets: BTreeMap<String, String>,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            check_interval_hours: 6,
            repository: "ducks/claux".into(),
            assets: [
                ("linux-x86_64", "claux-linux-x86_64"),
                ("windows-x86_64", "claux-windows-x86_64.exe"),
            ]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        }
    }
}

impl UpdateConfig {
    fn validate(&self) -> Result<()> {
        let parts = self.repository.split('/').collect::<Vec<_>>();
        anyhow::ensure!(
            parts.len() == 2 && parts.iter().all(|p| valid_component(p)),
            "updates.repository must be owner/repository"
        );
        anyhow::ensure!(
            (1..=168).contains(&self.check_interval_hours),
            "updates.check_interval_hours must be between 1 and 168"
        );
        anyhow::ensure!(
            self.assets.values().all(|asset| valid_component(asset)),
            "update asset names must be plain filenames"
        );
        Ok(())
    }

    fn asset(&self) -> Result<&str> {
        let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        anyhow::ensure!(
            !cfg!(target_env = "musl"),
            "No musl release binary; update through your build/package manager"
        );
        self.assets
            .get(&platform)
            .map(String::as_str)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "No release binary for {platform}; update through your build/package manager"
                )
            })
    }

    fn api_url(&self) -> String {
        format!(
            "https://api.github.com/repos/{}/releases/latest",
            self.repository
        )
    }
}

fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn version(value: &str) -> Result<[u64; 3]> {
    let parts = value
        .strip_prefix('v')
        .unwrap_or(value)
        .split('.')
        .collect::<Vec<_>>();
    anyhow::ensure!(
        parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
        "Unsupported release version {value:?}"
    );
    Ok([parts[0].parse()?, parts[1].parse()?, parts[2].parse()?])
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Available {
    tag: String,
    asset: String,
}

impl Available {
    fn notice(&self) -> String {
        format!("Update available: {} · run claux update", self.tag)
    }
    fn url(&self, repository: &str, checksum: bool) -> String {
        format!(
            "https://github.com/{repository}/releases/download/{}/{}{}",
            self.tag,
            self.asset,
            if checksum { ".sha256" } else { "" }
        )
    }
}

fn select_release(release: Release, current: &str, asset: &str) -> Result<Option<Available>> {
    if release.draft || release.prerelease {
        return Ok(None);
    }
    if version(&release.tag_name)? <= version(current)? {
        return Ok(None);
    }
    anyhow::ensure!(
        release.tag_name.starts_with('v'),
        "Release tag must begin with v"
    );
    // The release workflow uploads platforms independently. Do not announce or
    // install this platform until both its binary and checksum are present.
    let binary = release.assets.iter().find(|a| a.name == asset);
    let checksum = release
        .assets
        .iter()
        .any(|a| a.name == format!("{asset}.sha256") && a.size > 0);
    anyhow::ensure!(
        binary.is_some_and(|a| a.size > 0 && a.size <= BINARY_LIMIT as u64) && checksum,
        "Latest release is not ready for this platform (binary/checksum missing)"
    );
    Ok(Some(Available {
        tag: release.tag_name,
        asset: asset.into(),
    }))
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent(concat!("claux/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 || attempt.url().scheme() != "https" {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
        .build()?)
}

async fn download(
    client: &reqwest::Client,
    url: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .timeout(timeout)
        .send()
        .await?
        .error_for_status()?;
    anyhow::ensure!(
        response.status().is_success(),
        "Unexpected redirect from release server"
    );
    if let Some(length) = response.content_length() {
        anyhow::ensure!(
            length <= limit as u64,
            "Release download exceeds size limit"
        );
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len().saturating_add(chunk.len()) <= limit,
            "Release download exceeds size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn check(config: &UpdateConfig, client: &reqwest::Client) -> Result<Option<Available>> {
    config.validate()?;
    let asset = config.asset()?;
    let bytes = download(
        client,
        &config.api_url(),
        METADATA_LIMIT,
        Duration::from_secs(10),
    )
    .await?;
    select_release(serde_json::from_slice(&bytes)?, CURRENT, asset)
}

#[derive(Debug, Serialize, Deserialize)]
struct Cache {
    repository: String,
    asset: String,
    checked_at: u64,
    available: Option<Available>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn cache_dir() -> Result<PathBuf> {
    Ok(dirs::cache_dir()
        .context("No cache directory")?
        .join("claux")
        .join("updates"))
}
fn read_cache(path: &Path) -> Option<Cache> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(64 * 1024).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}
fn cache_fresh(cache: &Cache, config: &UpdateConfig, at: u64) -> bool {
    cache.repository == config.repository
        && config.asset().ok() == Some(cache.asset.as_str())
        && at >= cache.checked_at
        && at - cache.checked_at < config.check_interval_hours * 3600
}
fn store_cache(path: &Path, cache: &Cache) -> Result<()> {
    let parent = path.parent().context("No cache parent")?;
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, cache)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}
fn lock(path: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(path.parent().context("No lock parent")?)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    fs2::FileExt::try_lock_exclusive(&file).context("Another Claux update operation is running")?;
    Ok(file)
}

pub fn notice() -> Option<String> {
    NOTICE.read().ok().and_then(|n| n.clone())
}
fn publish(available: Option<Available>) {
    let message = available
        .filter(|a| {
            version(&a.tag)
                .ok()
                .zip(version(CURRENT).ok())
                .is_some_and(|(a, b)| a > b)
        })
        .map(|a| a.notice());
    if let Ok(mut notice) = NOTICE.write() {
        *notice = message;
    }
}

/// Dropping the interactive invocation aborts its check; no detached updater.
pub struct Background(tokio::task::JoinHandle<()>);
impl Drop for Background {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn development_binary(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == "target")
}

pub fn start(config: &UpdateConfig) -> Option<Background> {
    use std::io::IsTerminal;
    if !config.enabled
        || config.asset().is_err()
        || std::env::var_os("CLAUX_NO_UPDATE_CHECK").is_some()
        || !std::io::stdin().is_terminal()
        || std::env::current_exe()
            .map(|p| development_binary(&p))
            .unwrap_or(true)
    {
        return None;
    }
    let config = config.clone();
    Some(Background(tokio::spawn(async move {
        if let Err(error) = config.validate() {
            tracing::debug!("Update checks disabled: {error}");
            return;
        }
        loop {
            if let Err(error) = refresh(&config).await {
                tracing::debug!("Background update check unavailable: {error}");
            }
            tokio::time::sleep(Duration::from_secs(config.check_interval_hours * 3600)).await;
        }
    })))
}

async fn refresh(config: &UpdateConfig) -> Result<()> {
    let dir = cache_dir()?;
    let _lock = lock(&dir.join("check.lock"))?;
    let path = dir.join("latest.json");
    let previous = read_cache(&path);
    if let Some(cache) = previous.as_ref().filter(|c| cache_fresh(c, config, now())) {
        publish(cache.available.clone());
        return Ok(());
    }
    // Record failures too, so repeated launches cannot hammer the release API
    // while offline or rate limited. A manual check always bypasses this cache.
    let result = check(config, &client()?).await;
    let available = match &result {
        Ok(available) => available.clone(),
        Err(_) => previous
            .filter(|c| {
                c.repository == config.repository && config.asset().ok() == Some(c.asset.as_str())
            })
            .and_then(|c| c.available),
    };
    store_cache(
        &path,
        &Cache {
            repository: config.repository.clone(),
            asset: config.asset()?.into(),
            checked_at: now(),
            available: available.clone(),
        },
    )?;
    publish(available);
    result?;
    Ok(())
}

fn verify_checksum(bytes: &[u8], manifest: &[u8], asset: &str) -> Result<()> {
    let text = std::str::from_utf8(manifest)?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let fields = lines
        .next()
        .context("Empty release checksum")?
        .split_whitespace()
        .collect::<Vec<_>>();
    anyhow::ensure!(
        lines.next().is_none() && fields.len() == 2 && fields[1].trim_start_matches('*') == asset,
        "Checksum does not identify the selected release asset"
    );
    anyhow::ensure!(
        fields[0].len() == 64 && fields[0].bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid SHA-256 checksum"
    );
    anyhow::ensure!(
        format!("{:x}", Sha256::digest(bytes)).eq_ignore_ascii_case(fields[0]),
        "Release checksum mismatch; installed executable was not changed"
    );
    Ok(())
}

fn installable(path: &Path) -> Result<()> {
    anyhow::ensure!(!development_binary(path), "This is a development build; rebuild it or install a release with cargo install claux --force");
    let text = path.to_string_lossy().replace('\\', "/");
    anyhow::ensure!(
        !text.starts_with("/nix/store/")
            && !text.starts_with("/usr/bin/")
            && !text.contains("/Cellar/")
            && !text.contains("/scoop/"),
        "This executable is package-managed; update it with its package manager"
    );
    anyhow::ensure!(path.is_file(), "Current executable is not a regular file");
    Ok(())
}

pub async fn run(config: &UpdateConfig, check_only: bool) -> Result<()> {
    config.validate()?;
    let executable = std::env::current_exe()?.canonicalize()?;
    if !check_only {
        installable(&executable)?;
    }
    let _lock = lock(&cache_dir()?.join("install.lock"))?;
    let client = client()?;
    let Some(available) = check(config, &client).await? else {
        println!("Claux {CURRENT} is up to date.");
        return Ok(());
    };
    if check_only {
        println!("{} (installed: {CURRENT})", available.notice());
        return Ok(());
    }
    println!("Downloading {}…", available.tag);
    let checksum = download(
        &client,
        &available.url(&config.repository, true),
        4096,
        Duration::from_secs(10),
    )
    .await?;
    let binary = download(
        &client,
        &available.url(&config.repository, false),
        BINARY_LIMIT,
        Duration::from_secs(180),
    )
    .await?;
    install_downloaded(&executable, &available, &binary, &checksum, |path| {
        self_replace::self_replace(path)
            .context("Could not replace Claux; check installation directory permissions")
    })
    .await?;
    println!(
        "Installed {}. New launches use it; existing sessions keep running their current version.",
        available.tag
    );
    Ok(())
}

async fn install_downloaded(
    executable: &Path,
    available: &Available,
    binary: &[u8],
    checksum: &[u8],
    replace: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    verify_checksum(binary, checksum, &available.asset)?;
    let mut staged = tempfile::Builder::new()
        .prefix("claux-update-")
        .suffix(if cfg!(windows) { ".exe" } else { "" })
        .tempfile_in(executable.parent().context("No executable directory")?)?;
    staged.write_all(binary)?;
    staged.as_file().sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    let staged = staged.into_temp_path();
    verify_executable(&staged, &available.tag).await?;
    replace(&staged)?;
    Ok(())
}

async fn verify_executable(path: &Path, tag: &str) -> Result<()> {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(path)
        .arg("--version")
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context(
            "Downloaded Claux cannot run on this system; existing installation was not changed",
        )?;
    let mut stdout = child
        .stdout
        .take()
        .context("No version output pipe")?
        .take(4096);
    let mut output = Vec::new();
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        stdout.read_to_end(&mut output).await?;
        child.wait().await
    })
    .await
    .context("Downloaded Claux version check timed out")??;
    anyhow::ensure!(
        status.success(),
        "Downloaded Claux failed its version check; existing installation was not changed"
    );
    let text = std::str::from_utf8(&output)?.trim();
    let expected = format!("claux {}", tag.trim_start_matches('v'));
    anyhow::ensure!(text == expected, "Downloaded executable reports an unexpected version; existing installation was not changed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            assets: vec![
                Asset {
                    name: "claux-test".into(),
                    size: 10,
                },
                Asset {
                    name: "claux-test.sha256".into(),
                    size: 77,
                },
            ],
        }
    }

    #[test]
    fn default_assets_match_release_binaries() {
        let assets = UpdateConfig::default().assets;
        assert_eq!(assets.len(), 2);
        assert_eq!(assets["linux-x86_64"], "claux-linux-x86_64");
        assert_eq!(assets["windows-x86_64"], "claux-windows-x86_64.exe");
    }

    #[tokio::test]
    async fn missing_platform_reports_local_update_instructions_before_download() {
        let mut config = UpdateConfig::default();
        config.assets.clear();
        let expected = config.asset().unwrap_err().to_string();
        let result = check(&config, &client().unwrap()).await;
        assert_eq!(result.err().unwrap().to_string(), expected);
    }

    #[test]
    fn releases_require_newer_stable_version_and_complete_platform_assets() {
        assert!(version("20261209.0.10").unwrap() > version("v20261209.0.9").unwrap());
        assert!(version("20261210.0.0").unwrap() > version("20261209.0.99").unwrap());
        for bad in ["latest", "v1.0", "v1.0.0-rc1", "v1.0.0\n"] {
            assert!(version(bad).is_err());
        }
        assert!(
            select_release(release("v20261209.0.10"), "20261209.0.9", "claux-test")
                .unwrap()
                .is_some()
        );
        for tag in ["v20261209.0.9", "v20261208.0.0"] {
            assert!(select_release(release(tag), "20261209.0.9", "claux-test")
                .unwrap()
                .is_none());
        }
        let mut r = release("v20261210.0.0");
        r.prerelease = true;
        assert!(select_release(r, CURRENT, "claux-test").unwrap().is_none());
        let mut r = release("v20261210.0.0");
        r.draft = true;
        assert!(select_release(r, CURRENT, "claux-test").unwrap().is_none());
        let mut r = release("v20991210.0.0");
        r.assets.pop();
        assert!(select_release(r, CURRENT, "claux-test").is_err());
        assert!(select_release(release("v20991210.0.0"), CURRENT, "other-platform").is_err());
    }

    fn manifest(bytes: &[u8]) -> Vec<u8> {
        format!("{:x}  claux-test\n", Sha256::digest(bytes)).into_bytes()
    }

    #[test]
    fn checksums_reject_corruption_and_wrong_assets() {
        let bytes = b"executable";
        let checksum = manifest(bytes);
        verify_checksum(bytes, &checksum, "claux-test").unwrap();
        assert!(verify_checksum(b"corrupted", &checksum, "claux-test").is_err());
        assert!(verify_checksum(bytes, &checksum, "wrong-asset").is_err());
        assert!(verify_checksum(bytes, b"", "claux-test").is_err());
        let mut duplicate = checksum.clone();
        duplicate.extend(&checksum);
        assert!(verify_checksum(bytes, &duplicate, "claux-test").is_err());
    }

    #[test]
    fn configuration_and_cache_are_bounded_and_source_specific() {
        let config = UpdateConfig::default();
        config.validate().unwrap();
        for repository in ["../repo", "owner/repo/extra", "owner/repo?token=x"] {
            let mut bad = config.clone();
            bad.repository = repository.into();
            assert!(bad.validate().is_err());
        }
        let mut bad = config.clone();
        bad.check_interval_hours = 0;
        assert!(bad.validate().is_err());
        bad.check_interval_hours = u64::MAX;
        assert!(bad.validate().is_err());
        let Ok(asset) = config.asset() else { return };
        let mut cache = Cache {
            repository: config.repository.clone(),
            asset: asset.into(),
            checked_at: 100,
            available: None,
        };
        assert!(cache_fresh(&cache, &config, 101));
        assert!(!cache_fresh(&cache, &config, 99));
        assert!(!cache_fresh(&cache, &config, 100 + 6 * 3600));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        store_cache(&path, &cache).unwrap();
        cache.checked_at = 200;
        store_cache(&path, &cache).unwrap();
        assert_eq!(read_cache(&path).unwrap().checked_at, 200);
        cache.repository = "other/repo".into();
        assert!(!cache_fresh(&cache, &config, 201));
        cache.repository = config.repository.clone();
        cache.asset = "other-platform".into();
        assert!(!cache_fresh(&cache, &config, 201));
        std::fs::write(&path, "broken").unwrap();
        assert!(read_cache(&path).is_none());
    }

    #[test]
    fn update_lock_excludes_concurrent_installers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("install.lock");
        let first = lock(&path).unwrap();
        assert!(lock(&path).is_err());
        drop(first);
        assert!(lock(&path).is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_download_validation_preserves_installation() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("claux");
        std::fs::write(&installed, "original").unwrap();
        let available = Available {
            tag: "v20991209.0.0".into(),
            asset: "claux-test".into(),
        };
        let good = b"#!/bin/sh\nprintf 'claux 20991209.0.0\\n'\n";
        let wrong = b"#!/bin/sh\nprintf 'claux 1.0.0\\n'\n";
        for (binary, checksum) in [
            (good.as_slice(), manifest(b"bad")),
            (wrong.as_slice(), manifest(wrong)),
            (
                b"invalid executable".as_slice(),
                manifest(b"invalid executable"),
            ),
        ] {
            assert!(
                install_downloaded(&installed, &available, binary, &checksum, |_| panic!(
                    "must not replace"
                ))
                .await
                .is_err()
            );
            assert_eq!(std::fs::read_to_string(&installed).unwrap(), "original");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
        // Exercise staging, executable validation, replacement, and cleanup on
        // a disposable target; never replace the running test binary.
        install_downloaded(&installed, &available, good, &manifest(good), |staged| {
            std::fs::rename(staged, &installed)?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&installed).unwrap(), good);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn download_rejects_http_errors_and_oversized_bodies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for response in [
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nhello",
            "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                let _ = socket.write_all(response.as_bytes()).await;
            });
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            assert!(download(&client, &url, 4, Duration::from_secs(2))
                .await
                .is_err());
            server.await.unwrap();
        }
    }
}
