use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use flate2::bufread::GzDecoder;
use reqwest::{Client, Url};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read, SeekFrom},
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use vibeface_bridge::{platform::privatefs, transport};
use vibeface_control::{DATA_EPOCH, UPDATE_PROTOCOL};

const API: &str = "https://api.github.com/repos/leaperone/vibeface";
const MAX_CANDIDATES: usize = 16;
const MAX_JSON: usize = 4 * 1024 * 1024;
const MAX_ARCHIVE: u64 = 128 * 1024 * 1024;
const MAX_UNPACKED: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const METADATA_READ_TIMEOUT: Duration = Duration::from_secs(30);
const METADATA_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
const METADATA_MAX_ATTEMPTS: usize = 4;
const ARCHIVE_READ_TIMEOUT: Duration = Duration::from_secs(45);
const ARCHIVE_TOTAL_BUDGET: Duration = Duration::from_secs(20 * 60);
const ARCHIVE_MAX_ATTEMPTS: usize = 8;

/// The programs a package carries, named the way this platform names a program.
pub(crate) const PROGRAMS: [&str; 2] = if cfg!(windows) {
    ["vibeface.exe", "vibeface-core.exe"]
} else {
    ["vibeface", "vibeface-core"]
};

/// The script a package carries for running the Node in the background of this account.
pub(crate) const SERVICE_SCRIPT: &str = if cfg!(windows) {
    "scripts/install-node-service.ps1"
} else {
    "scripts/install-node-service.sh"
};

#[derive(ValueEnum, Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Stable,
    Hourly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    pub target: String,
    pub source_commit: String,
    pub archive_url: String,
    pub checksum_url: String,
    pub archive_size: u64,
    pub core_pin: Pin,
    pub app_pin: Pin,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Deserialize)]
struct GitObject {
    sha: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct ObjectResponse {
    object: GitObject,
}

#[derive(Deserialize)]
struct TagRef {
    #[serde(rename = "ref")]
    name: String,
}

/// Find a newer official release in the selected channel without running providers.
pub async fn check(channel: Channel) -> Result<Option<Release>> {
    let transport = UpdateTransport::new().await?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let refs: Vec<TagRef> =
        get_json(&transport, &format!("{API}/git/matching-refs/tags/cli-v")).await?;
    let candidates = candidate_tags(&refs, channel, &current);
    let bounded = candidates.len() > MAX_CANDIDATES;
    for (version, tag) in candidates.into_iter().take(MAX_CANDIDATES) {
        let Some(release) =
            get_optional_json::<GithubRelease>(&transport, &format!("{API}/releases/tags/{tag}"))
                .await?
        else {
            continue;
        };
        ensure!(
            release.tag_name == tag,
            "release lookup returned a different tag"
        );
        if release.draft || release.prerelease != (channel == Channel::Hourly) {
            continue;
        }
        if let Some(release) = resolve_release(&transport, release, version).await? {
            return Ok(Some(release));
        }
    }
    ensure!(
        !bounded,
        "none of the {MAX_CANDIDATES} newest candidate releases is complete; cannot confirm the latest release"
    );
    Ok(None)
}

fn candidate_tags(refs: &[TagRef], channel: Channel, current: &Version) -> Vec<(Version, String)> {
    let mut candidates: Vec<_> = refs
        .iter()
        .filter_map(|item| item.name.strip_prefix("refs/tags/"))
        .filter_map(|tag| Some((channel_version(tag, channel)?, tag.to_owned())))
        .filter(|(version, _)| version > current)
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates
}

fn channel_version(tag: &str, channel: Channel) -> Option<Version> {
    let version = Version::parse(tag.strip_prefix("cli-v")?).ok()?;
    if !version.build.is_empty() || format!("cli-v{version}") != tag {
        return None;
    }
    match channel {
        Channel::Stable if version.pre.is_empty() => Some(version),
        Channel::Hourly => {
            let (label, stamp) = version.pre.as_str().split_once('.')?;
            if label != "hourly" || !valid_hourly_stamp(stamp) {
                return None;
            }
            Some(version)
        }
        _ => None,
    }
}

fn valid_hourly_stamp(stamp: &str) -> bool {
    stamp.len() == 14
        && stamp.bytes().all(|byte| byte.is_ascii_digit())
        && valid_date(&stamp[..8])
        && stamp[8..10].parse::<u8>().is_ok_and(|hour| hour <= 23)
        && stamp[10..12].parse::<u8>().is_ok_and(|minute| minute <= 59)
        && stamp[12..14].parse::<u8>().is_ok_and(|second| second <= 59)
}

fn valid_date(date: &str) -> bool {
    if date.len() != 8 || !date.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let year = date[..4].parse::<u32>().unwrap_or(0);
    let month = date[4..6].parse::<usize>().unwrap_or(0);
    let day = date[6..].parse::<u32>().unwrap_or(0);
    if year == 0 || !(1..=12).contains(&month) {
        return false;
    }
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    (1..=days[month - 1]).contains(&day)
}

fn host_target() -> Result<&'static str> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        ("aarch64", "linux") => Ok("aarch64-unknown-linux-gnu"),
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        ("x86_64", "windows") => Ok("x86_64-pc-windows-msvc"),
        _ => bail!("updates are not available for this platform"),
    }
}

