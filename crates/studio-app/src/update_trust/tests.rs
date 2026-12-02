// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

#![allow(clippy::unwrap_used)]

use super::*;
use crate::testing::Scratch;
use ring::signature::KeyPair;

const TARGET: Target = Target {
    triple: "x86_64-pc-windows-msvc",
    channel: "win-x64-stable",
};
const PACKAGE: &[u8] = include_bytes!("test-package.zip");

fn hex(bytes: &[u8]) -> String {
    let mut text = String::new();
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn hash(bytes: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, bytes).as_ref())
}

fn keys() -> (
    TrustStore,
    signature::Ed25519KeyPair,
    signature::Ed25519KeyPair,
) {
    let old = signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    let new = signature::Ed25519KeyPair::from_seed_unchecked(&[8; 32]).unwrap();
    let store = TrustStore(vec![
        (
            "old".to_owned(),
            old.public_key().as_ref().try_into().unwrap(),
        ),
        (
            "new".to_owned(),
            new.public_key().as_ref().try_into().unwrap(),
        ),
    ]);
    (store, old, new)
}

fn signed(id: &str, key: &signature::Ed25519KeyPair, message: &[u8]) -> String {
    let signature = key.sign(&[SIGNING_CONTEXT, message].concat());
    format!("{id} {}\n", hex(signature.as_ref()))
}

fn metadata() -> (serde_json::Value, Vec<u8>) {
    let name = "SplotLabs.SplotStudio-1.2.3-win-x64-stable-full.nupkg";
    let sha256 = hash(PACKAGE);
    let feed = serde_json::json!({"Assets": [{
        "PackageId": APP_ID, "Version": "1.2.3", "Type": "Full", "FileName": name,
        "SHA256": sha256.to_uppercase(), "Size": PACKAGE.len(),
    }]});
    let feed = serde_json::to_vec(&feed).unwrap();
    let manifest = serde_json::json!({
        "schema": 1, "app_id": APP_ID, "version": "1.2.3", "tag": "v1.2.3",
        "channel": TARGET.channel, "target": TARGET.triple,
        "feed": {"name": "releases.win-x64-stable.json", "size": feed.len(), "sha256": hash(&feed)},
        "package": {"name": name, "size": PACKAGE.len(), "sha256": sha256},
    });
    (manifest, feed)
}

#[test]
fn metadata_applies_the_size_limit_across_chunks() {
    let cancel = AtomicBool::new(false);
    let chunks = || (&b"abc"[..]).chain(&b"def"[..]);
    assert_eq!(read_metadata(chunks(), 6, &cancel).unwrap(), b"abcdef");
    assert!(matches!(
        read_metadata(chunks(), 5, &cancel),
        Err(TrustError::Integrity)
    ));
    assert!(matches!(
        read_metadata(chunks(), 0, &cancel),
        Err(TrustError::Integrity)
    ));
}

#[test]
fn metadata_stops_after_the_read_that_cancels() {
    struct CancelAfterRead<'a> {
        cancel: &'a AtomicBool,
        reads: u8,
    }

    impl Read for CancelAfterRead<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            bytes[0] = b'a';
            self.cancel.store(true, Ordering::Relaxed);
            Ok(1)
        }
    }

    let cancel = AtomicBool::new(false);
    let mut reader = CancelAfterRead {
        cancel: &cancel,
        reads: 0,
    };
    assert!(matches!(
        read_metadata(&mut reader, 2, &cancel),
        Err(TrustError::Cancelled)
    ));
    assert_eq!(reader.reads, 1);
    assert!(matches!(
        read_metadata(&mut reader, 2, &cancel),
        Err(TrustError::Cancelled)
    ));
    assert_eq!(reader.reads, 1);
}

#[test]
fn build_identity_binds_exact_valid_public_key_input() {
    let (_, old, _) = keys();
    let input = format!("old {}\n", hex(old.public_key().as_ref()));
    let expected = format!("production sha256 {}", hash(input.as_bytes()));
    assert_eq!(
        production_identity(&input).as_deref(),
        Some(expected.as_str())
    );
    assert_ne!(production_identity(input.trim_end()), Some(expected));
    assert_eq!(production_identity(""), None);
    assert_eq!(production_identity("old malformed"), None);
}

