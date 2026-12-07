//! Updates window and automatic checks (`UpdateController`,
//! `MainWindow.Updates`, `AutomaticUpdateSchedule`).
//!
//! Checking and downloading never interrupt audio. Install and restart
//! saves the workspace, stages a private signed transaction, starts the
//! update worker, stops the verified engine cleanly and exits; any failure
//! keeps the current session open.

mod cache;
use crate::ui::widgets::Tip as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Id, Rect, Ui, Vec2};
use vinemix_update::{CheckResult, Downloaded, Failure, Offer};

use super::dialog::{self, Spec};
use super::theme::{self, Weight};
use super::widgets;
use crate::link::EngineLink;

enum Job {
    Restore(Receiver<Result<(Offer, Downloaded), String>>),
    Check(Receiver<Result<CheckResult, Failure>>, bool),
    Download(Receiver<Result<Downloaded, Failure>>),
    Install(Receiver<Result<(), String>>),
}

const IDLE_MESSAGE: &str = "Check for a newer VineMix release on GitHub.";

pub struct UpdatesUi {
    message: String,
    offer: Option<Offer>,
    download: Option<Downloaded>,
    job: Option<Job>,
    cancel: Arc<AtomicBool>,
    progress: Arc<(AtomicU64, AtomicU64)>,
    next_automatic: Option<Instant>,
    /// The first scheduled check after startup honours the daily stamp.
    respect_stamp: bool,
    automatic_enabled: Option<bool>,
    automatic_download_job: bool,
    cold_start: bool,
    suspended: bool,
    /// Housekeeping of old update files is still owed to this session.
    tidy_pending: bool,
    last_check: Option<String>,
    /// Report the next automatic result (the preference was just turned on).
    show_automatic_result: bool,
    /// A design preview never contacts GitHub (`UpdateController(preview)`).
    preview: bool,
    pub exit_requested: bool,
    /// (text, error, notice): a notice shows even with action notifications off.
    pub announcement: Option<(String, bool, bool)>,
}

impl std::fmt::Debug for UpdatesUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdatesUi").field("message", &self.message).finish_non_exhaustive()
    }
}

impl Default for UpdatesUi {
    fn default() -> Self {
        Self {
            message: IDLE_MESSAGE.into(),
            offer: None,
            download: None,
            job: None,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new((AtomicU64::new(0), AtomicU64::new(0))),
            next_automatic: None,
            respect_stamp: false,
            automatic_enabled: None,
            automatic_download_job: false,
            cold_start: false,
            suspended: false,
            tidy_pending: false,
            last_check: None,
            show_automatic_result: false,
            preview: false,
            exit_requested: false,
            announcement: None,
        }
    }
}

fn updates_root() -> std::path::PathBuf {
    crate::paths::data_directory().join("updates")
}

/// `last-successful-check.txt`: the round-trip UTC time of the last automatic
/// check that reached GitHub (shared with 0.5).
fn stamp_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("last-successful-check.txt")
}

fn read_stamp(root: &std::path::Path) -> Option<crate::update::model::UtcTime> {
    let text = std::fs::read_to_string(stamp_path(root)).ok()?;
    crate::update::model::UtcTime::parse(text.trim())
}

fn write_stamp(root: &std::path::Path) {
    // Keep the in-memory daily cadence when storage is unavailable.
    if crate::update::files::create_private_directory(root).is_ok() {
        let _ = std::fs::write(stamp_path(root), crate::update::model::UtcTime::now().format());
    }
}

const DAILY: Duration = Duration::from_secs(24 * 3600);
const RETRY: Duration = Duration::from_secs(15 * 60);

pub fn automatic_help() -> &'static str {
    if vinemix_platform::development_instance().is_some() {
        "Automatic updates are unavailable in an isolated development instance."
    } else {
        "Download verified updates in the background. Choose Restart to update when you can pause audio."
    }
}

impl UpdatesUi {
    pub fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    /// Quit was requested. A check or download is cancelled (its transport
    /// is aborted, see `vinemix_update::http`) and no longer holds the
    /// session open; returns false only while an installation handoff is in
    /// progress, which must run to its own exit or failure.
    pub fn cancel_for_quit(&mut self) -> bool {
        match self.job {
            Some(Job::Install(_)) => false,
            Some(Job::Check(..) | Job::Download(_) | Job::Restore(_)) => {
                self.cancel.store(true, Ordering::Release);
                // The worker reports to a dropped receiver and ends.
                self.job = None;
                if self.download.is_none() {
                    self.message = "Update check or download cancelled because VineMix is quitting.".into();
                }
                if self.automatic_enabled == Some(true) && self.next_automatic.is_none() {
                    // A quit that is later cancelled keeps automatic checks alive.
                    self.next_automatic = Some(Instant::now() + RETRY);
                }
                true
            }
            None => true,
        }
    }