async fn resolve_release(
    client: &UpdateTransport,
    release: GithubRelease,
    version: Version,
) -> Result<Option<Release>> {
    let target = host_target()?;
    let name = format!("vibeface-{version}-{target}.tar.gz");
    let Some(marker_asset) = optional_unique_asset(&release.assets, "release.json")? else {
        return Ok(None);
    };
    ensure!(
        marker_asset.size <= 1024 * 1024,
        "release completion manifest exceeds limit"
    );
    let manifest_url = asset_url(&release.tag_name, "release.json");
    ensure!(
        marker_asset.browser_download_url == manifest_url,
        "unexpected completion manifest URL"
    );
    let Some(body) = get_optional_bytes(client, &manifest_url, 1024 * 1024)
        .await
        .context("fetch release completion manifest")?
    else {
        return Ok(None);
    };
    let manifest = parse_completion_manifest(&body, &release.tag_name, &version)?;
    let asset = optional_unique_asset(&release.assets, &name)?
        .context("complete release is missing target archive")?;
    let checksum = optional_unique_asset(&release.assets, &format!("{name}.sha256"))?
        .context("complete release is missing target checksum")?;
    let source_commit = tag_commit(client, &release.tag_name).await?;
    ensure!(
        source_commit == manifest.source_commit,
        "completion manifest source does not match the release tag"
    );
    let (archive_record, checksum_record) = manifest_target_pair(&manifest, &name)?;
    ensure!(
        archive_record.size == asset.size && checksum_record.size == checksum.size,
        "completion manifest target asset metadata mismatch"
    );
    ensure!(
        (1..=MAX_ARCHIVE).contains(&asset.size),
        "release archive size exceeds limit"
    );
    ensure!(
        (1..=4096).contains(&checksum.size),
        "release checksum size exceeds limit"
    );
    ensure!(
        asset.browser_download_url == asset_url(&release.tag_name, &name),
        "unexpected release archive URL"
    );
    ensure!(
        checksum.browser_download_url == asset_url(&release.tag_name, &format!("{name}.sha256")),
        "unexpected release checksum URL"
    );
    let checksum_body = get_bytes(client, &checksum.browser_download_url, 4096).await?;
    ensure!(
        hex::encode(Sha256::digest(&checksum_body)) == checksum_record.sha256,
        "completion manifest checksum asset digest mismatch"
    );
    ensure!(
        checksum_digest(&checksum_body, &name)? == hex::decode(&archive_record.sha256)?,
        "completion manifest archive digest differs from checksum"
    );
    Ok(Some(Release {
        version,
        tag: release.tag_name,
        target: target.to_owned(),
        source_commit,
        archive_url: asset.browser_download_url.clone(),
        checksum_url: checksum.browser_download_url.clone(),
        archive_size: asset.size,
        core_pin: manifest.dependencies.core,
        app_pin: manifest.dependencies.app,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionManifest {
    app: String,
    version: String,
    tag: String,
    source_commit: String,
    channel: String,
    schema: u32,
    assets: Vec<CompletionAsset>,
    contracts: Contracts,
    dependencies: Dependencies,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contracts {
    data_epoch: u32,
    update_protocol: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependencies {
    core: Pin,
    app: Pin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    tag: String,
    version: String,
    source_commit: String,
    manifest_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionAsset {
    name: String,
    size: u64,
    sha256: String,
}

fn valid_pin(pin: &Pin, component: &str) -> bool {
    let Ok(version) = Version::parse(&pin.version) else {
        return false;
    };
    let prerelease = version.pre.as_str();
    let valid_prerelease = prerelease.is_empty()
        || prerelease
            .strip_prefix("rc.")
            .is_some_and(|number| number.parse::<u64>().is_ok_and(|number| number > 0))
        || prerelease
            .strip_prefix("hourly.")
            .is_some_and(valid_hourly_stamp);
    valid_commit(&pin.source_commit)
        && version.build.is_empty()
        && version.to_string() == pin.version
        && valid_prerelease
        && valid_digest(&pin.manifest_sha256)
        && pin.tag == format!("{component}-v{}", pin.version)
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn manifest_target_pair<'a>(
    manifest: &'a CompletionManifest,
    name: &str,
) -> Result<(&'a CompletionAsset, &'a CompletionAsset)> {
    let archive_record = manifest
        .assets
        .iter()
        .find(|item| item.name == name)
        .context("completion manifest omits target archive")?;
    let checksum_record = manifest
        .assets
        .iter()
        .find(|item| item.name == format!("{name}.sha256"))
        .context("completion manifest omits target checksum")?;
    ensure!(
        manifest
            .assets
            .iter()
            .filter(|item| item.name == name || item.name == format!("{name}.sha256"))
            .count()
            == 2,
        "completion manifest contains duplicate target assets"
    );
    ensure!(
        valid_digest(&archive_record.sha256) && valid_digest(&checksum_record.sha256),
        "completion manifest target asset metadata mismatch"
    );
    Ok((archive_record, checksum_record))
}

fn parse_completion_manifest(
    body: &[u8],
    tag: &str,
    version: &Version,
) -> Result<CompletionManifest> {
    let manifest: CompletionManifest =
        serde_json::from_slice(body).context("decode release completion manifest")?;
    let expected_channel = if version.pre.is_empty() {
        "stable"
    } else {
        "hourly"
    };
    ensure!(
        manifest.app == "cli"
            && manifest.schema == 1
            && manifest.version == version.to_string()
            && manifest.tag == tag
            && manifest.channel == expected_channel
            && valid_commit(&manifest.source_commit)
            && manifest.contracts.data_epoch == DATA_EPOCH
            && manifest.contracts.update_protocol == UPDATE_PROTOCOL
            && valid_pin(&manifest.dependencies.core, "core")
            && valid_pin(&manifest.dependencies.app, "app"),
        "release completion manifest identity mismatch"
    );
    Ok(manifest)
}

fn optional_unique_asset<'a>(assets: &'a [Asset], name: &str) -> Result<Option<&'a Asset>> {
    let mut matches = assets.iter().filter(|asset| asset.name == name);
    let Some(asset) = matches.next() else {
        return Ok(None);
    };
    ensure!(
        matches.next().is_none(),
        "release contains duplicate asset {name}"
    );
    Ok(Some(asset))
}

fn asset_url(tag: &str, name: &str) -> String {
    format!("https://github.com/leaperone/vibeface/releases/download/{tag}/{name}")
}

fn valid_commit(commit: &str) -> bool {
    commit.len() == 40
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

async fn tag_commit(client: &UpdateTransport, tag: &str) -> Result<String> {
    let response: ObjectResponse = get_json(client, &format!("{API}/git/ref/tags/{tag}")).await?;
    let mut object = response.object;
    for _ in 0..8 {
        ensure!(valid_commit(&object.sha), "invalid release tag object SHA");
        match object.kind.as_str() {
            "commit" => return Ok(object.sha),
            "tag" => {
                let response: ObjectResponse =
                    get_json(client, &format!("{API}/git/tags/{}", object.sha)).await?;
                object = response.object;
            }
            _ => bail!("release tag does not point to a commit"),
        }
    }
    bail!("release tag nesting exceeds limit")
}

fn trusted_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && matches!(
            url.host_str(),
            Some(
                "api.github.com"
                    | "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SystemProxy {
    url: String,
    no_proxy: Option<String>,
}

struct UpdateTransport {
    metadata: Client,
    archive: Client,
    direct_metadata: Option<Client>,
    direct_archive: Option<Client>,
    route: &'static str,
    #[cfg(test)]
    allow_loopback: bool,
}

impl UpdateTransport {
    async fn new() -> Result<Self> {
        if has_env_proxy() {
            return Ok(Self {
                metadata: build_client(
                    Some(METADATA_TOTAL_TIMEOUT),
                    METADATA_READ_TIMEOUT,
                    None,
                    false,
                )?,
                archive: build_client(None, ARCHIVE_READ_TIMEOUT, None, false)?,
                direct_metadata: None,
                direct_archive: None,
                route: "env-proxy",
                #[cfg(test)]
                allow_loopback: false,
            });
        }
        if let Some(proxy) = local_system_proxy().await
            && let (Ok(metadata), Ok(archive)) = (
                build_client(
                    Some(METADATA_TOTAL_TIMEOUT),
                    METADATA_READ_TIMEOUT,
                    Some(&proxy),
                    false,
                ),
                build_client(None, ARCHIVE_READ_TIMEOUT, Some(&proxy), false),
            )
        {
            return Ok(Self {
                metadata,
                archive,
                direct_metadata: Some(build_client(
                    Some(METADATA_TOTAL_TIMEOUT),
                    METADATA_READ_TIMEOUT,
                    None,
                    true,
                )?),
                direct_archive: Some(build_client(None, ARCHIVE_READ_TIMEOUT, None, true)?),
                route: "macos-system-proxy",
                #[cfg(test)]
                allow_loopback: false,
            });
        }
        Ok(Self {
            metadata: build_client(
                Some(METADATA_TOTAL_TIMEOUT),
                METADATA_READ_TIMEOUT,
                None,
                false,
            )?,
            archive: build_client(None, ARCHIVE_READ_TIMEOUT, None, false)?,
            direct_metadata: None,
            direct_archive: None,
            route: "direct",
            #[cfg(test)]
            allow_loopback: false,
        })
    }

    #[cfg(test)]
    fn for_loopback_test(read_timeout: Duration) -> Result<Self> {
        let client = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(read_timeout)
            .build()?;
        Ok(Self {
            metadata: client.clone(),
            archive: client,
            direct_metadata: None,
            direct_archive: None,
            route: "test-loopback",
            allow_loopback: true,
        })
    }

    fn url_allowed(&self, url: &Url) -> bool {
        #[cfg(test)]
        if self.allow_loopback
            && url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        {
            return true;
        }
        trusted_url(url)
    }
}

fn has_env_proxy() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|name| {
        std::env::var(name)
            .ok()
            .is_some_and(|value| !value.trim().is_empty())
    })
}

async fn local_system_proxy() -> Option<SystemProxy> {
    #[cfg(target_os = "macos")]
    {
        static PROXY: tokio::sync::OnceCell<Option<SystemProxy>> =
            tokio::sync::OnceCell::const_new();
        PROXY
            .get_or_init(|| async {
                scutil_system_proxy(Path::new("/usr/sbin/scutil"), Duration::from_secs(2)).await
            })
            .await
            .clone()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_scutil_proxy(output: &str) -> Option<SystemProxy> {
    let mut https_enable = false;
    let mut https_host = None;
    let mut https_port = None;
    let mut http_enable = false;
    let mut http_host = None;
    let mut http_port = None;
    let mut in_exceptions = false;
    let mut exceptions = Vec::new();
    for raw in output.lines() {
        let line = raw.trim();
        if in_exceptions {
            if line == "}" {
                in_exceptions = false;
                continue;
            }
            if let Some((_, value)) = line.split_once(':') {
                let value = value.trim();
                if !value.is_empty() {
                    exceptions.push(value.to_owned());
                }
            }
            continue;
        }
        if line.starts_with("ExceptionsList") && line.contains('{') {
            in_exceptions = true;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "HTTPSEnable" => https_enable = value == "1",
            "HTTPSProxy" if !value.is_empty() => https_host = Some(value.to_owned()),
            "HTTPSPort" => https_port = value.parse::<u16>().ok().filter(|port| *port > 0),
            "HTTPEnable" => http_enable = value == "1",
            "HTTPProxy" if !value.is_empty() => http_host = Some(value.to_owned()),
            "HTTPPort" => http_port = value.parse::<u16>().ok().filter(|port| *port > 0),
            _ => {}
        }
    }
    let (host, port) = if https_enable {
        (https_host?, https_port?)
    } else if http_enable {
        (http_host?, http_port?)
    } else {
        return None;
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    let no_proxy = if exceptions.is_empty() {
        None
    } else {
        Some(exceptions.join(","))
    };
    Some(SystemProxy {
        url: format!("http://{host}:{port}"),
        no_proxy,
    })
}

#[cfg(target_os = "macos")]
async fn scutil_system_proxy(program: &Path, timeout: Duration) -> Option<SystemProxy> {
    tokio::time::timeout(timeout, async {
        let mut child = tokio::process::Command::new(program)
            .arg("--proxy")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut output = Vec::new();
        child
            .stdout
            .take()?
            .take(64 * 1024)
            .read_to_end(&mut output)
            .await
            .ok()?;
        if !child.wait().await.ok()?.success() {
            return None;
        }
        parse_scutil_proxy(std::str::from_utf8(&output).ok()?)
    })
    .await
    .ok()
    .flatten()
}

fn build_client(
    total_timeout: Option<Duration>,
    read_timeout: Duration,
    proxy: Option<&SystemProxy>,
    no_proxy: bool,
) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(concat!("vibeface/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(read_timeout)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt
                .previous()
                .iter()
                .any(|url| url.host_str() == Some("api.github.com"))
            {
                attempt.error("GitHub API redirects are not permitted")
            } else if attempt.previous().len() >= 5 || !trusted_url(attempt.url()) {
                attempt.error("update redirect is not an approved HTTPS GitHub URL")
            } else {
                attempt.follow()
            }
        }));
    if let Some(timeout) = total_timeout {
        builder = builder.timeout(timeout);
    }
    if no_proxy {
        builder = builder.no_proxy();
    } else if let Some(system) = proxy {
        let mut req_proxy = reqwest::Proxy::https(&system.url)
            .with_context(|| format!("configure macOS system proxy {}", system.url))?;
        if let Some(no_proxy_list) = &system.no_proxy {
            req_proxy = req_proxy.no_proxy(reqwest::NoProxy::from_string(no_proxy_list));
        }
        builder = builder.no_proxy().proxy(req_proxy);
    }
    builder.build().context("create release download client")
}

fn retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::REQUEST_TIMEOUT
            | reqwest::StatusCode::TOO_MANY_REQUESTS
            | reqwest::StatusCode::INTERNAL_SERVER_ERROR
            | reqwest::StatusCode::BAD_GATEWAY
            | reqwest::StatusCode::SERVICE_UNAVAILABLE
            | reqwest::StatusCode::GATEWAY_TIMEOUT
    )
}

fn retry_delay(attempt: usize, response: Option<&reqwest::Response>, base_ms: u64) -> Duration {
    if let Some(seconds) = response
        .and_then(|res| res.headers().get(reqwest::header::RETRY_AFTER))
        .and_then(|val| val.to_str().ok())
        .and_then(|val| val.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(seconds.clamp(1, 10));
    }
    let shift = attempt.min(4) as u32;
    Duration::from_millis((base_ms.saturating_mul(1_u64 << shift)).min(10_000))
}

async fn get_json<T: serde::de::DeserializeOwned>(
    transport: &UpdateTransport,
    url: &str,
) -> Result<T> {
    serde_json::from_slice(&get_bytes(transport, url, MAX_JSON).await?)
        .context("decode GitHub release response")
}

async fn get_optional_json<T: serde::de::DeserializeOwned>(
    transport: &UpdateTransport,
    url: &str,
) -> Result<Option<T>> {
    get_optional_bytes(transport, url, MAX_JSON)
        .await?
        .map(|body| serde_json::from_slice(&body).context("decode GitHub release response"))
        .transpose()
}

async fn send_once(
    client: &Client,
    url: &Url,
    token: Option<&str>,
    implicit: bool,
    range: Option<String>,
) -> std::result::Result<reqwest::Response, reqwest::Error> {
    let mut builder = request(client, url.clone(), token);
    if let Some(range_header) = &range {
        builder = builder.header(reqwest::header::RANGE, range_header);
    }
    let response = builder.send().await.map_err(reqwest::Error::without_url)?;
    if retry_anonymously(url, implicit && token.is_some(), response.status()) {
        drop(response);
        let mut anon = request(client, url.clone(), None);
        if let Some(range_header) = &range {
            anon = anon.header(reqwest::header::RANGE, range_header);
        }
        return anon.send().await.map_err(reqwest::Error::without_url);
    }
    Ok(response)
}

async fn release_response_with_retry(
    transport: &UpdateTransport,
    url: &str,
    allow_not_found: bool,
    retry_base_ms: u64,
) -> Result<reqwest::Response> {
    let url = Url::parse(url)?;
    ensure!(transport.url_allowed(&url), "update URL is not approved");
    let host = url.host_str().unwrap_or("unknown");
    let explicit = std::env::var("GITHUB_TOKEN").ok();
    let implicit = explicit
        .as_ref()
        .is_none_or(|token| token.trim().is_empty());
    let token = github_token(&url, explicit, local_github_token()).await;
    let mut use_direct = false;
    let mut last_error: Option<anyhow::Error> = None;
    for attempt in 0..METADATA_MAX_ATTEMPTS {
        let client = if use_direct {
            transport
                .direct_metadata
                .as_ref()
                .unwrap_or(&transport.metadata)
        } else {
            &transport.metadata
        };
        let route = if use_direct {
            "direct"
        } else {
            transport.route
        };
        match send_once(client, &url, token.as_deref(), implicit, None).await {
            Ok(response) => {
                let status = response.status();
                if allow_not_found && status == reqwest::StatusCode::NOT_FOUND {
                    return Ok(response);
                }
                if status.is_success() {
                    return Ok(response);
                }
                if retryable_status(status) && attempt + 1 < METADATA_MAX_ATTEMPTS {
                    let delay = retry_delay(attempt, Some(&response), retry_base_ms);
                    last_error = Some(anyhow::anyhow!(
                        "fetch official release from {host} via {route} returned HTTP {status}"
                    ));
                    drop(response);
                    tokio::time::sleep(delay).await;
                    continue;
                }
                return response
                    .error_for_status()
                    .map_err(reqwest::Error::without_url)
                    .with_context(|| {
                        format!(
                            "fetch official release from {host} via {route} (attempt {}/{})",
                            attempt + 1,
                            METADATA_MAX_ATTEMPTS
                        )
                    });
            }
            Err(error) => {
                if !use_direct && transport.direct_metadata.is_some() && error.is_connect() {
                    use_direct = true;
                }
                last_error = Some(anyhow::Error::from(error).context(format!(
                    "fetch official release from {host} via {route} (attempt {}/{})",
                    attempt + 1,
                    METADATA_MAX_ATTEMPTS
                )));
                if attempt + 1 < METADATA_MAX_ATTEMPTS {
                    tokio::time::sleep(retry_delay(attempt, None, retry_base_ms)).await;
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("fetch official release from {host} failed")))
}

fn retry_anonymously(url: &Url, implicit_token: bool, status: reqwest::StatusCode) -> bool {
    implicit_token
        && url.host_str() == Some("api.github.com")
        && matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        )
}

async fn github_token(
    url: &Url,
    explicit: Option<String>,
    local: impl std::future::Future<Output = Option<String>>,
) -> Option<String> {
    if url.host_str() != Some("api.github.com") {
        return None;
    }
    match explicit.filter(|token| !token.trim().is_empty()) {
        Some(token) => Some(token),
        None => local.await,
    }
}

async fn local_github_token() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        static TOKEN: tokio::sync::OnceCell<Option<String>> = tokio::sync::OnceCell::const_new();
        TOKEN
            .get_or_init(|| async {
                gh_auth_token(
                    &[
                        Path::new("/opt/homebrew/bin/gh"),
                        Path::new("/usr/local/bin/gh"),
                    ],
                    Duration::from_secs(3),
                )
                .await
            })
            .await
            .clone()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
async fn gh_auth_token(programs: &[&Path], timeout: Duration) -> Option<String> {
    const MAX_TOKEN: usize = 4096;
    tokio::time::timeout(timeout, async {
        for program in programs {
            let Ok(mut child) = tokio::process::Command::new(program)
                .args(["auth", "token", "--hostname", "github.com"])
                .env_remove("GH_TOKEN")
                .env_remove("GITHUB_TOKEN")
                .env("GH_PROMPT_DISABLED", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
            else {
                continue;
            };
            let mut output = zeroize::Zeroizing::new(Vec::new());
            if child
                .stdout
                .take()?
                .take(MAX_TOKEN as u64 + 1)
                .read_to_end(&mut output)
                .await
                .is_err()
                || output.len() > MAX_TOKEN
                || !child
                    .wait()
                    .await
                    .ok()
                    .is_some_and(|status| status.success())
            {
                continue;
            }
            let Some(token) = std::str::from_utf8(&output)
                .ok()
                .map(str::trim)
                .filter(|token| {
                    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic())
                })
            else {
                continue;
            };
            return Some(token.to_owned());
        }
        None
    })
    .await
    .ok()
    .flatten()
}

fn request(client: &Client, url: Url, token: Option<&str>) -> reqwest::RequestBuilder {
    let api = url.host_str() == Some("api.github.com");
    let request = client.get(url);
    match token.filter(|token| api && !token.trim().is_empty()) {
        Some(token) => request.bearer_auth(token),
        None => request,
    }
}

async fn get_bytes(transport: &UpdateTransport, url: &str, limit: usize) -> Result<Vec<u8>> {
    get_bytes_with_backoff(transport, url, limit, 500).await
}

async fn get_bytes_with_backoff(
    transport: &UpdateTransport,
    url: &str,
    limit: usize,
    retry_base_ms: u64,
) -> Result<Vec<u8>> {
    let mut last_error = None;
    for attempt in 0..METADATA_MAX_ATTEMPTS {
        let response = release_response_with_retry(transport, url, false, retry_base_ms).await?;
        match release_body(response, limit).await {
            Ok(body) => return Ok(body),
            Err(error) => {
                if error.to_string().contains("exceeds limit")
                    || attempt + 1 >= METADATA_MAX_ATTEMPTS
                {
                    return Err(error);
                }
                last_error = Some(error);
                tokio::time::sleep(retry_delay(attempt, None, retry_base_ms)).await;
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("read release response failed")))
}

async fn release_body(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    transport::body(response, limit, &mut body)
        .await
        .map_err(|error| match error {
            transport::BodyError::TooLarge => anyhow::anyhow!("release response exceeds limit"),
            transport::BodyError::Read(error) => error.into(),
        })?;
    Ok(body)
}

async fn get_optional_bytes(
    transport: &UpdateTransport,
    url: &str,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    let mut last_error = None;
    for attempt in 0..METADATA_MAX_ATTEMPTS {
        let response = release_response_with_retry(transport, url, true, 500).await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        match release_body(response, limit).await {
            Ok(body) => return Ok(Some(body)),
            Err(error) => {
                if error.to_string().contains("exceeds limit")
                    || attempt + 1 >= METADATA_MAX_ATTEMPTS
                {
                    return Err(error);
                }
                last_error = Some(error);
                tokio::time::sleep(retry_delay(attempt, None, 500)).await;
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("read optional release response failed")))
}

/// Download and verify the complete package, then atomically publish its directory.
pub async fn stage(release: &Release, install_root: &Path) -> Result<PathBuf> {
    validate_release(release)?;
    let transport = UpdateTransport::new().await?;
    ensure!(
        tag_commit(&transport, &release.tag).await? == release.source_commit,
        "release tag changed since update check"
    );
    let name = format!("vibeface-{}-{}", release.version, release.target);
    let archive_name = format!("{name}.tar.gz");
    let checksum = get_bytes(&transport, &release.checksum_url, 4096).await?;
    let digest = checksum_digest(&checksum, &archive_name)?;
    let releases = install_root.join("releases");
    fs::create_dir_all(&releases)?;
    ensure!(
        fs::symlink_metadata(&releases)?.file_type().is_dir(),
        "release directory is not a regular directory"
    );
    let scratch = Scratch::create(&releases)?;
    let archive_path = scratch.0.join("archive.tar.gz");
    download_archive(&transport, release, &archive_path, &digest).await?;
    let unpack_root = scratch.0.clone();
    let expected_name = name.clone();
    let package =
        tokio::task::spawn_blocking(move || unpack(&archive_path, &unpack_root, &expected_name))
            .await??;
    let build = verify_build(&package, release)?;
    #[cfg(target_os = "macos")]
    super::macos::verify_programs(&package).await?;
    verify_binary(&package.join(PROGRAMS[0]), &release.version, "vibeface").await?;
    verify_binary(
        &package.join(PROGRAMS[1]),
        &Version::parse(&build.core_version)?,
        "vibeface-core",
    )
    .await?;
    let destination = releases.join(release.version.to_string());
    match fs::symlink_metadata(&destination) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "installed release path is not a regular directory"
            );
            ensure!(
                tree(&destination)? == tree(&package)?,
                "existing release directory differs from the verified package"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::rename(&package, &destination).context("publish verified release")?;
            File::open(&releases)?.sync_all()?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(destination)
}

fn validate_release(release: &Release) -> Result<()> {
    ensure!(
        valid_pin(&release.core_pin, "core") && valid_pin(&release.app_pin, "app"),
        "invalid release dependency pins"
    );
    let channel = if release.version.pre.is_empty() {
        Channel::Stable
    } else {
        Channel::Hourly
    };
    ensure!(
        channel_version(&release.tag, channel).as_ref() == Some(&release.version),
        "invalid release tag or version"
    );
    ensure!(
        release.target == host_target()?,
        "release target does not match this machine"
    );
    ensure!(
        valid_commit(&release.source_commit),
        "invalid release source commit"
    );
    ensure!(
        (1..=MAX_ARCHIVE).contains(&release.archive_size),
        "release archive size exceeds limit"
    );
    let name = format!("vibeface-{}-{}.tar.gz", release.version, release.target);
    ensure!(
        release.archive_url == asset_url(&release.tag, &name),
        "unexpected release archive URL"
    );
    ensure!(
        release.checksum_url == asset_url(&release.tag, &format!("{name}.sha256")),
        "unexpected release checksum URL"
    );
    Ok(())
}

fn checksum_digest(body: &[u8], expected_name: &str) -> Result<Vec<u8>> {
    let body = std::str::from_utf8(body).context("checksum file is not UTF-8")?;
    let mut lines = body.lines();
    let mut fields = lines.next().unwrap_or_default().split_whitespace();
    let digest = fields.next().unwrap_or_default();
    let filename = fields.next().unwrap_or_default();
    let filename = filename.strip_prefix('*').unwrap_or(filename);
    ensure!(
        fields.next().is_none() && lines.next().is_none(),
        "checksum must contain exactly one entry"
    );
    ensure!(
        filename == expected_name,
        "checksum filename does not match release archive"
    );
    ensure!(
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid SHA256 digest"
    );
    hex::decode(digest).context("decode archive SHA256")
}

fn parse_content_range(header: &str) -> Option<(u64, u64, u64)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    let total = total.trim().parse::<u64>().ok()?;
    (start <= end && end < total).then_some((start, end, total))
}

async fn download_archive(
    transport: &UpdateTransport,
    release: &Release,
    path: &Path,
    expected: &[u8],
) -> Result<()> {
    download_archive_with_policy(
        transport,
        &release.archive_url,
        release.archive_size,
        path,
        expected,
        ARCHIVE_MAX_ATTEMPTS,
        ARCHIVE_TOTAL_BUDGET,
        1_000,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn download_archive_with_policy(
    transport: &UpdateTransport,
    archive_url: &str,
    archive_size: u64,
    path: &Path,
    expected: &[u8],
    max_attempts: usize,
    total_budget: Duration,
    retry_base_ms: u64,
) -> Result<()> {
    let url = Url::parse(archive_url)?;
    ensure!(transport.url_allowed(&url), "update URL is not approved");
    ensure!(
        (1..=MAX_ARCHIVE).contains(&archive_size),
        "release archive size exceeds limit"
    );
    let host = url.host_str().unwrap_or("unknown");
    let mut file = tokio::fs::File::from_std(privatefs::create_new(path)?);
    let mut downloaded = 0_u64;
    let started = Instant::now();
    let deadline = started + total_budget;
    let mut use_direct = false;
    let mut last_error: Option<anyhow::Error> = None;

    for attempt in 0..max_attempts {
        if downloaded == archive_size {
            break;
        }
        if Instant::now() >= deadline {
            last_error = Some(anyhow::anyhow!(
                "release archive download exceeded time budget ({:.0}s, {downloaded}/{archive_size} bytes)",
                started.elapsed().as_secs_f32()
            ));
            break;
        }
        let client = if use_direct {
            transport
                .direct_archive
                .as_ref()
                .unwrap_or(&transport.archive)
        } else {
            &transport.archive
        };
        let route = if use_direct {
            "direct"
        } else {
            transport.route
        };
        let range = (downloaded > 0).then(|| format!("bytes={downloaded}-"));
        let mut response = match send_once(client, &url, None, false, range).await {
            Ok(response) => response,
            Err(error) => {
                if !use_direct && transport.direct_archive.is_some() && error.is_connect() {
                    use_direct = true;
                }
                last_error = Some(anyhow::Error::from(error).context(format!(
                    "download release archive from {host} via {route} (attempt {}/{}, {downloaded}/{archive_size} bytes)",
                    attempt + 1,
                    max_attempts
                )));
                if attempt + 1 < max_attempts {
                    tokio::time::sleep(retry_delay(attempt, None, retry_base_ms)).await;
                }
                continue;
            }
        };

        let status = response.status();
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && downloaded > 0 {
            file.set_len(0).await?;
            file.seek(SeekFrom::Start(0)).await?;
            downloaded = 0;
            last_error = Some(anyhow::anyhow!(
                "archive server returned HTTP 416; restarting from byte 0"
            ));
            if attempt + 1 < max_attempts {
                tokio::time::sleep(retry_delay(attempt, Some(&response), retry_base_ms)).await;
            }
            continue;
        }
        if retryable_status(status) {
            last_error = Some(anyhow::anyhow!(
                "download release archive from {host} via {route} returned HTTP {status} (attempt {}/{}, {downloaded}/{archive_size} bytes)",
                attempt + 1,
                max_attempts
            ));
            if attempt + 1 < max_attempts {
                let delay = retry_delay(attempt, Some(&response), retry_base_ms);
                drop(response);
                tokio::time::sleep(delay).await;
            }
            continue;
        }
        if status == reqwest::StatusCode::PARTIAL_CONTENT {
            ensure!(
                downloaded > 0,
                "release archive returned unexpected 206 Partial Content"
            );
            let content_range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .context("release archive partial response is missing a valid Content-Range")?;
            ensure!(
                content_range.0 == downloaded
                    && content_range.2 == archive_size
                    && content_range.1 + 1 == archive_size,
                "release archive Content-Range does not match expected offset or size"
            );
            let remaining = archive_size - downloaded;
            ensure!(
                response.content_length().is_none_or(|len| len == remaining),
                "release archive partial length changed"
            );
        } else if status == reqwest::StatusCode::OK {
            if downloaded > 0 {
                file.set_len(0).await?;
                file.seek(SeekFrom::Start(0)).await?;
                downloaded = 0;
            }
            ensure!(
                response
                    .content_length()
                    .is_none_or(|size| size == archive_size),
                "release archive length changed"
            );
        } else {
            return response
                .error_for_status()
                .map_err(reqwest::Error::without_url)
                .with_context(|| {
                    format!(
                        "download release archive from {host} via {route} (attempt {}/{})",
                        attempt + 1,
                        max_attempts
                    )
                })
                .map(|_| ());
        }

        let mut stream_failed = false;
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let next = downloaded
                        .checked_add(chunk.len() as u64)
                        .context("release archive size overflow")?;
                    ensure!(
                        next <= archive_size && next <= MAX_ARCHIVE,
                        "release archive exceeds declared size"
                    );
                    file.write_all(&chunk).await?;
                    downloaded = next;
                }
                Ok(None) => break,
                Err(error) => {
                    let error = error.without_url();
                    last_error = Some(anyhow::Error::from(error).context(format!(
                        "read release archive from {host} via {route} (attempt {}/{}, {downloaded}/{archive_size} bytes)",
                        attempt + 1,
                        max_attempts
                    )));
                    stream_failed = true;
                    break;
                }
            }
        }
        file.flush().await?;
        if downloaded == archive_size {
            break;
        }
        if !stream_failed {
            last_error = Some(anyhow::anyhow!(
                "release archive stream ended early from {host} via {route} ({downloaded}/{archive_size} bytes)"
            ));
        }
        if attempt + 1 < max_attempts {
            tokio::time::sleep(retry_delay(attempt, None, retry_base_ms)).await;
        }
    }

    if downloaded != archive_size {
        return Err(last_error.unwrap_or_else(|| {
            anyhow::anyhow!("release archive was truncated ({downloaded}/{archive_size} bytes)")
        }));
    }
    file.sync_all().await?;
    drop(file);

    let hash_path = path.to_path_buf();
    let actual_digest = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let mut reader = File::open(&hash_path)?;
        let mut digest = Sha256::new();
        let mut buf = [0_u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
        }
        Ok(digest.finalize().to_vec())
    })
    .await??;
    ensure!(
        actual_digest.as_slice() == expected,
        "release archive SHA256 mismatch"
    );
    Ok(())
}

/// Opens a package file so this account owns it and anything it shares the installation with
/// can read it, and can run it when the package marked it as a program.
///
/// Unix carries the right to run in the file's own mode, so it is set here. Windows carries it
/// in the name, which `manifest` checks, and carries access in the rules a new file inherits
/// from the installation root, which `installed` requires to be a directory of this account.
fn readable_file(path: &Path, executable: bool) -> Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        Ok(fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(if executable { 0o755 } else { 0o644 })
            .open(path)?)
    }
    #[cfg(windows)]
    {
        let _ = executable;
        Ok(fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?)
    }
}

/// Gives a package directory the same access its files get.
fn readable_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(windows)]
    {
        let _ = path;
    }
    Ok(())
}

