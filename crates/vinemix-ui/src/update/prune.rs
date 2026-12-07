//! Housekeeping for finished update files. Before this, every update left
//! its transaction folder (a copy of the application and the package) and
//! its download behind for good.
//!
//! Nothing a running or resumable update needs is a candidate: an unfinished
//! or unreadable transaction, one that still owes its recovery clean-up, the
//! download a restart offer points to, and anything recent are all kept.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::files;
use super::model::Journal;

/// How long a finished update is kept for a problem report. The most recent
/// finished update is kept whatever its age.
pub const HISTORY: Duration = Duration::from_secs(30 * 24 * 3600);
/// A download or staging folder that nothing refers to is abandoned after
/// this. One in use is minutes old.
pub const ABANDONED: Duration = Duration::from_secs(24 * 3600);

/// The restart offers of the installed and the standalone build, which
/// share one update folder (`ui::updates::cache`).
pub const SETUP_READY: &str = "setup-ready.json";
pub const STANDALONE_READY: &str = "standalone-ready.json";

pub(crate) const REMOVING: &str = ".removing-";

pub(crate) fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `vinemix-update-<32 hex>`, as `vinemix_update::download` names its folder.
pub fn is_download_name(name: &str) -> bool {
    name.strip_prefix("vinemix-update-").is_some_and(|suffix| is_hex(suffix, 32))
}

/// Last written at least `age` ago. An unreadable or future time is not old.
pub(crate) fn older_than(path: &Path, age: Duration, now: SystemTime) -> bool {
    std::fs::symlink_metadata(path).and_then(|data| data.modified()).is_ok_and(|modified| now.duration_since(modified).is_ok_and(|elapsed| elapsed >= age))
}

/// The real folders directly inside `parent`, by name. Links are left out.
pub(crate) fn folders(parent: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(parent) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir() && !kind.is_symlink()))
        .filter_map(|entry| Some((entry.file_name().to_str()?.to_owned(), entry.path())))
        .collect()
}

/// Takes the folder out of its name in one step, then deletes it. Another
/// VineMix start reading the update history sees the whole folder or none
/// of it; a delete that is interrupted is finished by the next run.
pub(crate) fn remove(directory: &Path, root: &Path) -> bool {
    let Some(name) = directory.file_name().and_then(|name| name.to_str()) else { return false };
    let aside = root.join(format!("{REMOVING}{}-{name}", crate::platform::random_hex_id()));
    if files::no_reparse(directory).is_err() || !files::is_inside(directory, root) || std::fs::rename(directory, &aside).is_err() {
        return false;
    }
    let _ = files::remove_tree(&aside, root);
    true
}

/// When a transaction finished, or `None` for one that is unfinished,
/// unreadable or still owes its recovery clean-up. Startup recovery treats
/// those as pending or as needing manual repair: they are never removed.
fn finished_at(directory: &Path) -> Option<SystemTime> {
    files::require_private(directory).ok()?;
    let journal_path = directory.join("journal.json");
    files::require_private(&journal_path).ok()?;
    let journal: Journal = files::read_json(&journal_path, 8 * 1024 * 1024).ok()?;
    if !journal.phase.terminal() {
        return None;
    }
    // A retained RunOnce command re-enters this folder's worker for it.
    let receipt = directory.join("recovery-cleanup.json");
    if receipt.exists() {
        let receipt: serde_json::Value = files::read_json(&receipt, 64 * 1024).ok()?;
        if receipt.get("pending").and_then(serde_json::Value::as_bool) != Some(false) {
            return None;
        }
    }
    std::fs::metadata(&journal_path).ok()?.modified().ok()
}