#[test]
fn rejects_empty_or_ambiguous_provisioning() {
    assert!(matches!(
        TrustStore::from_key_lines("# Add production public keys here"),
        Err(TrustError::Unprovisioned)
    ));
    let (_, old, new) = keys();
    let old = hex(old.public_key().as_ref());
    let new = hex(new.public_key().as_ref());
    assert!(TrustStore::from_key_lines(&format!("old {old}\nnew {new}")).is_ok());
    assert!(TrustStore::from_key_lines(&format!("old {old}\nold {new}")).is_err());
    assert!(TrustStore::from_key_lines("old wrong-public-key").is_err());
}

#[test]
fn rejects_missing_wrong_or_changed_signature_and_allows_key_overlap() {
    let (keys, old, new) = keys();
    let (manifest, _) = metadata();
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let detached = signed("old", &old, &bytes) + &signed("new", &new, &bytes);
    assert!(keys.authenticate(&bytes, detached.as_bytes()).is_ok());
    let new_only = TrustStore(vec![keys.0[1].clone()]);
    assert!(new_only.authenticate(&bytes, detached.as_bytes()).is_ok());
    let old_only = TrustStore(vec![keys.0[0].clone()]);
    assert!(old_only.authenticate(&bytes, detached.as_bytes()).is_ok());
    let duplicate = signed("old", &old, &bytes) + &signed("old", &old, &bytes);
    assert!(keys.authenticate(&bytes, duplicate.as_bytes()).is_err());
    assert!(
        keys.authenticate(&bytes, detached.trim_end().as_bytes())
            .is_err()
    );

    assert!(keys.authenticate(&bytes, b"").is_err());
    assert!(
        keys.authenticate(&bytes, signed("unknown", &old, &bytes).as_bytes())
            .is_err()
    );
    let mut changed = bytes;
    changed.push(b' ');
    assert!(keys.authenticate(&changed, detached.as_bytes()).is_err());
}

#[test]
fn rejects_wrong_lane_old_version_and_unrecognized_asset_names() {
    let (keys, old, _) = keys();
    let (mut value, _) = metadata();
    let check = |value: &serde_json::Value, installed| {
        let bytes = serde_json::to_vec(value).unwrap();
        let signature = signed("old", &old, &bytes);
        VerifiedSource::check_manifest(
            &keys,
            TARGET,
            installed,
            "v1.2.3",
            &bytes,
            signature.as_bytes(),
        )
    };
    assert!(check(&value, "1.2.4").is_err());
    assert!(check(&value, "1.2.3").unwrap().is_none());
    assert!(check(&value, "1.2.2").unwrap().is_some());
    let bytes = serde_json::to_vec(&value).unwrap();
    let signature = signed("old", &old, &bytes);
    assert!(
        VerifiedSource::check_manifest(
            &keys,
            TARGET,
            "1.2.2",
            "v1.2.4",
            &bytes,
            signature.as_bytes()
        )
        .is_err()
    );
    value["channel"] = "osx-arm64-stable".into();
    assert!(check(&value, "1.2.2").is_err());
    value["channel"] = TARGET.channel.into();
    value["target"] = "aarch64-apple-darwin".into();
    assert!(check(&value, "1.2.2").is_err());
    value["target"] = TARGET.triple.into();
    for name in [
        "C:untrusted.nupkg",
        "folder\\untrusted.nupkg",
        "untrusted.nupkg",
    ] {
        value["package"]["name"] = name.into();
        assert!(check(&value, "1.2.2").is_err());
    }
}

fn source(scratch: &Scratch) -> Arc<VerifiedSource> {
    let (manifest, feed) = metadata();
    let release = serde_json::from_value(manifest).unwrap();
    Arc::new(VerifiedSource::from_feed(release, &scratch.path("private"), &feed).unwrap())
}

