// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Authenticates stable releases before the updater sees package paths or bytes.

use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant},
};

use ring::{digest, rand, signature};
use serde::Deserialize;
use ureq::http::Uri;
use velopack::{
    UpdateInfo, UpdateManager, UpdateOptions, VelopackAsset, VelopackAssetFeed,
    bundle::Manifest,
    locator::{VelopackLocator, VelopackLocatorConfig},
    sources::UpdateSource,
};

// xtask uses the packaging-only fields. Studio uses the package identity and lanes.
#[allow(dead_code)]
#[path = "../../../packaging/release_contract.rs"]
mod release_contract;

pub(crate) use release_contract::PACKAGE_ID as APP_ID;
use release_contract::{Os, TARGETS};

#[cfg(windows)]
mod windows_acl;

#[cfg(not(studio_installed_update_test))]
const RELEASES: &str = "https://github.com/splotlabs/splot-studio/releases";
#[cfg(studio_installed_update_test)]
const RELEASES: &str = concat!(
    env!("SPLOT_STUDIO_TEST_UPDATE_ORIGIN"),
    "/splotlabs/splot-studio/releases"
);
const SIGNING_CONTEXT: &[u8] = b"splot-studio/update-manifest/v1\0";
const MANIFEST_LIMIT: u64 = 16 * 1024;
const SIGNATURE_LIMIT: u64 = 4 * (32 + 1 + 128 + 1);
const FEED_LIMIT: u64 = 256 * 1024;
const PACKAGE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

// Provision only public verification keys here. During rotation, retain both
// keys in the bridge build. Keep an old-key signature available for older clients.
#[cfg(not(studio_installed_update_test))]
const PRODUCTION_KEYS: &str = include_str!("../update-keys.txt");

/// The stable release lane that matches this Studio binary.
#[derive(Clone, Copy)]
pub struct Target {
    triple: &'static str,
    channel: &'static str,
}

impl Target {
    /// Returns the release lane for this build.
    #[must_use]
    pub fn current() -> Self {
        let os = if cfg!(all(
            target_os = "windows",
            target_arch = "x86_64",
            target_env = "msvc"
        )) {
            Some(Os::Windows)
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some(Os::Macos)
        } else if cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu"
        )) {
            Some(Os::Linux)
        } else {
            None
        };
        let lane = TARGETS.iter().find(|lane| Some(lane.os) == os);
        Self {
            triple: lane.map_or("", |lane| lane.triple),
            channel: lane.map_or("", |lane| lane.channel),
        }
    }

    /// Returns the channel of the release lane.
    #[must_use]
    pub const fn channel(self) -> &'static str {
        self.channel
    }
}

#[cfg(not(studio_installed_update_test))]
fn production_key_input() -> &'static str {
    option_env!("SPLOT_STUDIO_UPDATE_KEYS").unwrap_or(PRODUCTION_KEYS)
}

pub(crate) fn build_identity() -> String {
    #[cfg(studio_installed_update_test)]
    {
        "installed-test".into()
    }
    #[cfg(not(studio_installed_update_test))]
    {
        production_identity(production_key_input()).unwrap_or_else(|| "unprovisioned".into())
    }
}

#[cfg(any(not(studio_installed_update_test), test))]
fn production_identity(input: &str) -> Option<String> {
    TrustStore::from_key_lines(input).ok()?;
    let hash = digest::digest(&digest::SHA256, input.as_bytes());
    let mut identity = String::from("production sha256 ");
    for byte in hash.as_ref() {
        write!(identity, "{byte:02x}").ok()?;
    }
    Some(identity)
}

/// Public publisher keys accepted by this build.
pub struct TrustStore(Vec<(String, [u8; 32])>);

impl TrustStore {
    /// Loads the public keys embedded in Studio.
    ///
    /// # Errors
    ///
    /// Returns an error until the production keys are provisioned.
    pub fn production() -> Result<Self, TrustError> {
        #[cfg(not(studio_installed_update_test))]
        let keys = production_key_input();
        #[cfg(studio_installed_update_test)]
        let keys = include_str!(env!("SPLOT_STUDIO_TEST_UPDATE_KEYS"));
        Self::from_key_lines(keys)
    }

