//! A restart offer survives a desktop restart. Only signed metadata determines
//! the asset name, size and digest. The record contains no executable path.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vinemix_update::{Compatibility, Downloaded, Offer, SemanticVersion, Trust};

use crate::update::{files, prune};

const MAXIMUM_RECORD_BYTES: u64 = 6 * vinemix_update::MAXIMUM_ENVELOPE_BYTES;

#[derive(Serialize, Deserialize)]
struct Pending {
    version: String,
    directory: String,
    envelope: String,
}

fn record(root: &Path) -> PathBuf {
    root.join(if crate::runtime::standalone() { prune::STANDALONE_READY } else { prune::SETUP_READY })
}

pub(super) fn exists(root: &Path) -> bool {
    record(root).is_file()
}

/// Drops the offer together with the package it pointed to, which nothing
/// can install without it. A package the other build's offer still points
/// to stays.
pub(super) fn forget(root: &Path) {
    let path = record(root);
    if files::no_reparse(&path).is_err() {
        return;
    }
    let download = files::read_json::<Pending>(&path, MAXIMUM_RECORD_BYTES).ok().map(|pending| pending.directory);
    if std::fs::remove_file(path).is_err() {
        return;
    }
    if let Some(download) = download.filter(|name| prune::is_download_name(name))
        && prune::referenced_downloads(root).is_some_and(|kept| !kept.contains(&download.to_lowercase()))
    {
        let _ = files::remove_tree(&root.join("downloads").join(download), root);
    }
}

pub(super) fn remember(root: &Path, offer: &Offer, download: &Downloaded) -> Result<(), String> {
    let directory = download.staging.file_name().and_then(|name| name.to_str()).ok_or("Missing update directory.")?;
    let envelope = std::str::from_utf8(&offer.envelope).map_err(|_| "Invalid signed release text.")?.to_owned();
    let pending = Pending { version: offer.manifest.version.clone(), directory: directory.into(), envelope };
    files::write_json(&record(root), &pending)
}

pub(super) fn restore(root: &Path, trust: &Trust, installed: &str) -> Result<(Offer, Downloaded), String> {
    files::require_private(root)?;
    let pending: Pending = files::read_json(&record(root), MAXIMUM_RECORD_BYTES)?;
    let suffix = pending.directory.strip_prefix("vinemix-update-").ok_or("Invalid update directory.")?;
    if suffix.len() != 32 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid update directory.".into());
    }
    let version = SemanticVersion::parse(&pending.version).ok_or("Invalid update version.")?;
    let current = SemanticVersion::parse(installed).ok_or("Invalid installed version.")?;
    if version <= current || (version.is_prerelease() && !current.is_prerelease()) {
        return Err("The saved update no longer applies to this release.".into());
    }
    let offer = trust.verify(pending.envelope.as_bytes(), &pending.version, Compatibility::current()).map_err(|e| e.message())?;
    let asset = if crate::runtime::standalone() { &offer.manifest.standalone } else { &offer.manifest.installer };
    let staging = root.join("downloads").join(pending.directory);
    let file = staging.join(&asset.file_name);
    files::verify_asset(&file, asset)?;
    let download = Downloaded { file, staging, asset: asset.clone() };
    Ok((offer, download))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vinemix_update::testing::{TestKey, manifest_payload};

    #[test]
    fn restores_only_a_newer_signed_package_with_matching_bytes() {
        let root = std::env::temp_dir().join(format!("vinemix-ready-{}", crate::platform::random_hex_id()));
        files::create_private_directory(&root).unwrap();
        let staging = root.join("downloads").join(format!("vinemix-update-{}", "a".repeat(32)));
        std::fs::create_dir_all(&staging).unwrap();
        let key = TestKey::generate().unwrap();
        let trust = key.trust("fixture");
        let bytes = b"signed update fixture";
        let digest = vinemix_update::crypto::hex(&vinemix_update::crypto::sha256(bytes).unwrap());
        let asset = (bytes.len() as u64, digest.as_str());
        let envelope = key.envelope("fixture", &manifest_payload("1.2.0", "1.2.0.0", asset, asset)).unwrap();
        let offer = trust.verify(&envelope, "1.2.0", Compatibility::current()).unwrap();
        let asset = if crate::runtime::standalone() { &offer.manifest.standalone } else { &offer.manifest.installer };
        let file = staging.join(&asset.file_name);
        std::fs::write(&file, bytes).unwrap();
        let downloaded = Downloaded { file: file.clone(), staging: staging.clone(), asset: asset.clone() };
        remember(&root, &offer, &downloaded).unwrap();
        assert_eq!(restore(&root, &trust, "1.1.0").unwrap().1.file, file);
        assert!(restore(&root, &trust, "1.2.0").is_err());
        std::fs::write(&file, vec![0; bytes.len()]).unwrap();
        assert!(restore(&root, &trust, "1.1.0").is_err());
        let unrelated = root.join("downloads").join(format!("vinemix-update-{}", "b".repeat(32)));
        std::fs::create_dir_all(&unrelated).unwrap();
        forget(&root);
        assert!(!exists(&root));
        // AUD-04: the package goes with its offer; nothing else does.
        assert!(!staging.exists());
        assert!(unrelated.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A package both builds' offers point to outlives one of them.
    #[test]
    fn forgetting_one_offer_keeps_a_package_the_other_still_points_to() {
        let root = std::env::temp_dir().join(format!("vinemix-ready-shared-{}", crate::platform::random_hex_id()));
        files::create_private_directory(&root).unwrap();
        let name = format!("vinemix-update-{}", "c".repeat(32));
        let staging = root.join("downloads").join(&name);
        std::fs::create_dir_all(&staging).unwrap();
        let pending = Pending { version: "1.2.0".into(), directory: name, envelope: String::new() };
        for record in [prune::SETUP_READY, prune::STANDALONE_READY] {
            files::write_json(&root.join(record), &pending).unwrap();
        }
        forget(&root);
        assert!(!exists(&root));
        assert!(staging.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