#[test]
fn rejects_an_unsigned_feed_change_and_a_signed_delta() {
    let scratch = Scratch::new("feed");
    let (mut manifest, feed) = metadata();
    let mut changed: serde_json::Value = serde_json::from_slice(&feed).unwrap();
    changed["Assets"][0]["Type"] = "Delta".into();
    let changed = serde_json::to_vec(&changed).unwrap();
    let release = serde_json::from_value(manifest.clone()).unwrap();
    assert!(matches!(
        VerifiedSource::from_feed(release, &scratch.path("private"), &changed),
        Err(TrustError::Integrity)
    ));
    manifest["feed"]["size"] = changed.len().into();
    manifest["feed"]["sha256"] = hash(&changed).into();
    let release = serde_json::from_value(manifest).unwrap();
    assert!(matches!(
        VerifiedSource::from_feed(release, &scratch.path("private"), &changed),
        Err(TrustError::Metadata)
    ));
}

#[test]
fn removes_only_older_full_packages_for_the_selected_channel() {
    let scratch = Scratch::new("obsolete-cache");
    let source = source(&scratch);
    let old = source
        .directory
        .join(format!("{APP_ID}-1.2.2-{}-full.nupkg", TARGET.channel));
    let future = source
        .directory
        .join(format!("{APP_ID}-1.2.4-{}-full.nupkg", TARGET.channel));
    let unrelated = source
        .directory
        .join(format!("{APP_ID}-1.2.2-other-full.nupkg"));
    let current = source.package_path();
    for path in [&old, &future, &unrelated, &current] {
        fs::write(path, b"cache fixture").unwrap();
    }
    source.discard_obsolete_packages().unwrap();
    assert!(!old.exists());
    assert!(future.is_file() && unrelated.is_file() && current.is_file());
}

#[test]
fn sdk_receives_only_verified_bytes_and_cached_bytes_are_checked_again() {
    let scratch = Scratch::new("stage");
    let source = source(&scratch);
    let cancelled = AtomicBool::new(false);
    let staged = source.stage(PACKAGE, &|_| {}, &cancelled).unwrap();
    let mut changed = PACKAGE.to_vec();
    changed[0] ^= 1;
    assert!(matches!(
        source.stage(changed.as_slice(), &|_| {}, &cancelled),
        Err(TrustError::Integrity)
    ));
    cancelled.store(true, Ordering::Relaxed);
    assert!(matches!(
        source.stage(PACKAGE, &|_| {}, &cancelled),
        Err(TrustError::Cancelled)
    ));

    let locator = VelopackLocatorConfig {
        RootAppDir: scratch.0.clone(),
        UpdateExePath: scratch.path("helper"),
        ManifestPath: scratch.path("sq.version"),
        PackagesDir: source.directory.clone(),
        CurrentBinaryDir: scratch.0.clone(),
        IsPortable: false,
    };
    fs::write(&locator.UpdateExePath, b"initial test helper").unwrap();
    fs::write(&locator.ManifestPath, r"<package><metadata><id>SplotLabs.SplotStudio</id><version>1.2.2</version><channel>win-x64-stable</channel><mainExe>studio</mainExe></metadata></package>").unwrap();
    let manager = source.manager(locator).unwrap();
    let sdk = source
        .sdk(manager.locator.clone(), Some(staged.0.clone()))
        .unwrap();
    let velopack::UpdateCheck::UpdateAvailable(_) = sdk.check_for_updates().unwrap() else {
        unreachable!("Expected authenticated full package");
    };
    cancelled.store(false, Ordering::Relaxed);
    source.cache_staged(&manager, &staged, &cancelled).unwrap();
    source.verify_ready().unwrap();
    source.verify_ready_for(&manager).unwrap();
    fs::write(source.package_path(), &changed).unwrap();
    assert!(matches!(source.verify_ready(), Err(TrustError::Integrity)));
}