    fn from_key_lines(text: &str) -> Result<Self, TrustError> {
        let mut keys = Vec::new();
        for entry in text
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            let (id, value) = entry.split_once(' ').ok_or(TrustError::Unprovisioned)?;
            let raw = unhex::<32>(value).ok_or(TrustError::Unprovisioned)?;
            if !valid_key_id(id) || keys.len() >= 4 || keys.iter().any(|(key_id, _)| key_id == id) {
                return Err(TrustError::Unprovisioned);
            }
            keys.push((id.to_owned(), raw));
        }
        if keys.is_empty() {
            return Err(TrustError::Unprovisioned);
        }
        Ok(Self(keys))
    }

    fn authenticate(&self, bytes: &[u8], detached: &[u8]) -> Result<(), TrustError> {
        let signatures = std::str::from_utf8(detached)
            .ok()
            .and_then(|text| text.strip_suffix('\n'))
            .ok_or(TrustError::Signature)?;
        let message = [SIGNING_CONTEXT, bytes].concat();
        let mut ids = Vec::new();
        let mut authenticated = false;
        for entry in signatures.split('\n') {
            let (id, value) = entry.split_once(' ').ok_or(TrustError::Signature)?;
            let raw = unhex::<64>(value).ok_or(TrustError::Signature)?;
            if !valid_key_id(id) || ids.len() >= 4 || ids.contains(&id) {
                return Err(TrustError::Signature);
            }
            ids.push(id);
            authenticated |= self.0.iter().any(|(key_id, public_key)| {
                *key_id == id
                    && signature::UnparsedPublicKey::new(&signature::ED25519, public_key)
                        .verify(&message, &raw)
                        .is_ok()
            });
        }
        if authenticated {
            return Ok(());
        }
        Err(TrustError::Signature)
    }
}

fn valid_key_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A failure at the update trust boundary.
#[derive(Clone, Copy, Debug, thiserror::Error)]
pub enum TrustError {
    /// This build has no provisioned publisher verification key.
    #[error("This build has no update verification key.")]
    Unprovisioned,
    /// The release signature is missing, invalid, or from an unknown key.
    #[error("Cannot authenticate the update release.")]
    Signature,
    /// The signed release data does not meet the update contract.
    #[error("The update metadata does not match this installation.")]
    Metadata,
    /// A response did not come from an accepted HTTPS origin.
    #[error("The update server returned an invalid redirect.")]
    Redirect,
    /// The release service returned an HTTP error.
    #[error("The update server returned HTTP {0}.")]
    Http(u16),
    /// The update service did not return a response.
    #[error("Cannot connect to the update server.")]
    Network,
    /// The exact package bytes could not be authenticated.
    #[error("The update file has an incorrect size or digest.")]
    Integrity,
    /// Studio cannot replace the installed application.
    #[error("Studio cannot replace this installation.")]
    InstallationReadOnly,
    /// The app has no usable private storage.
    #[error("Cannot use the private update folder.")]
    Storage,
    /// The current check or download was cancelled.
    #[error("The update operation was cancelled.")]
    Cancelled,
    /// The SDK could not prepare the update.
    #[error("Cannot prepare the update.")]
    Manager,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedRelease {
    schema: u32,
    app_id: String,
    version: String,
    tag: String,
    channel: String,
    target: String,
    feed: Asset,
    package: Asset,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    name: String,
    size: u64,
    sha256: String,
}

impl Asset {
    fn validate(&self, name: &str, max: u64) -> Result<(), TrustError> {
        if self.name == name
            && self.size > 0
            && self.size <= max
            && unhex::<32>(&self.sha256).is_some()
        {
            return Ok(());
        }
        Err(TrustError::Metadata)
    }