/// Removes finished transactions last written `age` ago or longer, except
/// the most recent finished one, and staging folders an interrupted
/// preparation left behind. Returns how many folders went.
pub fn transactions(root: &Path, age: Duration, now: SystemTime) -> usize {
    let mut removed = 0;
    let mut finished: Vec<(SystemTime, PathBuf)> = Vec::new();
    for (name, directory) in folders(root) {
        if is_hex(&name, 32) {
            finished.extend(finished_at(&directory).map(|at| (at, directory)));
        } else if name.starts_with(REMOVING) {
            removed += usize::from(files::remove_tree(&directory, root).is_ok());
        } else if name.strip_prefix(".preparing-").is_some_and(|id| is_hex(id, 32)) && older_than(&directory, ABANDONED, now) {
            removed += usize::from(remove(&directory, root));
        }
    }
    finished.sort();
    finished.pop();
    for (at, directory) in finished {
        if now.duration_since(at).is_ok_and(|elapsed| elapsed >= age) {
            removed += usize::from(remove(&directory, root));
        }
    }
    removed
}

/// The download folder each saved restart offer points to, or `None` when
/// an offer exists but cannot be read (then nothing is known to be unused).
pub fn referenced_downloads(root: &Path) -> Option<Vec<String>> {
    let mut referenced = Vec::new();
    for record in [SETUP_READY, STANDALONE_READY] {
        let path = root.join(record);
        if !path.exists() {
            continue;
        }
        let value: serde_json::Value = files::read_json(&path, 6 * vinemix_update::MAXIMUM_ENVELOPE_BYTES).ok()?;
        referenced.push(value.get("directory")?.as_str()?.to_lowercase());
    }
    Some(referenced)
}

/// Removes download folders no restart offer points to that were last
/// written `age` ago or longer. Returns how many folders went.
pub fn downloads(root: &Path, age: Duration, now: SystemTime) -> usize {
    let Some(referenced) = referenced_downloads(root) else { return 0 };
    let parent = root.join("downloads");
    folders(&parent)
        .into_iter()
        .filter(|(name, directory)| is_download_name(name) && !referenced.contains(&name.to_lowercase()) && older_than(directory, age, now))
        .filter(|(_, directory)| files::remove_tree(directory, root).is_ok())
        .count()
}