struct Scratch(PathBuf);

impl Scratch {
    fn create(parent: &Path) -> Result<Self> {
        let path = parent.join(format!(".staging-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn unpack(archive: &Path, destination: &Path, root_name: &str) -> Result<PathBuf> {
    let reader = GzDecoder::new(BufReader::new(File::open(archive)?)).take(MAX_UNPACKED + 1);
    let mut archive = tar::Archive::new(reader);
    let mut seen = HashSet::new();
    let mut total = 0_u64;
    for item in archive.entries()? {
        let mut entry = item.context("read package archive entry")?;
        ensure!(seen.len() < MAX_ENTRIES, "package has too many entries");
        let bytes = entry.path_bytes();
        let raw = std::str::from_utf8(&bytes).context("package path is not UTF-8")?;
        ensure!(
            !raw.contains('\\') && !raw.contains('\0'),
            "invalid package path"
        );
        ensure!(
            raw.trim_end_matches('/')
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..")),
            "noncanonical package path"
        );
        let path = Path::new(raw);
        ensure!(
            path.components()
                .all(|part| matches!(part, Component::Normal(_))),
            "unsafe package path"
        );
        ensure!(
            path.components()
                .next()
                .is_some_and(|part| part.as_os_str() == root_name),
            "unexpected package root"
        );
        let relative = path.to_path_buf();
        ensure!(seen.insert(relative.clone()), "duplicate package path");
        let kind = entry.header().entry_type();
        ensure!(
            kind == tar::EntryType::Regular || kind == tar::EntryType::Directory,
            "package contains a link or unsupported entry"
        );
        ensure!(
            entry.header().link_name()?.is_none(),
            "package entry contains a link target"
        );
        let size = entry.header().size()?;
        total = total.checked_add(size).context("package size overflow")?;
        ensure!(total <= MAX_UNPACKED, "unpacked package exceeds limit");
        let output = destination.join(&relative);
        if kind == tar::EntryType::Directory {
            ensure!(size == 0, "package directory has content");
            fs::create_dir_all(&output)?;
            readable_dir(&output)?;
        } else {
            ensure!(
                relative.components().count() > 1,
                "package root must be a directory"
            );
            fs::create_dir_all(output.parent().context("package entry has no parent")?)?;
            let mut file = readable_file(&output, entry.header().mode()? & 0o111 != 0)?;
            ensure!(
                std::io::copy(&mut entry, &mut file)? == size,
                "truncated package file"
            );
            file.sync_all()?;
        }
    }
    // Drain gzip to check its trailer and reject compressed trailing tar data.
    let mut reader = archive.into_inner();
    let mut tail = [0_u8; 8192];
    loop {
        let count = reader.read(&mut tail)?;
        if count == 0 {
            break;
        }
        ensure!(
            tail[..count].iter().all(|byte| *byte == 0),
            "invalid archive trailer"
        );
    }
    ensure!(reader.limit() > 0, "unpacked archive exceeds limit");
    ensure!(
        reader.into_inner().into_inner().fill_buf()?.is_empty(),
        "archive contains trailing compressed data"
    );
    let root = destination.join(root_name);
    ensure!(root.is_dir(), "package root is missing");
    Ok(root)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildInfo {
    pub(super) core_version: String,
    core_source_commit: String,
    app_version: String,
    app_source_commit: String,
    pub(crate) version: String,
    pub(crate) source_commit: String,
    target: String,
    pub(super) update_protocol: u32,
    pub(super) data_epoch: u32,
}

impl BuildInfo {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.update_protocol == UPDATE_PROTOCOL && self.data_epoch == DATA_EPOCH,
            "package does not support the current update protocol and data epoch"
        );
        for component in [&self.core_version, &self.app_version] {
            Version::parse(component).context("invalid component version")?;
        }
        ensure!(
            valid_commit(&self.source_commit)
                && valid_commit(&self.core_source_commit)
                && valid_commit(&self.app_source_commit),
            "invalid component source commit"
        );
        Ok(())
    }
}

/// Verify an already-bundled package using the same sealed file list as release installs.
/// This never downloads or modifies the source package.
pub(crate) fn verify_sealed_package(
    package: &Path,
    expected_version: &str,
    expected_target: &str,
) -> Result<BuildInfo> {
    let build = verify_sealed_contents(package, expected_target)?;
    ensure!(
        build.version == expected_version,
        "bundled package version differs from this CLI"
    );
    Ok(build)
}

pub(crate) fn verify_sealed_contents(package: &Path, expected_target: &str) -> Result<BuildInfo> {
    let metadata = fs::symlink_metadata(package.join("BUILD-INFO.json"))?;
    ensure!(
        metadata.file_type().is_file() && metadata.len() <= 4096,
        "invalid BUILD-INFO"
    );
    let entries = tree(package)?;
    let checksums = fs::read_to_string(package.join("FILES.sha256"))?;
    ensure!(
        checksums.len() <= 1024 * 1024,
        "file checksums exceed limit"
    );
    let mut declared = BTreeMap::new();
    for line in checksums.lines() {
        let (hash, name) = line.split_once("  ").context("invalid file checksum")?;
        ensure!(name != "FILES.sha256", "self-referencing checksum");
        ensure!(
            declared
                .insert(PathBuf::from(name), hash.to_owned())
                .is_none(),
            "duplicate file checksum"
        );
    }
    let actual: BTreeMap<_, _> = entries
        .iter()
        .filter_map(|(name, entry)| match entry {
            TreeEntry::File { sha256, .. } if name != Path::new("FILES.sha256") => Some((
                name.clone(),
                sha256
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
            )),
            _ => None,
        })
        .collect();
    ensure!(declared == actual, "package file checksums differ");
    let build: BuildInfo = serde_json::from_slice(&fs::read(package.join("BUILD-INFO.json"))?)
        .context("invalid package manifest")?;
    build.validate()?;
    ensure!(
        build.target == expected_target,
        "bundled package target differs from this host"
    );
    Ok(build)
}

pub(crate) fn same_package_bytes(left: &Path, right: &Path) -> Result<bool> {
    Ok(tree(left)? == tree(right)?)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommittedRelease {
    data_dir: PathBuf,
    device_id: String,
    package_digest: String,
}

/// Only a confirmed, sealed candidate grants permission to remove an unchanged package later.
pub(super) fn retain_committed(
    root: &Path,
    data: &Path,
    device_id: &str,
    previous: &Path,
    candidate: &Path,
) -> Result<()> {
    super::owned_directory(root)?;
    super::owned_directory(data)?;
    let releases = root.join("releases");
    super::owned_directory(&releases)?;
    let journal_exists = || -> std::io::Result<bool> {
        match fs::symlink_metadata(data.join("update-pending.json")) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    };
    ensure!(
        !journal_exists()?,
        "an activation journal still references this Node's releases"
    );
    let current = super::installed(root)?;
    ensure!(
        current == candidate,
        "committed package is no longer current"
    );
    let receipt = |package: &Path| -> Result<PathBuf> {
        let name = package
            .file_name()
            .and_then(|name| name.to_str())
            .context("release directory has no version")?;
        ensure!(
            package.parent() == Some(releases.as_path())
                && Version::parse(name)?.to_string() == name,
            "release is outside the updater namespace"
        );
        Ok(releases.join(format!(".updater-{name}.json")))
    };
    let package_digest = |package: &Path| -> Result<String> {
        super::owned_directory(package)?;
        verify_sealed_contents(package, host_target()?)?;
        let contents = tree(package)?;
        ensure!(
            package.file_name().and_then(|name| name.to_str())
                == Some(super::manifest(package)?.version.to_string().as_str()),
            "release directory does not match its package version"
        );
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&contents)?)))
    };
    let path = receipt(candidate)?;
    let record = CommittedRelease {
        data_dir: data.to_path_buf(),
        device_id: device_id.to_owned(),
        package_digest: package_digest(candidate)?,
    };
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let saved: CommittedRelease = serde_json::from_slice(
                &privatefs::read_private_bounded(&path, 4096, "committed release receipt")?,
            )?;
            ensure!(
                saved.data_dir == record.data_dir
                    && saved.device_id == record.device_id
                    && saved.package_digest == record.package_digest,
                "committed release receipt belongs to another package or Node"
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            privatefs::create_durable(&path, &serde_json::to_vec(&record)?)?;
        }
        Err(error) => return Err(error.into()),
    }
    let executable = fs::canonicalize(std::env::current_exe()?)?;
    for entry in fs::read_dir(&releases)? {
        let package = entry?.path();
        if package == current || package == previous || executable.starts_with(&package) {
            continue;
        }
        let Ok(path) = receipt(&package) else {
            continue;
        };
        let Ok(bytes) = privatefs::read_private_bounded(&path, 4096, "committed release receipt")
        else {
            continue;
        };
        let Ok(saved) = serde_json::from_slice::<CommittedRelease>(&bytes) else {
            continue;
        };
        if saved.data_dir != data
            || saved.device_id != device_id
            || package_digest(&package).ok().as_ref() != Some(&saved.package_digest)
        {
            continue;
        }
        ensure!(
            super::installed(root)? == current && !journal_exists()?,
            "the active release changed during retention"
        );
        fs::remove_dir_all(&package)?;
        fs::remove_file(path)?;
        privatefs::sync_dir(&releases)?;
    }
    Ok(())
}