    fn verify(
        &self,
        reader: impl Read,
        mut destination: impl Write,
        progress: Option<&dyn Fn(u8)>,
        cancel: &AtomicBool,
        read_error: TrustError,
    ) -> Result<(), TrustError> {
        let mut reader = reader.take(self.size + 1);
        let mut hash = digest::Context::new(&digest::SHA256);
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut total = 0;
        let mut previous_progress = 0;
        let mut last_progress = Instant::now();
        loop {
            check_cancelled(cancel)?;
            let read = reader.read(&mut buffer).map_err(|_| read_error)?;
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > self.size {
                return Err(TrustError::Integrity);
            }
            hash.update(&buffer[..read]);
            destination
                .write_all(&buffer[..read])
                .map_err(|_| TrustError::Storage)?;
            let percentage = u8::try_from(total * 99 / self.size).unwrap_or(99);
            if let Some(report) = progress
                && percentage > previous_progress
                && last_progress.elapsed() >= Duration::from_millis(250)
            {
                previous_progress = percentage;
                last_progress = Instant::now();
                report(percentage);
            }
        }
        let expected = unhex::<32>(&self.sha256).ok_or(TrustError::Metadata)?;
        if total == self.size && hash.finish().as_ref() == expected {
            return Ok(());
        }
        Err(TrustError::Integrity)
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), TrustError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(TrustError::Cancelled);
    }
    Ok(())
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let source = text.as_bytes();
    if source.len() != N * 2 {
        return None;
    }
    let mut result = [0; N];
    for (output, pair) in result.iter_mut().zip(source.as_chunks::<2>().0) {
        let digit = |byte: u8| {
            char::from(byte)
                .to_digit(16)
                .and_then(|v| u8::try_from(v).ok())
        };
        *output = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(result)
}

fn stable_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.split('.');
    let mut version = [0; 3];
    for value in &mut version {
        let part = parts.next()?;
        if !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.starts_with('0') && part.len() > 1)
        {
            return None;
        }
        *value = part.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

fn transport(timeout: Duration) -> ureq::Agent {
    let config = ureq::Agent::config_builder();
    #[cfg(studio_installed_update_test)]
    let config = config.proxy(None);
    config
        .https_only(!cfg!(studio_installed_update_test))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .timeout_per_read(Some(Duration::from_secs(5)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn release_asset_uri(uri: &Uri) -> bool {
    uri.scheme_str() == Some("https")
        && uri
            .authority()
            .is_some_and(|origin| origin.as_str() == "release-assets.githubusercontent.com")
        && uri.path().starts_with("/github-production-release-asset/")
}

struct ReleaseRedirects<'a> {
    latest_asset: Option<&'a str>,
    observed_tag: Option<String>,
}

impl<'a> ReleaseRedirects<'a> {
    fn new(path: &'a str) -> Self {
        Self {
            latest_asset: path.strip_prefix("/splotlabs/splot-studio/releases/latest/download/"),
            observed_tag: None,
        }
    }

    fn follow(&mut self, location: &str) -> Result<Uri, TrustError> {
        if location.contains(['#', '\\']) || location.starts_with("//") {
            return Err(TrustError::Redirect);
        }
        let next = if location.starts_with('/') {
            let origin: Uri = RELEASES.parse().map_err(|_| TrustError::Redirect)?;
            Uri::builder()
                .scheme(origin.scheme().cloned().ok_or(TrustError::Redirect)?)
                .authority(origin.authority().cloned().ok_or(TrustError::Redirect)?)
                .path_and_query(location)
                .build()
                .map_err(|_| TrustError::Redirect)?
        } else {
            location.parse().map_err(|_| TrustError::Redirect)?
        };
        self.observe(&next)?;
        Ok(next)
    }

    fn observe(&mut self, next: &Uri) -> Result<(), TrustError> {
        if let Some(asset) = self.latest_asset
            && self.observed_tag.is_none()
        {
            self.observed_tag = Some(
                tag_redirect(next, asset)
                    .ok_or(TrustError::Redirect)?
                    .to_owned(),
            );
        } else if cfg!(studio_installed_update_test) || !release_asset_uri(next) {
            return Err(TrustError::Redirect);
        }
        Ok(())
    }

    fn finish(self) -> Result<Option<String>, TrustError> {
        if self.latest_asset.is_some() && self.observed_tag.is_none() {
            return Err(TrustError::Redirect);
        }
        Ok(self.observed_tag)
    }
}

fn response(
    url: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(ureq::Body, Option<String>), TrustError> {
    let agent = transport(timeout);
    let initial: Uri = url.parse().map_err(|_| TrustError::Redirect)?;
    let mut redirects = ReleaseRedirects::new(initial.path());
    let mut uri = initial.clone();
    for _ in 0..3 {
        check_cancelled(cancel)?;
        let response = agent
            .get(uri)
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(|_| TrustError::Network)?;
        let status = response.status();
        if status == ureq::http::StatusCode::OK {
            if response
                .headers()
                .get("content-encoding")
                .is_some_and(|value| value != "identity")
            {
                return Err(TrustError::Integrity);
            }
            return Ok((response.into_body(), redirects.finish()?));
        }
        if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(TrustError::Http(status.as_u16()));
        }
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .ok_or(TrustError::Redirect)?;
        uri = redirects.follow(location)?;
    }
    Err(TrustError::Redirect)
}

fn tag_redirect<'a>(uri: &'a Uri, asset: &str) -> Option<&'a str> {
    let origin: Uri = RELEASES.parse().ok()?;
    if uri.scheme() != origin.scheme()
        || uri.authority() != origin.authority()
        || uri.query().is_some()
    {
        return None;
    }
    let path = uri
        .path()
        .strip_prefix("/splotlabs/splot-studio/releases/download/")?;
    let (tag, name) = path.split_once('/')?;
    if name != asset {
        return None;
    }
    stable_version(tag.strip_prefix('v')?)?;
    Some(tag)
}

fn read_asset(
    url: &str,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, Option<String>), TrustError> {
    let (body, observed_tag) = response(url, Duration::from_secs(30), cancel)?;
    Ok((
        read_metadata(body.into_reader(), limit, cancel)?,
        observed_tag,
    ))
}

fn read_metadata(
    reader: impl Read,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, TrustError> {
    let mut reader = reader.take(limit.saturating_add(1));
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        check_cancelled(cancel)?;
        let result = reader.read(&mut buffer);
        check_cancelled(cancel)?;
        match result {
            Ok(0) => return Ok(bytes),
            Ok(count) if (bytes.len() as u64).saturating_add(count as u64) <= limit => {
                bytes.extend_from_slice(&buffer[..count]);
            }
            Ok(_) => return Err(TrustError::Integrity),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(TrustError::Network),
        }
    }
}

/// Fully authenticated release metadata and the source of its one full package.
pub struct VerifiedSource {
    release: SignedRelease,
    feed: VelopackAssetFeed,
    directory: PathBuf,
}

impl VerifiedSource {
    /// Checks the latest stable manifest and fetches its authenticated feed.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid release, connection, or package folder.
    pub fn discover(
        keys: &TrustStore,
        target: Target,
        installed_version: &str,
        private_package_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<Self>, TrustError> {
        if target.channel.is_empty() {
            return Err(TrustError::Metadata);
        }
        let name = format!("studio-update.{}", target.channel);
        let latest = format!("{RELEASES}/latest/download/{name}.json");
        let (bytes, tag) = read_asset(&latest, MANIFEST_LIMIT, cancel)?;
        let tag = tag.ok_or(TrustError::Redirect)?;
        let (signatures, _) = read_asset(
            &Self::asset_url(&tag, &format!("{name}.sig")),
            SIGNATURE_LIMIT,
            cancel,
        )?;
        let Some(release) =
            Self::check_manifest(keys, target, installed_version, &tag, &bytes, &signatures)?
        else {
            return Ok(None);
        };
        let (feed, _) = read_asset(
            &Self::asset_url(&release.tag, &release.feed.name),
            release.feed.size,
            cancel,
        )?;
        Self::from_feed(release, private_package_dir, &feed).map(Some)
    }

    fn from_feed(
        release: SignedRelease,
        private_package_dir: &Path,
        feed: &[u8],
    ) -> Result<Self, TrustError> {
        release.feed.verify(
            feed,
            io::sink(),
            None,
            &AtomicBool::new(false),
            TrustError::Integrity,
        )?;
        let feed: VelopackAssetFeed =
            serde_json::from_slice(feed).map_err(|_| TrustError::Metadata)?;
        let [asset] = feed.Assets.as_slice() else {
            return Err(TrustError::Metadata);
        };
        if !Self::matches_asset(&release, asset) {
            return Err(TrustError::Metadata);
        }
        let directory = private_directory(private_package_dir)?;
        Ok(Self {
            release,
            feed,
            directory,
        })
    }

    fn check_manifest(
        keys: &TrustStore,
        target: Target,
        installed: &str,
        observed_tag: &str,
        bytes: &[u8],
        signature: &[u8],
    ) -> Result<Option<SignedRelease>, TrustError> {
        keys.authenticate(bytes, signature)?;
        let release: SignedRelease =
            serde_json::from_slice(bytes).map_err(|_| TrustError::Metadata)?;
        let installed = stable_version(installed).ok_or(TrustError::Metadata)?;
        let version = stable_version(&release.version).ok_or(TrustError::Metadata)?;
        if release.schema != 1
            || release.app_id != APP_ID
            || release.tag != observed_tag
            || release.tag != format!("v{}", release.version)
            || release.channel != target.channel
            || release.target != target.triple
            || version < installed
        {
            return Err(TrustError::Metadata);
        }
        release
            .feed
            .validate(&format!("releases.{}.json", release.channel), FEED_LIMIT)?;
        release.package.validate(
            &format!(
                "{APP_ID}-{}-{}-full.nupkg",
                release.version, release.channel
            ),
            PACKAGE_LIMIT,
        )?;
        Ok((version > installed).then_some(release))
    }

    fn asset_url(tag: &str, name: &str) -> String {
        format!("{RELEASES}/download/{tag}/{name}")
    }

    fn matches_asset(release: &SignedRelease, asset: &VelopackAsset) -> bool {
        asset.Type == "Full"
            && asset.PackageId == release.app_id
            && asset.Version == release.version
            && asset.FileName == release.package.name
            && asset.Size == release.package.size
            && asset.SHA256.eq_ignore_ascii_case(&release.package.sha256)
    }

    /// Returns the version of the verified release.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.release.version
    }