#[test]
fn discovery_requires_a_tag_redirect_and_pins_the_github_chain() {
    let asset = "studio-update.win-x64-stable.json";
    let latest = format!("/splotlabs/splot-studio/releases/latest/download/{asset}");
    let tagged: Uri = format!("{RELEASES}/download/v1.2.3/{asset}")
        .parse()
        .unwrap();
    let cdn: Uri =
        "https://release-assets.githubusercontent.com/github-production-release-asset/a?token=x"
            .parse()
            .unwrap();
    let foreign: Uri = "https://example.com/github-production-release-asset/a?token=x"
        .parse()
        .unwrap();
    let wrong_asset: Uri = format!("{RELEASES}/download/v1.2.3/another-file")
        .parse()
        .unwrap();

    // A direct response or an immediate CDN redirect cannot identify a latest tag.
    assert!(matches!(
        ReleaseRedirects::new(&latest).finish(),
        Err(TrustError::Redirect)
    ));
    assert!(ReleaseRedirects::new(&latest).observe(&cdn).is_err());
    assert!(
        ReleaseRedirects::new(&latest)
            .observe(&wrong_asset)
            .is_err()
    );

    let mut redirects = ReleaseRedirects::new(&latest);
    redirects.observe(&tagged).unwrap();
    assert!(redirects.observe(&foreign).is_err());
    redirects.observe(&cdn).unwrap();
    assert_eq!(redirects.finish().unwrap().as_deref(), Some("v1.2.3"));

    let mut pinned = ReleaseRedirects::new(tagged.path());
    pinned.observe(&cdn).unwrap();
    assert_eq!(pinned.finish().unwrap(), None);
}

#[test]
fn discovery_accepts_only_canonical_root_relative_redirects() {
    let asset = "studio-update.win-x64-stable.json";
    let latest = format!("/splotlabs/splot-studio/releases/latest/download/{asset}");
    let tagged: Uri = format!("{RELEASES}/download/v1.2.3/{asset}")
        .parse()
        .unwrap();
    let mut discovery = ReleaseRedirects::new(&latest);
    assert_eq!(discovery.follow(tagged.path()).unwrap(), tagged);
    assert!(discovery.follow(tagged.path()).is_err());
    assert_eq!(discovery.finish().unwrap().as_deref(), Some("v1.2.3"));

    for rejected in [
        format!("//github.com{}", tagged.path()),
        format!("https://example.com{}", tagged.path()),
        format!("{}?next=1", tagged.path()),
        format!("{}#fragment", tagged.path()),
        tagged.path().replace("/download/v", "/download/./v"),
        tagged.path().replace("/download/v", "/download/%76"),
        tagged.path().replace("/download/v", "/download\\v"),
        tagged.path().replace("splotlabs", "another-owner"),
        tagged.path().trim_start_matches('/').to_owned(),
    ] {
        assert!(
            ReleaseRedirects::new(&latest).follow(&rejected).is_err(),
            "{rejected}"
        );
    }
    assert!(
        ReleaseRedirects::new(tagged.path())
            .follow(tagged.path())
            .is_err()
    );
}

#[test]
fn helper_replacement_preserves_installed_bytes_on_verification_failure() {
    let scratch = Scratch::new("update-helper");
    let installed = scratch.path("Update.exe");
    let staged = scratch.path("downloaded");
    fs::write(&installed, b"old updater").unwrap();
    fs::write(&staged, b"incomplete extraction").unwrap();
    let expected = unhex::<32>(&hash(b"new updater")).unwrap();

    assert!(matches!(
        publish_helper(&staged, &installed, expected),
        Err(TrustError::Integrity)
    ));
    assert_eq!(fs::read(&installed).unwrap(), b"old updater");

    fs::write(&staged, b"new updater").unwrap();
    publish_helper(&staged, &installed, expected).unwrap();
    assert_eq!(fs::read(&installed).unwrap(), b"new updater");
}

#[test]
fn transport_has_distinct_read_and_transfer_time_limits() {
    let config = transport(Duration::from_mins(10));
    assert_eq!(
        config.config().timeout_per_read(),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        config.config().timeouts().global,
        Some(Duration::from_mins(10))
    );
}