    /// A verified newer release found by any check and not yet installed.
    pub fn available_version(&self) -> Option<String> {
        self.offer.as_ref().filter(|_| !self.installing()).map(|o| o.manifest.version.clone())
    }

    pub fn set_preview(&mut self, preview: bool) {
        self.preview = preview;
    }

    pub fn begin_session(&mut self, ctx: &egui::Context, foreground: bool, special: bool) {
        self.cold_start = foreground;
        self.suspended = special;
        if self.preview || special || vinemix_platform::development_instance().is_some() {
            return;
        }
        self.tidy_pending = true;
        let root = updates_root();
        self.last_check = read_stamp(&root).map(|stamp| stamp.format());
        if cache::exists(&root) {
            let (tx, rx) = std::sync::mpsc::channel();
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                let result = vinemix_update::Trust::production().and_then(|trust| cache::restore(&root, &trust, vinemix_platform::release::VERSION));
                if result.is_err() {
                    cache::forget(&root);
                }
                let _ = tx.send(result);
                repaint.request_repaint();
            });
            self.job = Some(Job::Restore(rx));
        }
    }

    /// Runs `tidy` once in a session that `begin_session` found ordinary: not
    /// a preview, a development instance, or a start that is still proving
    /// an update healthy or reporting a rollback. It waits for the engine
    /// and for the saved download to be checked.
    fn tidy_when_healthy(&mut self, engine_ready: bool, tidy: impl FnOnce()) {
        if self.tidy_pending && engine_ready && !matches!(self.job, Some(Job::Restore(_))) {
            self.tidy_pending = false;
            tidy();
        }
    }

    pub fn checking(&self) -> bool {
        matches!(self.job, Some(Job::Check(..)))
    }

    pub fn ready_version(&self) -> Option<&str> {
        self.download.as_ref()?;
        self.offer.as_ref().map(|o| o.manifest.version.as_str())
    }

    /// Opening the window starts a check (`OpenUpdates` -> `CheckAsync`).
    pub fn open(&mut self, ctx: &egui::Context) {
        if self.offer.is_none() && (self.message == IDLE_MESSAGE || self.preview) {
            self.start_check(ctx, false);
        }
    }

    fn installing(&self) -> bool {
        matches!(self.job, Some(Job::Install(_)))
    }

    /// Sets the automatic-download preference (Settings or this window).
    /// Turning it on also turns automatic checks on. Turning it off stops
    /// only a background download and leaves the checks as they are.
    pub fn set_automatic_downloads(&mut self, mixer: &mut crate::mixer::MixerState, value: bool) {
        let checked_before = mixer.automatically_check_for_updates();
        mixer.set_automatically_download_updates(value);
        if !checked_before && mixer.automatically_check_for_updates() {
            self.preference_changed(true);
        } else if !value {
            if self.automatic_download_job {
                self.cancel.store(true, Ordering::Release);
            }
        } else if self.automatic_enabled == Some(true) && !self.preview {
            // Checks were already on: look again shortly, so a release that
            // is already known is downloaded without waiting a day.
            self.respect_stamp = false;
            self.next_automatic = Some(Instant::now() + Duration::from_secs(2));
        }
    }

    /// The automatic-check preference changed in Settings or here.
    pub fn preference_changed(&mut self, enabled: bool) {
        if !enabled && (self.automatic_download_job || matches!(self.job, Some(Job::Check(_, true)))) {
            self.cancel.store(true, Ordering::Release);
        }
        self.automatic_enabled = Some(enabled);
        self.show_automatic_result = enabled;
        self.respect_stamp = false;
        self.next_automatic = (enabled && !self.preview).then(|| Instant::now() + Duration::from_secs(2));
        self.announcement = Some((
            if enabled {
                "Automatic update checks are on. Checking shortly…".into()
            } else {
                "Automatic update checks are off. You can still check from Settings.".into()
            },
            false,
            false,
        ));
    }

    fn start_check(&mut self, ctx: &egui::Context, automatic: bool) {
        if self.job.is_some() {
            return;
        }
        if self.preview {
            self.message = "Preview only · update checks are not sent to GitHub.".into();
            return;
        }
        self.message = "Checking GitHub for updates…".into();
        // One flag per job: starting a new job can never un-cancel a
        // previous one that is still winding down.
        self.cancel = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = std::sync::mpsc::channel();
        let cancel = Arc::clone(&self.cancel);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let current = vinemix_platform::release::VERSION;
            let beta = vinemix_update::SemanticVersion::parse(current).is_some_and(|v| v.is_prerelease());
            let result = vinemix_update::Trust::production()
                .map_err(Failure::Invalid)
                .and_then(|trust| vinemix_update::check(&trust, current, beta, vinemix_update::Compatibility::current(), &|| cancel.load(Ordering::Acquire)));
            let _ = sender.send(result);
            repaint.request_repaint();
        });
        self.job = Some(Job::Check(receiver, automatic));
    }

    fn start_download(&mut self, ctx: &egui::Context) {
        let Some(offer) = self.offer.clone() else { return };
        if self.job.is_some() || self.download.is_some() || self.preview {
            return;
        }
        self.message = "Downloading and verifying the update… You can keep using your audio.".into();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.progress.0.store(0, Ordering::Release);
        let size = if crate::runtime::standalone() { offer.manifest.standalone.size } else { offer.manifest.installer.size };
        self.progress.1.store(size, Ordering::Release);
        let (sender, receiver) = std::sync::mpsc::channel();
        let cancel = Arc::clone(&self.cancel);
        let progress = Arc::clone(&self.progress);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            // Downloads inherit the owner-only update root (`DownloadAsync`).
            if let Err(error) = crate::update::files::create_private_directory(&updates_root()) {
                let _ = sender.send(Err(Failure::Unavailable(error)));
                repaint.request_repaint();
                return;
            }
            let parent = updates_root().join("downloads");
            let result = vinemix_update::download(
                &offer,
                if crate::runtime::standalone() { vinemix_update::AssetKind::Standalone } else { vinemix_update::AssetKind::Installer },
                &parent,
                &|done, total| {
                    progress.0.store(done, Ordering::Release);
                    progress.1.store(total, Ordering::Release);
                    repaint.request_repaint();
                },
                &|| cancel.load(Ordering::Acquire),
            );
            let _ = sender.send(result);
            repaint.request_repaint();
        });
        self.job = Some(Job::Download(receiver));
    }

    pub fn start_install(&mut self, ctx: &egui::Context, link: &Arc<EngineLink>) {
        let Some(download) = self.download.clone() else { return };
        let Some(offer) = self.offer.clone() else { return };
        if self.job.is_some() || self.preview {
            return;
        }
        if vinemix_platform::development_instance().is_some() {
            self.message = "Development instances do not install updates.".into();
            return;
        }
        self.message = "Saving your workspace and preparing the update…".into();
        let (sender, receiver) = std::sync::mpsc::channel();
        let link = Arc::clone(link);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let result = crate::update::session::install(&link, &download, &offer);
            let _ = sender.send(result);
            repaint.request_repaint();
        });
        self.job = Some(Job::Install(receiver));
    }

    /// Polls background work and the automatic schedule every frame.
    pub fn poll(&mut self, ctx: &egui::Context, link: &Arc<EngineLink>) {
        // Foreground cold starts check immediately. Login-to-tray retains the
        // daily schedule. A service rate limit also applies across relaunches.
        let enabled = link.state().automatically_check_for_updates() && vinemix_platform::development_instance().is_none() && !self.preview && !self.suspended;
        self.schedule(enabled, &updates_root());
        if self.tidy_pending {
            let engine_ready = link.state().can_edit();
            self.tidy_when_healthy(engine_ready, || drop(std::thread::spawn(crate::update::prune::after_healthy_start)));
        }
        if enabled && !matches!(self.job, Some(Job::Restore(_))) && self.next_automatic.is_some_and(|t| Instant::now() >= t) {
            if std::mem::take(&mut self.respect_stamp) {
                if let Some(last) = read_stamp(&updates_root()) {
                    let age = (crate::update::model::UtcTime::now().0 - last.0) / 10_000_000;
                    // Future timestamps cannot defer checking after a clock change.
                    if (0..DAILY.as_secs() as i64).contains(&age) {
                        self.next_automatic = Some(Instant::now() + DAILY - Duration::from_secs(age as u64));
                    }
                }
            }
            if self.next_automatic.is_some_and(|t| Instant::now() >= t) {
                if self.job.is_some() {
                    self.next_automatic = Some(Instant::now() + Duration::from_secs(60));
                } else {
                    self.next_automatic = None;
                    self.start_check(ctx, true);
                }
            }
        }
        if let Some(next) = self.next_automatic {
            if !matches!(self.job, Some(Job::Restore(_))) {
                ctx.request_repaint_after(next.saturating_duration_since(Instant::now()).min(Duration::from_secs(60)));
            }
        }
        let Some(job) = self.job.take() else { return };
        match job {
            Job::Restore(receiver) => match receiver.try_recv() {
                Ok(Ok((offer, download))) => {
                    self.message = format!("VineMix {} is ready. Restart to update when you can pause audio.", offer.manifest.version);
                    self.offer = Some(offer);
                    self.download = Some(download);
                    ctx.request_repaint();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.job = Some(Job::Restore(receiver)),
                _ => ctx.request_repaint(),
            },
            Job::Check(receiver, automatic) => match receiver.try_recv() {
                Ok(result) => {
                    if automatic && (!enabled || self.cancel.load(Ordering::Acquire)) {
                        self.next_automatic = enabled.then(|| Instant::now() + RETRY);
                        if self.download.is_none() {
                            self.message = "Automatic check cancelled.".into();
                        }
                        return;
                    }
                    let found = matches!(result, Ok(CheckResult::Available(_)));
                    let previous = self.offer.as_ref().map(|o| o.envelope_sha256.clone());
                    if matches!(&result, Err(Failure::RateLimited(_))) && crate::update::files::create_private_directory(&updates_root()).is_ok() {
                        let retry = crate::update::model::UtcTime::now().plus_seconds(RETRY.as_secs() as i64);
                        let _ = crate::update::files::write_json(&updates_root().join("retry-after.json"), &retry);
                    }
                    self.record_check(result, automatic, enabled, &updates_root());
                    if previous.is_some() && previous.as_ref() != self.offer.as_ref().map(|o| &o.envelope_sha256) {
                        cache::forget(&updates_root());
                    }
                    if found && enabled && link.state().automatically_download_updates() && self.download.is_none() {
                        self.announcement = None;
                        self.start_download(ctx);
                        self.automatic_download_job = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.job = Some(Job::Check(receiver, automatic)),
                Err(_) => {}
            },
            Job::Download(receiver) => match receiver.try_recv() {
                Ok(Ok(download)) => {
                    let version = self.offer.as_ref().map(|o| o.manifest.version.clone()).unwrap_or_default();
                    self.message = format!("VineMix {version} is ready. Restart to update when you can pause audio.");
                    if let Some(offer) = &self.offer && cache::remember(&updates_root(), offer, &download).is_err() {
                        self.message.push_str(" This download is available for this session only.");
                    }
                    self.announcement = Some((self.message.clone(), false, true));
                    self.download = Some(download);
                }
                Ok(Err(Failure::Cancelled)) => self.message = "Download cancelled or timed out. Your current version is still running.".into(),
                Ok(Err(failure)) => {
                    self.message = format!("Could not download the update. {}", failure.message());
                    self.announcement = Some((self.message.clone(), true, true));
                    if self.automatic_download_job && enabled {
                        self.next_automatic = Some(Instant::now() + RETRY);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.job = Some(Job::Download(receiver)),
                Err(_) => {}
            },
            Job::Install(receiver) => match receiver.try_recv() {
                Ok(Ok(())) => {
                    // The worker now owns the update; the engine has stopped.
                    self.message = "Installing the update…".into();
                    self.exit_requested = true;
                }
                Ok(Err(error)) => {
                    self.message = format!("The update did not finish. {error}");
                    self.announcement = Some((self.message.clone(), true, true));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.job = Some(Job::Install(receiver)),
                Err(_) => {}
            },
        }
        if !matches!(self.job, Some(Job::Download(_))) {
            self.automatic_download_job = false;
        }
    }

    /// Plans the next automatic check when automatic checking starts or
    /// stops applying.
    fn schedule(&mut self, enabled: bool, root: &std::path::Path) {
        if self.automatic_enabled == Some(enabled) {
            return;
        }
        self.automatic_enabled = Some(enabled);
        // Only the first schedule of a foreground launch checks at once;
        // checks enabled again later keep the daily cadence.
        let cold_start = enabled && std::mem::take(&mut self.cold_start);
        self.respect_stamp = enabled && !cold_start;
        self.next_automatic = enabled.then(|| Instant::now() + if cold_start { Duration::ZERO } else { Duration::from_secs(30) });
        if enabled && let Ok(retry) = crate::update::files::read_json::<crate::update::model::UtcTime>(&root.join("retry-after.json"), 256) {
            let remaining = (retry.0.saturating_sub(crate::update::model::UtcTime::now().0)) / 10_000_000;
            if (1..=RETRY.as_secs() as i64).contains(&remaining) {
                self.next_automatic = Some(Instant::now() + Duration::from_secs(remaining as u64));
                self.respect_stamp = false;
                self.message = "The update service is busy. VineMix will retry shortly.".into();
            }
        }
    }

    /// Applies a finished check. Only an automatic check that reached GitHub
    /// records `last-successful-check.txt`: a manual check never moves the
    /// daily schedule.
    fn record_check(&mut self, result: Result<CheckResult, Failure>, automatic: bool, enabled: bool, root: &std::path::Path) {
        if result.is_ok() {
            self.last_check = Some(crate::update::model::UtcTime::now().format());
        }
        if self.finish_check(result, automatic, enabled) {
            write_stamp(root);
        }
    }

    /// Applies a finished check; returns true when an automatic check reached
    /// GitHub (the caller records `last-successful-check.txt`).
    fn finish_check(&mut self, result: Result<CheckResult, Failure>, automatic: bool, enabled: bool) -> bool {
        let success = result.is_ok();
        let cancelled = matches!(result, Err(Failure::Cancelled));
        let available = matches!(result, Ok(CheckResult::Available(_)));
        match result {
            Ok(CheckResult::Available(offer)) => {
                if self.offer.as_ref().is_none_or(|o| o.envelope_sha256 != offer.envelope_sha256) {
                    self.download = None;
                }
                self.message = if self.download.is_some() {
                    format!("VineMix {} is ready. Restart to update when you can pause audio.", offer.manifest.version)
                } else {
                    format!("VineMix {} is available.", offer.manifest.version)
                };
                self.offer = Some(*offer);
            }
            Ok(CheckResult::UpToDate(message)) => {
                self.offer = None;
                self.download = None;
                self.message = message;
            }
            // A background check that failed or was cancelled says nothing
            // about the verified download already held: "ready" stays, and
            // so does the Restart action it describes.
            Err(_) if automatic && self.download.is_some() => {}
            Err(Failure::Cancelled) => {
                self.message = if automatic { "Background check cancelled. You can check for updates at any time.".into() } else { "Update check cancelled.".into() };
            }
            Err(failure) => self.message = format!("Could not check for updates. {}", failure.message()),
        }
        if !automatic {
            return false;
        }
        if available && self.download.is_none() {
            // Shown even with action notifications off; Settings also keeps a
            // marker until the update is handled.
            let version = self.offer.as_ref().map(|o| o.manifest.version.clone()).unwrap_or_default();
            self.announcement = Some((format!("VineMix {version} is available. Open Settings → Update available to download it."), false, true));
        } else if self.show_automatic_result && !cancelled {
            self.announcement = Some((
                if success {
                    "VineMix is up to date. Automatic checks are on.".into()
                } else {
                    "The automatic update check could not finish. It will retry in 15 minutes; you can also check from Settings.".into()
                },
                false,
                true,
            ));
        }
        self.show_automatic_result = false;
        if enabled {
            self.next_automatic = Some(Instant::now() + if success { DAILY } else { RETRY });
        }
        success
    }

    /// Draws the window (`CreateUpdateContent`, 500 px); returns true when
    /// closed. Closing cancels a check or download, never an install.
    pub fn show(&mut self, ui: &mut Ui, area: Rect, link: &mut Arc<EngineLink>) -> bool {
        let ctx = ui.ctx().clone();
        let installing = self.installing();
        let busy = self.job.is_some();
        let has_offer = self.offer.is_some();
        let downloaded = self.download.is_some();
        let notes = self.offer.as_ref().map(|o| o.manifest.notes.clone()).unwrap_or_default();
        let message = self.message.clone();
        let preview = self.preview;
        let spec = Spec { can_close: !installing, footer_gap: 22.0, ..Spec::new("updates", 500.0) };
        let mut check = false;
        let mut download = false;
        let mut install = false;
        let mut cancel = false;
        let mut toggled = None;
        let mut toggle_checks = None;
        let can_set_automatic = !preview && !installing && vinemix_platform::development_instance().is_none();
        let closed = dialog::show(
            ui,
            area,
            spec,
            |ui| {
                dialog::heading(ui, "Updates");
                ui.add_space(5.0);
                dialog::text(ui, &format!("Installed · {}", vinemix_platform::release::DISPLAY_VERSION), 12.0, Weight::Regular, theme::MUTED, None);
                if let Some(time) = &self.last_check {
                    dialog::text(ui, &format!("Last successful check · {} UTC", time.split('.').next().unwrap_or(time).replace('T', " ")), 12.0, Weight::Regular, theme::MUTED, None);
                }
                ui.add_space(24.0);
                dialog::text(ui, &message, 14.0, Weight::Regular, theme::TEXT, Some(21.0));
                if busy {
                    ui.add_space(14.0);
                    dialog::indeterminate(ui);
                    if matches!(self.job, Some(Job::Download(_))) {
                        let done = self.progress.0.load(Ordering::Acquire);
                        let total = self.progress.1.load(Ordering::Acquire);
                        if let Some(percent) = done.saturating_mul(100).checked_div(total) {
                            dialog::text(ui, &format!("Downloaded {percent}%"), 12.0, Weight::Regular, theme::MUTED, None);
                        }
                    }
                }
                if !notes.is_empty() {
                    ui.add_space(22.0);
                    dialog::text(ui, "What's new", 12.0, Weight::SemiBold, theme::MUTED, None);
                    ui.add_space(8.0);
                    ui.scope(|ui| {
                        dialog::text_scroll_style(ui);
                        egui::ScrollArea::vertical().max_height(180.0).auto_shrink([false, true]).id_salt("vinemix-update-notes").show(ui, |ui| {
                            dialog::selectable(ui, &notes, 13.0, theme::TEXT);
                        });
                    });
                }
                ui.add_space(22.0);
                let top = ui.cursor().top();
                ui.painter().hline(ui.max_rect().x_range(), top + 0.5, egui::Stroke::new(1.0, theme::BORDER));
                ui.add_space(1.0 + 16.0);
                let checks = link.state().automatically_check_for_updates();
                if widgets::checkbox(ui, checks, "Check automatically", can_set_automatic).tip("Check automatically\nChecks at startup and daily while running.").clicked() {
                    toggle_checks = Some(!checks);
                }
                let automatic = link.state().automatically_download_updates();
                if widgets::checkbox(ui, automatic, "Automatically download updates", can_set_automatic).clicked() {
                    toggled = Some(!automatic);
                }
                ui.add_space(2.0);
                let (row, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 0.0), egui::Sense::hover());
                let mut explanation = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(row.min + Vec2::new(25.0, 0.0), ui.max_rect().right_bottom())));
                dialog::text(&mut explanation, automatic_help(), 12.0, Weight::Regular, theme::MUTED, None);
                ui.advance_cursor_after_rect(explanation.min_rect());
            },
            |ui| {
                // Visual order: Check, Download, Install, Cancel (right-aligned).
                if busy && !installing {
                    cancel |= dialog::button(ui, "Cancel", false, true, 13.0, 34.0)
                        .tip("Cancel the update check or download. Your current version keeps running.")
                        .clicked();
                }
                if !busy && downloaded {
                    install |= dialog::button(ui, "Restart to update", true, can_set_automatic && link.state().can_restart_engine(), 13.0, 34.0)
                        .tip("Save your workspace, briefly stop audio, install the verified update and reopen VineMix.")
                        .clicked();
                }
                if !busy && has_offer && !downloaded {
                    download |= dialog::button(ui, "Download update", true, !preview, 13.0, 34.0).clicked();
                }
                if !busy {
                    check |= if has_offer { quiet_button(ui, "Check for updates") } else { dialog::button(ui, "Check for updates", true, true, 13.0, 34.0) }.clicked();
                }
            },
        );
        if let Some(value) = toggled {
            self.set_automatic_downloads(&mut link.state(), value);
        }
        if let Some(value) = toggle_checks {
            link.state().set_automatically_check_for_updates(value);
            self.preference_changed(value);
        }
        if check {
            self.start_check(&ctx, false);
        }
        if download {
            self.start_download(&ctx);
        }
        if install {
            self.start_install(&ctx, link);
        }
        if cancel {
            self.cancel.store(true, Ordering::Release);
        }
        if self.job.is_some() != busy || self.message != message || self.offer.is_some() != has_offer {
            dialog::invalidate(&ctx, "updates");
        }
        if closed && !installing {
            if matches!(self.job, Some(Job::Check(_, false))) || (matches!(self.job, Some(Job::Download(_))) && !self.automatic_download_job) {
                self.cancel.store(true, Ordering::Release);
            }
            return true;
        }
        false
    }
}

/// "Check for updates" once an offer exists: transparent, muted, no border.
fn quiet_button(ui: &mut Ui, label: &str) -> egui::Response {
    let width = widgets::text_width(ui.ctx(), label, theme::font(13.0, Weight::Regular)).ceil() + 26.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 34.0), egui::Sense::hover());
    let style = widgets::ButtonStyle { fill: egui::Color32::TRANSPARENT, text: theme::MUTED, border: egui::Color32::TRANSPARENT, border_width: 0.0, ..widgets::ButtonStyle::console(13.0) };
    widgets::button(ui, Id::unique(("dialog-button", label)), rect, label, style, true, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vinemix_update::testing::{manifest_payload, TestKey};

    fn offer(version: &str) -> Offer {
        let key = TestKey::generate().unwrap();
        let numeric = format!("{}.0", version.trim_end_matches("-beta"));
        let payload = manifest_payload(version, &numeric, (1234, &"ab".repeat(32)), (5678, &"cd".repeat(32)));
        let envelope = key.envelope("test", &payload).unwrap();
        key.trust("test").verify(&envelope, version, vinemix_update::Compatibility::current()).unwrap()
    }

    #[test]
    fn automatic_update_found_is_announced_and_kept() {
        let mut updates = UpdatesUi::default();
        assert!(updates.finish_check(Ok(CheckResult::Available(Box::new(offer("9.1.0-beta")))), true, true));
        assert_eq!(updates.available_version().as_deref(), Some("9.1.0-beta"));
        let (text, error, notice) = updates.announcement.take().unwrap();
        assert!(text.contains("9.1.0-beta") && !error && notice, "{text}");
        assert!(updates.next_automatic.is_some());
        // A later "up to date" result clears the marker.
        assert!(updates.finish_check(Ok(CheckResult::UpToDate("Up to date.".into())), true, true));
        assert!(updates.available_version().is_none());
        assert!(updates.announcement.is_none(), "quiet when the user did not just enable checks");
    }

    #[test]
    fn enabling_reports_the_next_result_once() {
        let mut updates = UpdatesUi::default();
        updates.preference_changed(true);
        assert!(updates.announcement.take().unwrap().0.contains("Checking shortly"));
        assert!(!updates.finish_check(Err(Failure::Unavailable("offline".into())), true, true));
        let (text, _, notice) = updates.announcement.take().unwrap();
        assert!(text.contains("retry in 15 minutes") && notice);
        assert!(!updates.finish_check(Err(Failure::Unavailable("offline".into())), true, true));
        assert!(updates.announcement.is_none());
    }

    /// N-24b: an automatic check that fails or is cancelled while a verified
    /// download is held (offline, say) leaves "ready to install" showing.
    #[test]
    fn a_failed_background_check_keeps_the_ready_message() {
        let mut updates = UpdatesUi::default();
        let release = offer("9.1.0-beta");
        updates.finish_check(Ok(CheckResult::Available(Box::new(release.clone()))), true, true);
        updates.download = Some(Downloaded { file: "fixture".into(), staging: "fixture".into(), asset: release.manifest.installer });
        updates.message = "VineMix 9.1.0-beta is ready. Restart to update when you can pause audio.".into();
        for failure in [Failure::Unavailable("offline".into()), Failure::Cancelled] {
            assert!(!updates.finish_check(Err(failure), true, true));
            assert!(updates.message.contains("is ready"), "{}", updates.message);
            assert_eq!(updates.ready_version(), Some("9.1.0-beta"));
        }
        let (_sender, receiver) = std::sync::mpsc::channel();
        updates.job = Some(Job::Check(receiver, true));
        assert!(updates.cancel_for_quit());
        assert!(updates.message.contains("is ready"), "{}", updates.message);
        // A check the user asked for still reports its own failure.
        updates.finish_check(Err(Failure::Unavailable("offline".into())), false, true);
        assert!(updates.message.contains("Could not check"), "{}", updates.message);
    }

    #[test]
    fn header_action_appears_only_after_verification_and_clears_on_a_new_offer() {
        use crate::ui::app::tests::AppHarness;
        let mut harness = AppHarness::new(900.0, 580.0, 1.5);
        let updates = &mut harness.app.updates;
        let release = offer("9.1.0-beta");
        updates.finish_check(Ok(CheckResult::Available(Box::new(release.clone()))), false, false);
        assert!(updates.ready_version().is_none());
        updates.download = Some(Downloaded { file: "fixture".into(), staging: "fixture".into(), asset: release.manifest.installer });
        harness.frame();
        let button = harness.rect_of(Id::unique("restart-to-update")).expect("verified package header button");
        assert!(button.left() > 900.0 / 2.0 + 61.0);
        assert!(button.right() < 900.0 - 3.0 * 34.0 - 78.0 - 34.0);
        harness.app.updates.finish_check(Ok(CheckResult::Available(Box::new(offer("9.2.0-beta")))), false, false);
        assert!(harness.app.updates.ready_version().is_none());
    }

    fn scratch_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("vinemix-updates-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn manual_checks_never_record_the_daily_stamp() {
        let root = scratch_root("stamp");
        let mut updates = UpdatesUi::default();
        updates.record_check(Ok(CheckResult::UpToDate("Up to date.".into())), false, true, &root);
        assert!(updates.announcement.is_none());
        assert!(updates.last_check.is_some(), "the window still shows when it last checked");
        assert!(read_stamp(&root).is_none(), "a manual check leaves the daily schedule alone");
        updates.record_check(Err(Failure::Unavailable("offline".into())), true, true, &root);
        assert!(read_stamp(&root).is_none(), "a failed automatic check is retried, not counted");
        updates.record_check(Ok(CheckResult::UpToDate("Up to date.".into())), true, true, &root);
        assert!(read_stamp(&root).is_some(), "an automatic check that reached GitHub counts for the day");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// AUD-07: only the first schedule of a foreground launch checks at once.
    #[test]
    fn cold_start_timing_is_used_once() {
        let root = scratch_root("schedule");
        let mut updates = UpdatesUi { cold_start: true, ..Default::default() };
        updates.schedule(true, &root);
        assert!(updates.next_automatic.is_some_and(|at| at <= Instant::now()), "a foreground launch checks at once");
        assert!(!updates.respect_stamp);
        updates.schedule(false, &root);
        assert!(updates.next_automatic.is_none());
        updates.schedule(true, &root);
        assert!(updates.respect_stamp, "enabled again later: the daily stamp is honoured");
        assert!(updates.next_automatic.is_some_and(|at| at > Instant::now() + Duration::from_secs(20)));
    }

    /// AUD-01: the download preference is not the check preference.
    #[test]
    fn unticking_automatic_downloads_keeps_automatic_checks() {
        let mut mixer = crate::mixer::MixerState::new(true);
        let mut updates = UpdatesUi::default();
        updates.set_automatic_downloads(&mut mixer, true);
        assert!(mixer.automatically_check_for_updates() && mixer.automatically_download_updates());
        assert!(updates.announcement.take().unwrap().0.contains("checks are on"), "ticking it turned the checks on");
        assert_eq!(updates.automatic_enabled, Some(true));
        // A background download is running when the box is unticked.
        let scheduled = Instant::now() + DAILY;
        updates.next_automatic = Some(scheduled);
        updates.automatic_download_job = true;
        let cancel = Arc::clone(&updates.cancel);
        updates.set_automatic_downloads(&mut mixer, false);
        assert!(mixer.automatically_check_for_updates() && !mixer.automatically_download_updates());
        assert_eq!(updates.automatic_enabled, Some(true));
        assert_eq!(updates.next_automatic, Some(scheduled), "the daily check stays scheduled");
        assert!(updates.announcement.is_none(), "nothing claims the checks were turned off");
        assert!(cancel.load(Ordering::Acquire), "the background download stops");
        // Ticked again with checks already on: a check follows shortly.
        updates.set_automatic_downloads(&mut mixer, true);
        assert!(updates.next_automatic.is_some_and(|at| at < Instant::now() + Duration::from_secs(5)));
        assert!(updates.announcement.is_none());
    }

    /// RUST-REV-004: Quit cancels a check or download instead of silently
    /// doing nothing; only the installation handoff makes it wait.
    #[test]
    fn quit_cancels_checks_and_downloads_but_not_an_install() {
        let mut updates = UpdatesUi::default();
        assert!(updates.cancel_for_quit(), "idle never blocks quit");

        let (_check_sender, check) = std::sync::mpsc::channel();
        updates.job = Some(Job::Check(check, true));
        updates.automatic_enabled = Some(true);
        let flag = Arc::clone(&updates.cancel);
        assert!(updates.is_busy());
        assert!(updates.cancel_for_quit());
        assert!(!updates.is_busy(), "the check no longer holds the session");
        assert!(flag.load(Ordering::Acquire), "the running check was told to stop");
        assert!(updates.next_automatic.is_some(), "automatic checks resume if the quit is cancelled");

        let (_download_sender, download) = std::sync::mpsc::channel();
        updates.job = Some(Job::Download(download));
        assert!(updates.cancel_for_quit());
        assert!(!updates.is_busy());

        let (_install_sender, install) = std::sync::mpsc::channel();
        updates.job = Some(Job::Install(install));
        assert!(!updates.cancel_for_quit(), "the installation handoff is not interrupted");
        assert!(updates.is_busy());
    }

    #[test]
    fn a_new_job_cannot_un_cancel_an_older_one() {
        let mut updates = UpdatesUi::default();
        let old = Arc::clone(&updates.cancel);
        old.store(true, Ordering::Release);
        // What `start_check` and `start_download` do before spawning.
        updates.cancel = Arc::new(AtomicBool::new(false));
        assert!(old.load(Ordering::Acquire));
        assert!(!updates.cancel.load(Ordering::Acquire));
    }

    /// AUD-04: old update files are tidied once, and only in a session that
    /// started ordinarily and has its engine.
    #[test]
    fn housekeeping_runs_once_after_a_healthy_start() {
        let runs = std::cell::Cell::new(0);
        let tidy = || runs.set(runs.get() + 1);
        let mut updates = UpdatesUi::default();
        updates.tidy_when_healthy(true, tidy);
        assert_eq!(runs.get(), 0, "a preview, development or recovery session never arms it");

        updates.tidy_pending = true;
        updates.tidy_when_healthy(false, tidy);
        assert_eq!(runs.get(), 0, "not before the engine is connected");
        let (_sender, receiver) = std::sync::mpsc::channel();
        updates.job = Some(Job::Restore(receiver));
        updates.tidy_when_healthy(true, tidy);
        assert_eq!(runs.get(), 0, "not while the saved download is being checked");
        updates.job = None;
        updates.tidy_when_healthy(true, tidy);
        updates.tidy_when_healthy(true, tidy);
        assert_eq!(runs.get(), 1);
    }

    #[test]
    fn preview_never_contacts_github() {
        let mut updates = UpdatesUi::default();
        updates.set_preview(true);
        updates.open(&egui::Context::default());
        assert!(!updates.is_busy());
        assert_eq!(updates.message, "Preview only · update checks are not sent to GitHub.");
    }
}