    /// Checks the explicit package location before allowing the SDK to use it.
    ///
    /// # Errors
    ///
    /// Returns an error if the installed app or private cache does not match.
    pub fn manager(&self, locator: VelopackLocatorConfig) -> Result<VerifiedManager, TrustError> {
        check_private_directory(&self.directory)?;
        if locator.PackagesDir != self.directory {
            return Err(TrustError::Storage);
        }
        let resolved = VelopackLocator::new(&locator).map_err(|_| TrustError::Manager)?;
        if resolved.get_packages_dir() != self.directory
            || resolved.get_update_path() != locator.UpdateExePath
        {
            return Err(TrustError::Storage);
        }
        if !locator
            .UpdateExePath
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(TrustError::Storage);
        }
        #[cfg(windows)]
        windows_acl::check_file(&locator.UpdateExePath)?;
        let app = resolved.get_manifest();
        let installed = stable_version(&app.version.to_string()).ok_or(TrustError::Metadata)?;
        let available = stable_version(&self.release.version).ok_or(TrustError::Metadata)?;
        if app.id != self.release.app_id
            || app.channel != self.release.channel
            || installed >= available
        {
            return Err(TrustError::Metadata);
        }
        Ok(VerifiedManager { locator })
    }

    /// Verifies a cached package or downloads one through the verified source.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid SDK state or unverified package bytes.
    pub fn download(
        self: &Arc<Self>,
        manager: &VerifiedManager,
        cancel: &AtomicBool,
        progress: &dyn Fn(u8),
    ) -> Result<(), TrustError> {
        check_cancelled(cancel)?;
        let manager = self.manager(manager.locator.clone())?;
        discard_staging(&self.directory)?;
        self.discard_obsolete_packages()?;
        if self.verify_ready_for(&manager).is_ok() {
            progress(100);
            return Ok(());
        }
        let path = self.package_path();
        // The SDK treats any existing final package as a successful download.
        remove_file_if_present(&path)?;
        remove_file_if_present(&path.with_extension("partial"))?;
        let url = Self::asset_url(&self.release.tag, &self.release.package.name);
        let (body, _) = response(&url, Duration::from_mins(10), cancel)?;
        let staging = self.stage(body.into_reader(), progress, cancel)?;
        self.cache_staged(&manager, &staging, cancel)?;
        progress(100);
        Ok(())
    }