fn verify_build(package: &Path, release: &Release) -> Result<BuildInfo> {
    let build = verify_sealed_contents(package, &release.target)?;
    ensure!(
        build.version == release.version.to_string()
            && build.target == release.target
            && build.source_commit == release.source_commit,
        "package build identity does not match the official release tag"
    );
    ensure!(
        valid_commit(&build.core_source_commit) && valid_commit(&build.app_source_commit),
        "invalid component identity"
    );
    {
        let core = &release.core_pin;
        let app = &release.app_pin;
        ensure!(
            build.core_version == core.version && build.core_source_commit == core.source_commit,
            "Core BuildInfo does not match manifest pin"
        );
        ensure!(
            build.app_version == app.version && build.app_source_commit == app.source_commit,
            "App BuildInfo does not match manifest pin"
        );
    }
    for file in [
        PROGRAMS[0],
        PROGRAMS[1],
        "README.md",
        "RUNTIME-REQUIREMENTS.md",
        SERVICE_SCRIPT,
        "docs/node.md",
        "docs/releasing.md",
    ] {
        ensure!(
            fs::symlink_metadata(package.join(file))?
                .file_type()
                .is_file(),
            "package is missing required file {file}"
        );
    }
    for binary in PROGRAMS {
        ensure!(
            privatefs::is_executable(&package.join(binary)),
            "package binary is not a program this account can run: {binary}"
        );
    }
    let web = fs::symlink_metadata(package.join("web"))?;
    ensure!(
        web.is_dir()
            && !web.file_type().is_symlink()
            && fs::read_dir(package.join("web"))?.next().is_some(),
        "package web directory is missing or empty"
    );
    Ok(build)
}