/// Run once in an ordinary session after the engine has connected, off the
/// interface thread. Every failure leaves the files where they are.
pub fn after_healthy_start() {
    // An update or its recovery owns these folders while it runs.
    if super::windows::update_in_progress().unwrap_or(true) {
        return;
    }
    let now = SystemTime::now();
    let root = super::transaction::root();
    if root.is_dir() && files::require_private(&root).is_ok() {
        transactions(&root, HISTORY, now);
        downloads(&root, ABANDONED, now);
    }
    crate::runtime::prune_cache(HISTORY, now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::model::Phase;

    const DAY: Duration = Duration::from_secs(24 * 3600);

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("vinemix-prune-{name}-{}-{}", std::process::id(), crate::platform::random_hex_id()));
        files::create_private_directory(&root).unwrap();
        root
    }

    fn age(path: &Path, by: Duration) {
        files::set_modified(path, SystemTime::now() - by).unwrap();
    }

    fn transaction(root: &Path, phase: Phase, days: u32) -> PathBuf {
        let directory = root.join(crate::platform::random_hex_id());
        files::create_private_directory(&directory).unwrap();
        files::write_bytes(&directory.join("worker.exe"), b"a copy of the application").unwrap();
        files::write_json(&directory.join("journal.json"), &Journal { phase, ..Journal::default() }).unwrap();
        age(&directory.join("journal.json"), DAY * days);
        directory
    }

    /// AUD-04: finished updates stop accumulating, and nothing an update
    /// could still need is touched.
    #[test]
    fn old_finished_transactions_are_removed_and_pending_ones_never() {
        let root = root("transactions");
        let completed = transaction(&root, Phase::Completed, 90);
        let rolled_back = transaction(&root, Phase::RolledBack, 60);
        let cancelled = transaction(&root, Phase::Cancelled, 45);
        let latest = transaction(&root, Phase::Completed, 40);
        let recent = transaction(&root, Phase::Completed, 41);
        let pending: Vec<PathBuf> = [Phase::Prepared, Phase::Committed, Phase::Applying, Phase::AwaitingHealth, Phase::RollingBack, Phase::RecoveryRequired]
            .into_iter()
            .map(|phase| transaction(&root, phase, 400))
            .collect();
        let unreadable = transaction(&root, Phase::Completed, 400);
        std::fs::remove_file(unreadable.join("journal.json")).unwrap();
        files::write_bytes(&unreadable.join("journal.json"), b"{ not a journal").unwrap();
        age(&unreadable.join("journal.json"), DAY * 400);
        let owes_cleanup = transaction(&root, Phase::Completed, 400);
        files::write_json(&owes_cleanup.join("recovery-cleanup.json"), &serde_json::json!({"pending": true})).unwrap();
        let cleaned = transaction(&root, Phase::Completed, 400);
        files::write_json(&cleaned.join("recovery-cleanup.json"), &serde_json::json!({"pending": false})).unwrap();
        let abandoned = root.join(format!(".preparing-{}", crate::platform::random_hex_id()));
        let preparing = root.join(format!(".preparing-{}", crate::platform::random_hex_id()));
        for directory in [&abandoned, &preparing] {
            files::create_private_directory(directory).unwrap();
        }
        age(&abandoned, DAY * 2);
        let unrelated = root.join("downloads");
        std::fs::create_dir(&unrelated).unwrap();
        age(&unrelated, DAY * 400);

        assert_eq!(transactions(&root, HISTORY, SystemTime::now()), 6);
        // `recent` is past the age too: only the single latest is exempt.
        for gone in [&completed, &rolled_back, &cancelled, &recent, &cleaned, &abandoned] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        assert!(latest.exists(), "the most recent finished update is kept whatever its age");
        for kept in pending.iter().chain([&unreadable, &owes_cleanup, &preparing, &unrelated]) {
            assert!(kept.exists(), "{}", kept.display());
        }
        assert!(folders(&root).iter().all(|(name, _)| !name.starts_with(REMOVING)), "nothing is left half removed");
        // With nothing else finished, the one that remains is the latest.
        assert_eq!(transactions(&root, HISTORY, SystemTime::now()), 0);
        assert!(latest.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn only_old_downloads_that_no_offer_points_to_are_removed() {
        let root = root("downloads");
        let folder = |days: u32| {
            let directory = root.join("downloads").join(format!("vinemix-update-{}", crate::platform::random_hex_id()));
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("VineMix-Setup.exe"), b"package").unwrap();
            age(&directory, DAY * days);
            directory
        };
        let (held, orphan, fresh) = (folder(90), folder(90), folder(0));
        let other = root.join("downloads").join("kept-by-someone-else");
        std::fs::create_dir_all(&other).unwrap();
        age(&other, DAY * 90);
        let name = |directory: &Path| directory.file_name().unwrap().to_string_lossy().into_owned();
        files::write_json(&root.join(STANDALONE_READY), &serde_json::json!({"version": "9.1.0", "directory": name(&held), "envelope": ""})).unwrap();
        assert_eq!(referenced_downloads(&root), Some(vec![name(&held)]));

        // An offer that cannot be read means nothing is known to be unused.
        files::write_bytes(&root.join(SETUP_READY), b"{ damaged").unwrap();
        assert_eq!(downloads(&root, ABANDONED, SystemTime::now()), 0);
        assert!(orphan.exists());
        std::fs::remove_file(root.join(SETUP_READY)).unwrap();

        assert_eq!(downloads(&root, ABANDONED, SystemTime::now()), 1);
        assert!(!orphan.exists());
        assert!(held.exists() && fresh.exists() && other.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn removal_stays_inside_the_update_folder_and_does_not_follow_links() {
        let root = root("links");
        let outside = root.with_extension("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"not ours").unwrap();
        assert!(files::remove_tree(&outside, &root).is_err(), "a folder outside the update storage");
        assert!(files::remove_tree(&root, &root).is_err(), "the update storage itself");

        let directory = root.join("old");
        std::fs::create_dir(&directory).unwrap();
        let junction = directory.join("link");
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&junction).arg(&outside).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        assert!(junction.join("keep.txt").exists());
        // A link as the folder itself is refused; inside it, only the link goes.
        assert!(files::remove_tree(&junction, &root).is_err());
        files::remove_tree(&directory, &root).unwrap();
        assert!(!directory.exists());
        assert_eq!(std::fs::read(outside.join("keep.txt")).unwrap(), b"not ours");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(outside);
    }
}