    fn cache_staged(
        self: &Arc<Self>,
        manager: &VerifiedManager,
        staging: &StagingFile,
        cancel: &AtomicBool,
    ) -> Result<(), TrustError> {
        check_cancelled(cancel)?;
        let download_locator = manager.locator.clone();
        #[cfg(windows)]
        let (download_locator, staged_helper) = {
            let (staged_helper, file) = StagingFile::new(&self.directory)?;
            drop(file);
            let mut locator = download_locator;
            // Velopack writes the Windows helper in place and may suppress a write error.
            locator.UpdateExePath.clone_from(&staged_helper.0);
            (locator, staged_helper)
        };
        let sdk = self.sdk(download_locator, Some(staging.0.clone()))?;
        sdk.download_updates(
            &UpdateInfo {
                TargetFullRelease: self.asset()?.clone(),
                ..UpdateInfo::default()
            },
            None,
        )
        .map_err(|_| TrustError::Manager)?;
        check_cancelled(cancel)?;
        self.verify_ready_for(manager)?;
        #[cfg(windows)]
        {
            windows_acl::check_file(&staged_helper.0)?;
            let expected = self.extract_helper("tmp")?;
            if digest_file(&staged_helper.0)? != digest_file(&expected.0)? {
                return Err(TrustError::Integrity);
            }
        }
        Ok(())
    }