async fn verify_binary(binary: &Path, version: &Version, name: &str) -> Result<()> {
    let mut child = tokio::process::Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("run packaged binary version check")?;
    let output = tokio::time::timeout(Duration::from_secs(10), async {
        let mut output = Vec::new();
        child
            .stdout
            .take()
            .context("packaged binary has no stdout")?
            .take(1025)
            .read_to_end(&mut output)
            .await?;
        ensure!(
            output.len() <= 1024,
            "packaged binary version output exceeds limit"
        );
        ensure!(
            child.wait().await?.success(),
            "packaged binary version check failed"
        );
        Ok::<_, anyhow::Error>(output)
    })
    .await
    .context("packaged binary version check timed out")??;
    ensure!(
        std::str::from_utf8(&output)?.trim_end() == format!("{name} {version}"),
        "packaged binary version does not match release"
    );
    Ok(())
}

#[derive(PartialEq, Eq, Serialize)]
enum TreeEntry {
    Directory,
    File {
        size: u64,
        executable: bool,
        sha256: Vec<u8>,
    },
}

fn tree(root: &Path) -> Result<BTreeMap<PathBuf, TreeEntry>> {
    let mut result = BTreeMap::new();
    let mut pending = vec![PathBuf::new()];
    let mut size = 0_u64;
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let relative = relative.join(entry.file_name());
            ensure!(
                result.len() < MAX_ENTRIES,
                "existing release contains too many entries"
            );
            let metadata = entry.path().symlink_metadata()?;
            let kind = if metadata.file_type().is_dir() {
                pending.push(relative.clone());
                TreeEntry::Directory
            } else {
                ensure!(
                    metadata.file_type().is_file(),
                    "existing release contains a link or unsupported file"
                );
                size = size
                    .checked_add(metadata.len())
                    .context("existing release size overflow")?;
                ensure!(size <= MAX_UNPACKED, "existing release exceeds size limit");
                let mut file = File::open(entry.path())?;
                let mut digest = Sha256::new();
                std::io::copy(&mut file, &mut digest)?;
                TreeEntry::File {
                    size: metadata.len(),
                    executable: privatefs::is_executable(&entry.path()),
                    sha256: digest.finalize().to_vec(),
                }
            };
            result.insert(relative, kind);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::mark_runnable;
    use flate2::{Compression, write::GzEncoder};

    #[test]
    fn channels_accept_only_canonical_release_tags() {
        assert_eq!(
            channel_version("cli-v1.2.3", Channel::Stable),
            Some(Version::new(1, 2, 3))
        );
        assert!(channel_version("cli-v1.2.3-hourly.20260228000000", Channel::Hourly).is_some());
        assert!(channel_version("cli-v1.2.3-hourly.20240229230000", Channel::Hourly).is_some());
        for tag in [
            "1.2.3",
            "core-v1.2.3",
            "app-v1.2.3",
            "mobile-v1.2.3",
            "www-v1.2.3",
            "v1.2.3",
            "v1.2.3-hourly.20260101000000",
            "cli-v01.2.3",
            "cli-v1.2.3+build",
            "cli-v1.2.3-rc.1",
            "cli-v1.2.3-nightly.20260101.1",
            "cli-v1.2.3-hourly.20260229000000",
            "cli-v1.2.3-hourly.20261301000000",
            "cli-v1.2.3-hourly.20260100000000",
            "cli-v1.2.3-hourly.20260101240000",
            "cli-v1.2.3-hourly.20260101",
            "cli-v1.2.3-hourly.202601010",
            "cli-v1.2.3-hourly.20260101000000.1",
            "cli-v1.2.3-hourly.20260101000000.extra",
            "cli-v18446744073709551616.0.0",
        ] {
            assert!(channel_version(tag, Channel::Stable).is_none(), "{tag}");
            assert!(channel_version(tag, Channel::Hourly).is_none(), "{tag}");
        }
        assert!(channel_version("cli-v1.2.3", Channel::Hourly).is_none());
        assert!(channel_version("cli-v1.2.3-hourly.20260101000000", Channel::Stable).is_none());
        assert!(
            Version::parse("1.2.3-hourly.20260102000000").unwrap()
                > Version::parse("1.2.3-hourly.20260101230000").unwrap()
        );
        assert!(
            Version::parse("1.2.3").unwrap()
                > Version::parse("1.2.3-hourly.20260102230000").unwrap()
        );
    }

    #[test]
    fn candidate_tags_keep_newer_cli_channel_tags_in_version_order() {
        let refs: Vec<TagRef> = serde_json::from_value(serde_json::json!([
            {"ref": "refs/tags/cli-v0.0.1-hourly.20261113100000", "object": {"type": "commit"}},
            {"ref": "refs/tags/cli-v0.0.1-hourly.20261113020000"},
            {"ref": "refs/tags/cli-v0.0.1-hourly.20261114010000"},
            {"ref": "refs/tags/cli-v0.0.1-hourly.20261112000000"},
            {"ref": "refs/tags/cli-v1.9.0"},
            {"ref": "refs/tags/cli-v1.10.0"},
            {"ref": "refs/tags/cli-v0.0.1"},
            {"ref": "refs/tags/cli-v999.0.0-rc.1"},
            {"ref": "refs/tags/cli-v999.0.0-nightly.20261113.1"},
            {"ref": "refs/tags/cli-v999.0.0-hourly.20260229000000"},
            {"ref": "refs/tags/cli-v01.2.3"},
            {"ref": "refs/tags/cli-v999.0.0+build"},
            {"ref": "refs/tags/cli-v999.0.0/extra"},
            {"ref": "refs/tags/cli-v999.0.0$(id)"},
            {"ref": "refs/tags/core-v999.0.0"},
            {"ref": "refs/tags/v999.0.0"},
            {"ref": "refs/heads/cli-v999.0.0"},
            {"ref": "cli-v999.0.0"}
        ]))
        .unwrap();
        let current = Version::parse("0.0.1-hourly.20261113000000").unwrap();
        let tags = |channel| {
            candidate_tags(&refs, channel, &current)
                .into_iter()
                .map(|(version, tag)| {
                    assert_eq!(format!("cli-v{version}"), tag);
                    tag
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            tags(Channel::Hourly),
            [
                "cli-v0.0.1-hourly.20261114010000",
                "cli-v0.0.1-hourly.20261113100000",
                "cli-v0.0.1-hourly.20261113020000"
            ]
        );
        assert_eq!(
            tags(Channel::Stable),
            ["cli-v1.10.0", "cli-v1.9.0", "cli-v0.0.1"]
        );
        let latest = Version::parse("1.10.0").unwrap();
        assert!(candidate_tags(&refs, Channel::Stable, &latest).is_empty());
    }

    #[test]
    fn optional_unique_asset_distinguishes_missing_duplicate_and_unique() {
        let assets = [
            Asset {
                name: "release.json".to_owned(),
                browser_download_url: String::new(),
                size: 1,
            },
            Asset {
                name: "release.json".to_owned(),
                browser_download_url: String::new(),
                size: 2,
            },
        ];
        assert!(optional_unique_asset(&assets, "release.json").is_err());
        assert!(
            optional_unique_asset(&assets[..1], "missing.tar.gz")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            optional_unique_asset(&assets[..1], "release.json")
                .unwrap()
                .unwrap()
                .size,
            1
        );
    }

    #[test]
    fn manifest_target_pair_accepts_exactly_one_archive_and_checksum() {
        let source = "a".repeat(40);
        let digest = "a".repeat(64);
        let mut manifest = CompletionManifest {
            app: "cli".to_owned(),
            version: "1.2.3".to_owned(),
            tag: "cli-v1.2.3".to_owned(),
            source_commit: source,
            channel: "stable".to_owned(),
            schema: 1,
            assets: vec![
                CompletionAsset {
                    name: "vibeface-1.2.3-x86_64-unknown-linux-gnu.tar.gz".to_owned(),
                    size: 10,
                    sha256: digest.clone(),
                },
                CompletionAsset {
                    name: "vibeface-1.2.3-x86_64-unknown-linux-gnu.tar.gz.sha256".to_owned(),
                    size: 11,
                    sha256: digest.clone(),
                },
            ],
            contracts: Contracts {
                data_epoch: DATA_EPOCH,
                update_protocol: UPDATE_PROTOCOL,
            },
            dependencies: Dependencies {
                core: Pin {
                    tag: "core-v1.0.0".into(),
                    version: "1.0.0".into(),
                    source_commit: "a".repeat(40),
                    manifest_sha256: digest.clone(),
                },
                app: Pin {
                    tag: "app-v1.0.0".into(),
                    version: "1.0.0".into(),
                    source_commit: "a".repeat(40),
                    manifest_sha256: digest.clone(),
                },
            },
        };
        let (archive, checksum) =
            manifest_target_pair(&manifest, "vibeface-1.2.3-x86_64-unknown-linux-gnu.tar.gz")
                .unwrap();
        assert_eq!(archive.size, 10);
        assert_eq!(checksum.size, 11);
        manifest.assets.push(CompletionAsset {
            name: "vibeface-1.2.3-x86_64-unknown-linux-gnu.tar.gz".to_owned(),
            size: 12,
            sha256: "b".repeat(64),
        });
        assert!(
            manifest_target_pair(&manifest, "vibeface-1.2.3-x86_64-unknown-linux-gnu.tar.gz")
                .is_err()
        );
    }

    #[test]
    fn canonical_manifest_binds_target_archive_and_checksum() {
        let body = include_bytes!("../../../../scripts/fixtures/cli-release-completion.json");
        let version = Version::parse("0.0.1-hourly.20261108120000").unwrap();
        let manifest =
            parse_completion_manifest(body, "cli-v0.0.1-hourly.20261108120000", &version).unwrap();
        let name = "vibeface-0.0.1-hourly.20261108120000-x86_64-unknown-linux-gnu.tar.gz";
        let (archive, checksum) = manifest_target_pair(&manifest, name).unwrap();
        assert_eq!(archive.size, 29_685_481);
        assert_eq!(checksum.size, 132);
        assert_eq!(
            archive.sha256,
            "b9bc64ce56273a9a987fb8394decfaeab8c282b81e5ee29b8cb13e46422b0b0e"
        );
        assert_eq!(
            manifest.source_commit,
            "7845e46d9c5b04b66eb7a66bcda31572e1ef7f4a"
        );
        for item in &manifest.assets {
            assert!(valid_digest(&item.sha256), "{}", item.name);
        }
    }

    #[test]
    fn completion_manifest_requires_exact_identity_and_unique_fields() {
        let source = "a".repeat(40);
        let good = format!(
            r#"{{"app":"cli","version":"1.2.3","tag":"cli-v1.2.3","source_commit":"{source}","channel":"stable","schema":1,"assets":[],"contracts":{{"data_epoch":1,"update_protocol":1}},"dependencies":{{"core":{{"tag":"core-v1.0.0","version":"1.0.0","source_commit":"{source}","manifest_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}},"app":{{"tag":"app-v1.0.0","version":"1.0.0","source_commit":"{source}","manifest_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}}}}}"#
        );
        assert!(
            parse_completion_manifest(good.as_bytes(), "cli-v1.2.3", &Version::new(1, 2, 3))
                .is_ok()
        );
        for component in ["core", "app"] {
            let mut manifest: serde_json::Value = serde_json::from_str(&good).unwrap();
            let other = if component == "core" { "app" } else { "core" };
            manifest["dependencies"][component]["tag"] = format!("{other}-v1.0.0").into();
            assert!(
                parse_completion_manifest(
                    &serde_json::to_vec(&manifest).unwrap(),
                    "cli-v1.2.3",
                    &Version::new(1, 2, 3)
                )
                .is_err()
            );
        }
        for value in [
            "1.0.0+build",
            "1.0.0-nightly.1",
            "1.0.0-rc.0",
            "1.0.0-hourly.20261114240000",
        ] {
            let mut manifest: serde_json::Value = serde_json::from_str(&good).unwrap();
            manifest["dependencies"]["core"]["version"] = value.into();
            manifest["dependencies"]["core"]["tag"] = format!("core-v{value}").into();
            assert!(
                parse_completion_manifest(
                    &serde_json::to_vec(&manifest).unwrap(),
                    "cli-v1.2.3",
                    &Version::new(1, 2, 3)
                )
                .is_err()
            );
        }
        assert!(
            parse_completion_manifest(good.as_bytes(), "cli-v1.2.4", &Version::new(1, 2, 3))
                .is_err()
        );
        assert!(
            parse_completion_manifest(
                good.replace("cli", "www").as_bytes(),
                "v1.2.3",
                &Version::new(1, 2, 3)
            )
            .is_err()
        );
        assert!(
            parse_completion_manifest(
                good.replace("\"schema\":1", "\"schema\":1,\"schema\":1")
                    .as_bytes(),
                "v1.2.3",
                &Version::new(1, 2, 3)
            )
            .is_err()
        );
        assert!(
            parse_completion_manifest(
                good.replace("\"schema\":1", "\"schema\":1,\"extra\":true")
                    .as_bytes(),
                "v1.2.3",
                &Version::new(1, 2, 3)
            )
            .is_err()
        );
    }

    #[test]
    fn download_urls_and_checksums_are_bound_to_the_archive() {
        for good in [
            "https://api.github.com/repos/leaperone/vibeface/releases",
            "https://github.com/leaperone/vibeface/releases/download/tag/package",
            "https://release-assets.githubusercontent.com/path?signature=example",
        ] {
            assert!(trusted_url(&Url::parse(good).unwrap()));
        }
        for bad in [
            "http://github.com/path",
            "https://github.com.evil.example/path",
            "https://user@github.com/path",
            "https://github.com:8443/path",
            "https://github.com/path#fragment",
            "https://127.0.0.1/path",
        ] {
            assert!(!trusted_url(&Url::parse(bad).unwrap()));
        }
        let digest = "a".repeat(64);
        assert_eq!(
            checksum_digest(
                format!("{digest}  package.tar.gz\n").as_bytes(),
                "package.tar.gz"
            )
            .unwrap(),
            vec![0xaa; 32]
        );
        assert!(
            checksum_digest(
                format!("{digest} *package.tar.gz\n").as_bytes(),
                "package.tar.gz"
            )
            .is_ok()
        );
        for bad in [
            format!("{digest} ../package.tar.gz\n"),
            format!("{digest} **package.tar.gz\n"),
            format!("{digest} package.tar.gz\n{digest} package.tar.gz\n"),
            "bad package.tar.gz".to_owned(),
        ] {
            assert!(checksum_digest(bad.as_bytes(), "package.tar.gz").is_err());
        }
    }

    #[test]
    fn optional_github_token_is_only_attached_to_the_api() {
        let client = build_client(
            Some(METADATA_TOTAL_TIMEOUT),
            METADATA_READ_TIMEOUT,
            None,
            true,
        )
        .unwrap();
        let api = request(
            &client,
            Url::parse("https://api.github.com/repos/leaperone/vibeface/releases").unwrap(),
            Some("test-token"),
        )
        .build()
        .unwrap();
        assert_eq!(
            api.headers()[reqwest::header::AUTHORIZATION],
            "Bearer test-token"
        );
        assert!(api.headers()[reqwest::header::AUTHORIZATION].is_sensitive());
        for url in [
            "https://github.com/leaperone/vibeface/releases/download/tag/file",
            "https://release-assets.githubusercontent.com/path",
        ] {
            assert!(
                !request(&client, Url::parse(url).unwrap(), Some("test-token"))
                    .build()
                    .unwrap()
                    .headers()
                    .contains_key(reqwest::header::AUTHORIZATION)
            );
        }
        assert!(
            !request(
                &client,
                Url::parse("https://api.github.com/repos/leaperone/vibeface/releases").unwrap(),
                None
            )
            .build()
            .unwrap()
            .headers()
            .contains_key(reqwest::header::AUTHORIZATION)
        );
    }

    #[test]
    fn only_rejected_implicit_api_credentials_retry_anonymously() {
        let api = Url::parse(API).unwrap();
        let asset = Url::parse("https://github.com/leaperone/vibeface/releases").unwrap();
        for (status, retry) in [
            (200, false),
            (401, true),
            (403, true),
            (404, false),
            (429, false),
            (500, false),
        ] {
            let status = reqwest::StatusCode::from_u16(status).unwrap();
            assert_eq!(retry_anonymously(&api, true, status), retry);
            assert!(!retry_anonymously(&api, false, status));
            assert!(!retry_anonymously(&asset, true, status));
        }
    }

    #[tokio::test]
    async fn github_token_prefers_explicit_credentials_and_skips_other_hosts() {
        let api = Url::parse(API).unwrap();
        assert_eq!(
            github_token(&api, Some("explicit-token".to_owned()), async {
                panic!("explicit credentials must skip local gh")
            })
            .await
            .as_deref(),
            Some("explicit-token")
        );
        for explicit in [None, Some(""), Some(" \t\n")] {
            assert_eq!(
                github_token(&api, explicit.map(str::to_owned), async {
                    Some("local-token".to_owned())
                })
                .await
                .as_deref(),
                Some("local-token")
            );
        }
        assert!(github_token(&api, None, async { None }).await.is_none());
        assert!(
            github_token(
                &Url::parse("https://github.com/leaperone/vibeface/releases").unwrap(),
                Some("explicit-token".to_owned()),
                async { panic!("asset requests must skip local gh") },
            )
            .await
            .is_none()
        );
    }

    #[cfg(unix)]
    fn gh_fixture(script: &str) -> Scratch {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.artifacts/update-tests");
        fs::create_dir_all(&root).unwrap();
        let scratch = Scratch::create(&root).unwrap();
        let program = scratch.0.join("gh");
        fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        mark_runnable(&program);
        scratch
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gh_auth_token_validates_noninteractive_output_and_falls_back() {
        let scratch = gh_fixture(
            r#"[ "$*" = 'auth token --hostname github.com' ] &&
[ "$GH_PROMPT_DISABLED" = 1 ] || exit 1
printf 'local-token\n'"#,
        );
        assert_eq!(
            gh_auth_token(
                &[&scratch.0.join("missing"), &scratch.0.join("gh")],
                Duration::from_secs(2),
            )
            .await
            .as_deref(),
            Some("local-token")
        );
        for script in [
            "".to_owned(),
            "printf 'token\\n'; exit 1".to_owned(),
            "printf ' \\n\\t'".to_owned(),
            "printf 'first\\nsecond\\n'".to_owned(),
            "printf '\\377'".to_owned(),
            format!("printf '%s' '{}'", "a".repeat(4097)),
        ] {
            let scratch = gh_fixture(&script);
            assert!(
                gh_auth_token(&[&scratch.0.join("gh")], Duration::from_secs(2))
                    .await
                    .is_none()
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gh_auth_token_times_out() {
        let scratch = gh_fixture("exec /bin/sleep 30");
        assert!(
            tokio::time::timeout(
                Duration::from_secs(3),
                gh_auth_token(&[&scratch.0.join("gh")], Duration::from_millis(50)),
            )
            .await
            .unwrap()
            .is_none()
        );
    }

    fn archive(path: &Path, entries: &[(&str, u8, &[u8])]) {
        let mut builder = tar::Builder::new(GzEncoder::new(
            File::create(path).unwrap(),
            Compression::fast(),
        ));
        for (name, kind, content) in entries {
            let mut header = tar::Header::new_gnu();
            // Raw header names let the test exercise paths rejected by tar::Builder::append_path.
            header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            header.set_entry_type(tar::EntryType::new(*kind));
            header.set_mode(0o755);
            header.set_size(content.len() as u64);
            if *kind == b'2' {
                header.set_link_name("/tmp/outside").unwrap();
            }
            header.set_cksum();
            builder.append(&header, *content).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn unpack_rejects_links_duplicate_paths_and_escaping_roots() {
        let scratch = Scratch::create(&std::env::temp_dir()).unwrap();
        let package = scratch.0.join("package.tar.gz");
        archive(&package, &[("package/file", b'0', b"complete")]);
        let extracted = unpack(&package, &scratch.0.join("good"), "package").unwrap();
        assert_eq!(fs::read(extracted.join("file")).unwrap(), b"complete");
        for (index, entries) in [
            vec![("../outside", b'0', b"x".as_slice())],
            vec![("package/../outside", b'0', b"x".as_slice())],
            vec![("/package/outside", b'0', b"x".as_slice())],
            vec![("other/file", b'0', b"x".as_slice())],
            vec![("package/./file", b'0', b"x".as_slice())],
            vec![("package/file", b'2', b"".as_slice())],
            vec![("package/file", b'1', b"".as_slice())],
            vec![
                ("package/file", b'0', b"x".as_slice()),
                ("package/file", b'0', b"y".as_slice()),
            ],
        ]
        .into_iter()
        .enumerate()
        {
            archive(&package, &entries);
            assert!(unpack(&package, &scratch.0.join(format!("bad-{index}")), "package").is_err());
        }
        assert!(!scratch.0.join("outside").exists());
    }

    #[test]
    fn unpack_rejects_compressed_trailing_data() {
        let scratch = Scratch::create(&std::env::temp_dir()).unwrap();
        let package = scratch.0.join("package.tar.gz");
        archive(&package, &[("package/file", b'0', b"complete")]);
        let mut bytes = fs::read(&package).unwrap();
        bytes.extend_from_slice(b"untrusted trailing data");
        fs::write(&package, bytes).unwrap();
        assert!(unpack(&package, &scratch.0.join("unpack"), "package").is_err());
    }

    #[tokio::test]
    async fn complete_package_identity_and_reuse_are_verified() {
        let scratch = Scratch::create(&std::env::temp_dir()).unwrap();
        let package = scratch.0.join("complete");
        let copy = scratch.0.join("copy");
        fs::create_dir(&package).unwrap();
        fs::create_dir(&copy).unwrap();
        let release = Release {
            version: Version::new(0, 0, 2),
            tag: "v0.0.2".to_owned(),
            target: host_target().unwrap().to_owned(),
            source_commit: "a".repeat(40),
            archive_url: String::new(),
            checksum_url: String::new(),
            archive_size: 1,
            core_pin: Pin {
                tag: "core-v0.0.2".into(),
                version: "0.0.2".into(),
                source_commit: "a".repeat(40),
                manifest_sha256: "a".repeat(64),
            },
            app_pin: Pin {
                tag: "app-v0.0.2".into(),
                version: "0.0.2".into(),
                source_commit: "a".repeat(40),
                manifest_sha256: "a".repeat(64),
            },
        };
        let build = serde_json::json!({"version": release.version.to_string(), "target": release.target, "source_commit": release.source_commit, "update_protocol": UPDATE_PROTOCOL, "data_epoch": DATA_EPOCH, "core_version": "0.0.2", "core_source_commit": "a".repeat(40), "app_version": "0.0.2", "app_source_commit": "a".repeat(40)});
        serde_json::from_value::<BuildInfo>(build.clone())
            .unwrap()
            .validate()
            .unwrap();
        for field in ["core_version", "app_version"] {
            let mut mixed = build.clone();
            mixed[field] = serde_json::json!("0.0.1-hourly.20261101000000");
            assert!(
                serde_json::from_value::<BuildInfo>(mixed)
                    .unwrap()
                    .validate()
                    .is_ok()
            );
        }
        for field in ["core_version", "app_version"] {
            let mut mixed = build.clone();
            mixed[field] = serde_json::json!("0.0.3");
            assert!(
                serde_json::from_value::<BuildInfo>(mixed)
                    .unwrap()
                    .validate()
                    .is_ok()
            );
        }
        for field in ["core_source_commit", "app_source_commit"] {
            let mut mixed = build.clone();
            mixed[field] = serde_json::json!("b".repeat(40));
            assert!(
                serde_json::from_value::<BuildInfo>(mixed)
                    .unwrap()
                    .validate()
                    .is_ok()
            );
        }
        for dir in [&package, &copy] {
            for file in [
                "README.md",
                "RUNTIME-REQUIREMENTS.md",
                SERVICE_SCRIPT,
                "docs/node.md",
                "docs/releasing.md",
            ] {
                fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
                fs::write(dir.join(file), b"test fixture").unwrap();
            }
            fs::write(
                dir.join("BUILD-INFO.json"),
                serde_json::to_vec(&build).unwrap(),
            )
            .unwrap();
            fs::write(
                dir.join(PROGRAMS[0]),
                b"#!/bin/sh\nprintf 'vibeface 0.0.2\\n'\n",
            )
            .unwrap();
            fs::write(
                dir.join(PROGRAMS[1]),
                b"#!/bin/sh\nprintf 'vibeface-core 0.0.2\n'\n",
            )
            .unwrap();
            fs::create_dir_all(dir.join("web")).unwrap();
            fs::write(dir.join("web/index.html"), b"web").unwrap();
            mark_runnable(&dir.join(PROGRAMS[0]));
            mark_runnable(&dir.join(PROGRAMS[1]));
        }
        for dir in [&package, &copy] {
            let checksums = tree(dir)
                .unwrap()
                .into_iter()
                .filter_map(|(path, entry)| {
                    if let TreeEntry::File { sha256, .. } = entry {
                        let hash = sha256
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect::<String>();
                        Some(format!("{hash}  {}\n", path.display()))
                    } else {
                        None
                    }
                })
                .collect::<String>();
            fs::write(dir.join("FILES.sha256"), checksums).unwrap();
        }
        let component_build = verify_build(&package, &release).unwrap();
        // A fixture program here is a shell script, which only Unix can run. Windows runs the
        // real programs through `scripts/verify-windows-node.py` instead.
        #[cfg(unix)]
        {
            verify_binary(&package.join(PROGRAMS[0]), &release.version, "vibeface")
                .await
                .unwrap();
            verify_binary(
                &package.join(PROGRAMS[1]),
                &Version::parse(&component_build.core_version).unwrap(),
                "vibeface-core",
            )
            .await
            .unwrap();
        }
        assert_eq!(component_build.core_version, "0.0.2");
        assert!(tree(&package).unwrap() == tree(&copy).unwrap());
        fs::write(copy.join("docs/node.md"), b"corrupt").unwrap();
        assert!(tree(&package).unwrap() != tree(&copy).unwrap());
        privatefs::link_dir(&package.join("docs"), &copy.join("unexpected-link")).unwrap();
        assert!(tree(&copy).is_err());
        let mut undeclared_build = build.clone();
        undeclared_build
            .as_object_mut()
            .unwrap()
            .remove("update_protocol");
        fs::write(
            package.join("BUILD-INFO.json"),
            serde_json::to_vec(&undeclared_build).unwrap(),
        )
        .unwrap();
        assert!(verify_build(&package, &release).is_err());
        for unsupported_protocol in [0, UPDATE_PROTOCOL + 1] {
            let mut unsupported_build = build.clone();
            unsupported_build["update_protocol"] = serde_json::json!(unsupported_protocol);
            fs::write(
                package.join("BUILD-INFO.json"),
                serde_json::to_vec(&unsupported_build).unwrap(),
            )
            .unwrap();
            assert!(verify_build(&package, &release).is_err());
        }
        for unsupported_epoch in (0..=DATA_EPOCH + 1).filter(|epoch| *epoch != DATA_EPOCH) {
            let mut unsupported_build = build.clone();
            unsupported_build["data_epoch"] = serde_json::json!(unsupported_epoch);
            fs::write(
                package.join("BUILD-INFO.json"),
                serde_json::to_vec(&unsupported_build).unwrap(),
            )
            .unwrap();
            assert!(verify_build(&package, &release).is_err());
        }
        assert!(
            verify_binary(
                &package.join(PROGRAMS[0]),
                &Version::new(0, 0, 3),
                "vibeface"
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn scutil_proxy_parser_extracts_https_http_and_exceptions() {
        let https_sample = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
  }
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7891
  HTTPSProxy : 127.0.0.1
}
"#;
        assert_eq!(
            parse_scutil_proxy(https_sample),
            Some(SystemProxy {
                url: "http://127.0.0.1:7891".into(),
                no_proxy: Some("*.local,169.254/16".into()),
            })
        );

        let http_fallback = r#"
<dictionary> {
  HTTPEnable : 1
  HTTPPort : 8888
  HTTPProxy : ::1
  HTTPSEnable : 0
}
"#;
        assert_eq!(
            parse_scutil_proxy(http_fallback),
            Some(SystemProxy {
                url: "http://[::1]:8888".into(),
                no_proxy: None,
            })
        );

        let disabled = r#"
<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
}
"#;
        assert_eq!(parse_scutil_proxy(disabled), None);
    }

    #[test]
    fn parse_content_range_validates_bounds() {
        assert_eq!(parse_content_range("bytes 10-99/100"), Some((10, 99, 100)));
        assert_eq!(parse_content_range("bytes 0-0/1"), Some((0, 0, 1)));
        assert_eq!(parse_content_range("bytes 100-99/100"), None);
        assert_eq!(parse_content_range("bytes 0-100/100"), None);
        assert_eq!(parse_content_range("items 0-10/100"), None);
    }

    #[tokio::test]
    async fn resumable_archive_download_recovers_after_mid_stream_drop() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let payload: Vec<u8> = (0..16_384).map(|i| (i % 251) as u8).collect();
        let expected = Sha256::digest(&payload).to_vec();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_payload = payload.clone();
        let server_attempts = attempts.clone();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut req = [0_u8; 2048];
                let n = stream.read(&mut req).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req[..n]);
                let step = server_attempts.fetch_add(1, Ordering::SeqCst);
                if step == 0 {
                    // Send first 5000 bytes with full Content-Length, then drop connection early.
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        server_payload.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&server_payload[..5000]).await;
                    let _ = stream.shutdown().await;
                } else if step == 1 {
                    // Transient 503 before resuming.
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let _ = stream.shutdown().await;
                } else {
                    assert!(
                        req_str.to_ascii_lowercase().contains("range: bytes=5000-"),
                        "expected Range resume header, got: {req_str}"
                    );
                    let rest = &server_payload[5000..];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 5000-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        server_payload.len() - 1,
                        server_payload.len(),
                        rest.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(rest).await;
                    let _ = stream.shutdown().await;
                }
            }
        });

        let root =
            std::env::temp_dir().join(format!("vibeface-release-resume-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let scratch = Scratch::create(&root).unwrap();
        let path = scratch.0.join("archive.tar.gz");
        let transport = UpdateTransport::for_loopback_test(Duration::from_secs(5)).unwrap();
        download_archive_with_policy(
            &transport,
            &format!("http://{addr}/release.tar.gz"),
            payload.len() as u64,
            &path,
            &expected,
            5,
            Duration::from_secs(30),
            10,
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), payload);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.await.unwrap();
        drop(scratch);
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn metadata_retry_recovers_from_transient_503() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = attempts.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut req = [0_u8; 1024];
                let _ = stream.read(&mut req).await;
                let step = server_attempts.fetch_add(1, Ordering::SeqCst);
                if step == 0 {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                } else {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                }
                let _ = stream.shutdown().await;
            }
        });

        let transport = UpdateTransport::for_loopback_test(Duration::from_secs(5)).unwrap();
        let body = get_bytes_with_backoff(&transport, &format!("http://{addr}/meta"), 1024, 10)
            .await
            .unwrap();
        assert_eq!(body, b"ok");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        server.await.unwrap();
    }
}