    fn discard_obsolete_packages(&self) -> Result<(), TrustError> {
        let version = stable_version(&self.release.version).ok_or(TrustError::Metadata)?;
        let prefix = format!("{APP_ID}-");
        let suffix = format!("-{}-full.nupkg", self.release.channel);
        for entry in fs::read_dir(&self.directory).map_err(|_| TrustError::Storage)? {
            let entry = entry.map_err(|_| TrustError::Storage)?;
            let name = entry.file_name();
            let obsolete = name
                .to_str()
                .and_then(|name| name.strip_prefix(&prefix))
                .and_then(|name| name.strip_suffix(&suffix))
                .and_then(stable_version)
                .is_some_and(|cached| cached < version);
            if obsolete
                && entry
                    .file_type()
                    .map_err(|_| TrustError::Storage)?
                    .is_file()
            {
                remove_file_if_present(&entry.path())?;
            }
        }
        Ok(())
    }

    fn sdk(
        self: &Arc<Self>,
        locator: VelopackLocatorConfig,
        staged: Option<PathBuf>,
    ) -> Result<UpdateManager, TrustError> {
        let resolved = VelopackLocator::new(&locator).map_err(|_| TrustError::Manager)?;
        if resolved.get_update_path() != locator.UpdateExePath
            || resolved.get_packages_dir() != self.directory
        {
            return Err(TrustError::Storage);
        }
        UpdateManager::new(
            Source {
                release: Arc::clone(self),
                staged,
            },
            Some(UpdateOptions {
                AllowVersionDowngrade: false,
                ExplicitChannel: Some(self.release.channel.clone()),
                MaximumDeltasBeforeFallback: -1,
            }),
            Some(locator),
        )
        .map_err(|_| TrustError::Manager)
    }

    fn asset(&self) -> Result<&VelopackAsset, TrustError> {
        match self.feed.Assets.as_slice() {
            [asset] => Ok(asset),
            _ => Err(TrustError::Metadata),
        }
    }

    fn package_path(&self) -> PathBuf {
        self.directory.join(&self.release.package.name)
    }

    /// Checks the exact installed-cache package before the caller can apply it.
    ///
    /// # Errors
    ///
    /// Returns an error for missing, redirected, or changed files.
    pub fn verify_ready(&self) -> Result<VelopackAsset, TrustError> {
        check_private_directory(&self.directory)?;
        let path = self.package_path();
        if !path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == self.release.package.size)
        {
            return Err(TrustError::Integrity);
        }
        #[cfg(windows)]
        windows_acl::check_file(&path)?;
        let file = File::open(&path).map_err(|_| TrustError::Storage)?;
        self.release.package.verify(
            file,
            io::sink(),
            None,
            &AtomicBool::new(false),
            TrustError::Storage,
        )?;
        self.check_bundle(&path)?;
        Ok(self.asset()?.clone())
    }

    /// Revalidates the package and starts the SDK helper after this process exits.
    ///
    /// # Errors
    ///
    /// Returns an error if the package or helper cannot be verified or started.
    pub fn wait_exit_then_apply(
        self: &Arc<Self>,
        manager: &VerifiedManager,
        restart: bool,
    ) -> Result<(), TrustError> {
        let manager = self.manager(manager.locator.clone())?;
        let asset = self.verify_ready_for(&manager)?;
        #[cfg(not(studio_installed_update_test))]
        let restart_args = std::iter::empty::<std::ffi::OsString>();
        #[cfg(studio_installed_update_test)]
        let restart_args = std::env::var_os("SPLOT_STUDIO_TEST_RESTART")
            .filter(|value| value == "1")
            .zip(std::env::var_os(crate::instance::DATA_DIR_VAR))
            .map(|(_, data)| ["--installed-test-restarted".into(), data])
            .into_iter()
            .flatten();
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let restart_args = {
            if !crate::update_install::appimage_still_matches(&manager.locator)
                || !crate::update_install::can_replace(&manager.locator)
            {
                return Err(TrustError::Storage);
            }
            crate::update_install::appimage_restart_arg(&manager.locator)
                .map(std::ffi::OsString::from)
                .into_iter()
                .chain(restart_args)
        };
        #[cfg(target_os = "macos")]
        if !crate::update_install::can_replace(&manager.locator) {
            return Err(TrustError::InstallationReadOnly);
        }
        let locator = manager.locator.clone();
        #[cfg(windows)]
        let (locator, helper) = {
            if !crate::update_install::can_replace(&locator) {
                return Err(TrustError::InstallationReadOnly);
            }
            // The helper uses the explicit install root and cache path. It
            // copies itself to the install root only after applying the package.
            let helper = self.extract_helper("exe")?;
            let mut locator = locator;
            locator.UpdateExePath.clone_from(&helper.0);
            (locator, helper)
        };
        self.sdk(locator, None)?
            .wait_exit_then_apply_updates(asset, true, restart, restart_args)
            .map_err(|_| TrustError::Manager)?;
        #[cfg(windows)]
        helper.keep_for_handoff();
        Ok(())
    }

    fn stage(
        &self,
        bytes: impl Read,
        progress: &dyn Fn(u8),
        cancel: &AtomicBool,
    ) -> Result<StagingFile, TrustError> {
        let (staging, mut file) = StagingFile::new(&self.directory)?;
        self.release.package.verify(
            bytes,
            &mut file,
            Some(progress),
            cancel,
            TrustError::Network,
        )?;
        file.sync_all().map_err(|_| TrustError::Storage)?;
        drop(file);
        #[cfg(windows)]
        windows_acl::check_file(&staging.0)?;
        self.check_bundle(&staging.0)?;
        Ok(staging)
    }

    fn check_bundle(&self, path: &Path) -> Result<(), TrustError> {
        let mut bundle =
            velopack::bundle::load_bundle_from_file(path).map_err(|_| TrustError::Metadata)?;
        let manifest = bundle.read_manifest().map_err(|_| TrustError::Metadata)?;
        let lane = TARGETS
            .iter()
            .find(|lane| lane.triple == self.release.target)
            .ok_or(TrustError::Metadata)?;
        let (os, architecture) = match lane.os {
            Os::Windows => ("win", "x64"),
            Os::Macos => ("osx", "arm64"),
            Os::Linux => ("linux", "x64"),
        };
        if manifest.id != self.release.app_id
            || manifest.os != os
            || manifest.machine_architecture != architecture
            || manifest.channel != self.release.channel
            || manifest.version.to_string() != self.release.version
        {
            return Err(TrustError::Metadata);
        }
        #[cfg(windows)]
        unique_helper(&bundle)?;
        Ok(())
    }

    #[cfg(windows)]
    fn extract_helper(&self, extension: &str) -> Result<StagingFile, TrustError> {
        let bundle = velopack::bundle::load_bundle_from_file(self.package_path())
            .map_err(|_| TrustError::Metadata)?;
        let (staging, file) = StagingFile::with_extension(&self.directory, extension)?;
        drop(file);
        bundle
            .extract_zip_idx_to_path(unique_helper(&bundle)?, &staging.0)
            .map_err(|_| TrustError::Integrity)?;
        windows_acl::check_file(&staging.0)?;
        digest_file(&staging.0)?;
        Ok(staging)
    }

    fn verify_ready_for(&self, manager: &VerifiedManager) -> Result<VelopackAsset, TrustError> {
        let asset = self.verify_ready()?;
        if !manager
            .locator
            .UpdateExePath
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Err(TrustError::Integrity);
        }
        #[cfg(windows)]
        windows_acl::check_file(&manager.locator.UpdateExePath)?;
        Ok(asset)
    }
}

/// A checked SDK locator for a particular release and private cache.
pub struct VerifiedManager {
    locator: VelopackLocatorConfig,
}

#[cfg(windows)]
fn unique_helper(bundle: &velopack::bundle::BundleZip<'_>) -> Result<usize, TrustError> {
    let names = bundle.get_file_names().map_err(|_| TrustError::Integrity)?;
    if names
        .iter()
        .filter(|name| name.ends_with("Squirrel.exe"))
        .count()
        != 1
    {
        return Err(TrustError::Integrity);
    }
    bundle
        .find_zip_file(|name| name.ends_with("Squirrel.exe"))
        .ok_or(TrustError::Integrity)
}

#[cfg(windows)]
const HELPER_LIMIT: u64 = 64 * 1024 * 1024;

#[cfg(windows)]
fn digest_file(path: &Path) -> Result<[u8; 32], TrustError> {
    let file = File::open(path).map_err(|_| TrustError::Integrity)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut file = file.take(HELPER_LIMIT + 1);
    let mut total = 0;
    loop {
        let count = file.read(&mut buffer).map_err(|_| TrustError::Integrity)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > HELPER_LIMIT {
            return Err(TrustError::Integrity);
        }
        hash.update(&buffer[..count]);
    }
    if total == 0 {
        return Err(TrustError::Integrity);
    }
    hash.finish()
        .as_ref()
        .try_into()
        .map_err(|_| TrustError::Integrity)
}

struct Source {
    release: Arc<VerifiedSource>,
    staged: Option<PathBuf>,
}

impl UpdateSource for Source {
    fn get_release_feed(
        &self,
        channel: &str,
        app: &Manifest,
        _user: &str,
    ) -> Result<VelopackAssetFeed, velopack::Error> {
        let source = &self.release;
        if channel != source.release.channel
            || app.id != source.release.app_id
            || app.channel != channel
        {
            return Err(velopack::Error::Other(TrustError::Metadata.to_string()));
        }
        Ok(source.feed.clone())
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        path: &Path,
        _progress: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        let source = &self.release;
        let expected = source.package_path().with_extension("partial");
        if path != expected || !VerifiedSource::matches_asset(&source.release, asset) {
            return Err(velopack::Error::Other(TrustError::Metadata.to_string()));
        }
        let staged = self
            .staged
            .as_ref()
            .ok_or_else(|| velopack::Error::Other(TrustError::Storage.to_string()))?;
        // Never open an SDK destination for writing. Publish only verified bytes.
        fs::hard_link(staged, path)
            .map_err(|_| velopack::Error::Other(TrustError::Storage.to_string()))
    }
}

struct StagingFile(PathBuf, bool);

impl StagingFile {
    fn new(directory: &Path) -> Result<(Self, File), TrustError> {
        Self::with_extension(directory, "tmp")
    }

    fn with_extension(directory: &Path, extension: &str) -> Result<(Self, File), TrustError> {
        let mut nonce = [0; 16];
        rand::SecureRandom::fill(&rand::SystemRandom::new(), &mut nonce)
            .map_err(|_| TrustError::Storage)?;
        let mut name = String::from("verify-");
        for byte in nonce {
            write!(name, "{byte:02x}").map_err(|_| TrustError::Storage)?;
        }
        name.push('.');
        name.push_str(extension);
        let path = directory.join(name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| TrustError::Storage)?;
        Ok((Self(path, false), file))
    }
    #[cfg(windows)]
    fn keep_for_handoff(mut self) {
        self.1 = true;
    }
}

impl Drop for StagingFile {
    fn drop(&mut self) {
        if !self.1 {
            let _ = fs::remove_file(&self.0);
        }
    }
}

fn discard_staging(directory: &Path) -> Result<(), TrustError> {
    for entry in fs::read_dir(directory).map_err(|_| TrustError::Storage)? {
        let entry = entry.map_err(|_| TrustError::Storage)?;
        let name = entry.file_name();
        #[cfg(windows)]
        if name
            .to_str()
            .and_then(|name| name.strip_prefix("verify-"))
            .and_then(|name| name.strip_suffix(".exe"))
            .and_then(unhex::<16>)
            .is_some()
        {
            // A previous updater can still hold the executable open.
            let _ = fs::remove_file(entry.path());
        }
        let nonce = name
            .to_str()
            .and_then(|name| name.strip_prefix("verify-"))
            .and_then(|name| name.strip_suffix(".tmp"));
        if nonce.and_then(unhex::<16>).is_some() {
            remove_file_if_present(&entry.path())?;
        }
    }
    Ok(())
}

fn remove_file_if_present(path: &Path) -> Result<(), TrustError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(TrustError::Storage),
    }
}

/// Creates or validates the private package directory.
pub(crate) fn private_directory(path: &Path) -> Result<PathBuf, TrustError> {
    #[cfg(unix)]
    let create = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path)
    };
    #[cfg(windows)]
    let create = windows_acl::create_private_directory(path);
    #[cfg(not(any(unix, windows)))]
    let create = fs::DirBuilder::new().create(path);
    match create {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(TrustError::Storage),
    }
    check_private_directory(path)?;
    Ok(path.to_path_buf())
}

fn check_private_directory(path: &Path) -> Result<(), TrustError> {
    // On Windows the ACL check also validates the path's non-prefix
    // components before Velopack interprets its cache cleanup patterns.
    #[cfg(not(windows))]
    let text = path.to_str().ok_or(TrustError::Storage)?;
    #[cfg(not(windows))]
    if !path.is_absolute() || text.contains(['*', '?', '[', ']']) {
        return Err(TrustError::Storage);
    }
    // The pinned Linux helper uses a single-quoted fallback script.
    #[cfg(target_os = "linux")]
    if text.contains('\'') {
        return Err(TrustError::Storage);
    }
    #[cfg(windows)]
    windows_acl::check_directory(path)?;
    let metadata = path.symlink_metadata().map_err(|_| TrustError::Storage)?;
    if !metadata.is_dir() {
        return Err(TrustError::Storage);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(TrustError::Storage);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
