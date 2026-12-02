// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One background worker for stable release checks, downloads and handoff.

use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use velopack::locator::VelopackLocatorConfig;

use crate::update_install;
use crate::update_trust::{
    Target, TrustError, TrustStore, VerifiedManager, VerifiedSource, private_directory,
};

pub use crate::update_install::Unavailable;

const AUTO_INTERVAL: Duration = Duration::from_hours(24);
const CHECK_INTERVAL: Duration = Duration::from_secs(15);
const RATE_LIMIT_INTERVAL: Duration = Duration::from_mins(5);
const SETTINGS_MAX_BYTES: u64 = 4096;

type Notify = Arc<dyn Fn(Status) + Send + Sync>;

/// Identifies one accepted request to change an update preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreferenceRequest(pub(crate) u64);

/// A snapshot for the update controls.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Status {
    /// Whether Studio checks and downloads automatically.
    pub automatic: bool,
    /// The current operation or result.
    pub stage: Stage,
    pub(crate) preference_reply: Option<(PreferenceRequest, bool)>,
}

/// Update status. Only a verified package can reach Ready.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Stage {
    /// Studio is checking the local installation.
    Detecting,
    /// This installation cannot use managed updates.
    Unavailable(Unavailable),
    /// No check has started in this session.
    Idle,
    /// A release check is in progress.
    Checking,
    /// The installed version is current.
    Current,
    /// A release is available. The download can start when media work stops.
    Available {
        /// Verified stable release version.
        version: String,
    },
    /// A package is downloading.
    Downloading {
        /// Verified stable release version.
        version: String,
        /// Download percentage, from 0 to 100.
        percent: u8,
    },
    /// The package is verified and can be installed after safe shutdown.
    Ready {
        /// Verified stable release version.
        version: String,
    },
    /// The user chose to defer this release.
    Deferred {
        /// Verified stable release version.
        version: String,
    },
    /// The check or download stopped.
    Failed(Failure),
    /// Studio is verifying the package and starting the updater.
    Applying,
    /// The updater is waiting for this process to exit.
    ApplyLaunched,
    /// The handoff failed. The verified source remains available for retry.
    ApplyFailed {
        /// Verified stable release version.
        version: String,
        /// Reason for the failure.
        failure: Failure,
    },
}

/// A recoverable failure that can be shown without local paths or server text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// Studio cannot resolve or reach the update server.
    Offline,
    /// The server asked Studio to limit requests.
    RateLimited,
    /// The server could not serve the release.
    Server,
    /// Release verification failed.
    Verification,
    /// Studio cannot replace the installed application.
    InstallationReadOnly,
    /// Settings or package storage is unavailable.
    Storage,
    /// The new settings are visible, but Studio could not confirm their durability.
    SettingsDurability,
    /// Studio could not initialize its update settings or package cache.
    SettingsUnavailable,
    /// Studio could not start the background worker.
    Worker,
    /// A check ran too recently.
    RetryLater,
    /// An active task prevents handoff.
    MediaBusy,
    /// The updater could not start.
    Apply,
}

impl Failure {
    /// Explanation for the update controls.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Offline => "Studio cannot reach the update server. Check your connection.",
            Self::RateLimited => "The update server is busy. Try again in five minutes.",
            Self::Server => "The update server could not provide the release. Try again later.",
            Self::Verification => "Studio could not verify the update.",
            Self::InstallationReadOnly => Unavailable::ReadOnly.message(),
            Self::Storage => "Studio could not read or save its update data.",
            Self::SettingsDurability => {
                "Studio changed its update data. It could not confirm the save to disk."
            }
            Self::SettingsUnavailable => {
                "Studio cannot open its update data. Check the data folder. Restart Studio."
            }
            Self::Worker => "Studio could not start the update worker.",
            Self::RetryLater => "A check ran recently. Try again later.",
            Self::MediaBusy => "Wait for media work to finish before installing the update.",
            Self::Apply => "Studio could not start the updater. Try again later.",
        }
    }

    fn from_trust(error: TrustError) -> Self {
        match error {
            TrustError::Network => Self::Offline,
            TrustError::Http(429) => Self::RateLimited,
            TrustError::Http(_) => Self::Server,
            TrustError::InstallationReadOnly => Self::InstallationReadOnly,
            TrustError::Storage => Self::Storage,
            _ => Self::Verification,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    automatic: bool,
    last_success: Option<u64>,
    // A verified release that still needs a download or revalidation.
    pending: Option<String>,
    deferred: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            automatic: true,
            last_success: None,
            pending: None,
            deferred: None,
        }
    }
}

impl Settings {
    fn read(path: &Path) -> io::Result<Self> {
        match fs::File::open(path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(SETTINGS_MAX_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > SETTINGS_MAX_BYTES {
                    return Err(io::Error::other("The update settings file is too large."));
                }
                Ok(serde_json::from_slice(&bytes)?)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    fn due(&self, now: u64) -> bool {
        self.pending.is_some()
            || self
                .last_success
                .is_none_or(|last| last > now || now - last >= AUTO_INTERVAL.as_secs())
    }
}

fn now_epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Kind {
    Automatic,
    Manual,
    Apply,
}

struct Admission {
    flight: Option<(Kind, Arc<AtomicBool>)>,
    automatic_allowed: bool,
    automatic_request: Option<PreferenceRequest>,
    media_busy: bool,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            flight: None,
            automatic_allowed: true,
            automatic_request: None,
            media_busy: false,
        }
    }
}

#[derive(Default)]
struct Controls {
    admission: Mutex<Admission>,
    next_preference: AtomicU64,
    apply_available: AtomicBool,
    closing: AtomicBool,
}

impl Controls {
    fn begin(self: &Arc<Self>, kind: Kind) -> Option<Flight> {
        let mut admission = self.admission.lock().ok()?;
        if admission.flight.is_some()
            || (kind == Kind::Automatic && !admission.automatic_allowed)
            || self.closing.load(Ordering::Acquire)
        {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        admission.flight = Some((kind, Arc::clone(&cancel)));
        Some(Flight {
            controls: Arc::clone(self),
            cancel,
            kind,
        })
    }

    fn set_media_busy(&self, busy: bool) -> bool {
        self.admission
            .lock()
            .is_ok_and(|mut admission| std::mem::replace(&mut admission.media_busy, busy))
    }

    fn media_busy(&self) -> bool {
        self.admission
            .lock()
            .map_or(true, |admission| admission.media_busy)
    }

    fn next_preference(&self) -> PreferenceRequest {
        PreferenceRequest(self.next_preference.fetch_add(1, Ordering::Relaxed))
    }

    fn set_automatic(
        &self,
        request: PreferenceRequest,
        enabled: bool,
        submit: impl FnOnce() -> bool,
    ) -> bool {
        let Ok(mut admission) = self.admission.lock() else {
            return false;
        };
        if !submit() {
            return false;
        }
        admission.automatic_allowed = enabled;
        admission.automatic_request = Some(request);
        if !enabled && let Some((Kind::Automatic, cancel)) = admission.flight.as_ref() {
            cancel.store(true, Ordering::Release);
        }
        true
    }

    fn settle_automatic(&self, request: PreferenceRequest, enabled: bool) -> bool {
        let Ok(mut admission) = self.admission.lock() else {
            return false;
        };
        if admission.automatic_request != Some(request) {
            return false;
        }
        admission.automatic_allowed = enabled;
        true
    }

    fn cancel(&self, matches: impl FnOnce(Kind) -> bool) {
        if let Ok(admission) = self.admission.lock()
            && let Some((kind, cancel)) = admission.flight.as_ref()
            && matches(*kind)
        {
            cancel.store(true, Ordering::Release);
        }
    }
}

struct Flight {
    controls: Arc<Controls>,
    cancel: Arc<AtomicBool>,
    kind: Kind,
}

impl Flight {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn admit_download(&self) -> bool {
        self.controls.admission.lock().is_ok_and(|admission| {
            !admission.media_busy
                && (self.kind != Kind::Automatic || admission.automatic_allowed)
                && !self.cancelled()
        })
    }

    fn finish(&self) {
        if let Ok(mut admission) = self.controls.admission.lock()
            && admission
                .flight
                .as_ref()
                .is_some_and(|(_, cancel)| Arc::ptr_eq(cancel, &self.cancel))
        {
            admission.flight = None;
        }
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.finish();
    }
}

enum Command {
    Check(Flight),
    Wake,
    Automatic(PreferenceRequest, bool),
    Defer(Flight, PreferenceRequest),
    Handoff(Flight, bool),
}

/// Handle for the updater. All operations return before doing disk or network I/O.
pub struct Service {
    send: SyncSender<Command>,
    controls: Arc<Controls>,
}

impl Service {
    /// Starts local detection and an automatic check if the managed build is due.
    #[must_use]
    pub fn start(
        data_dir: Option<&Path>,
        media_busy: bool,
        notify: impl Fn(Status) + Send + Sync + 'static,
    ) -> Self {
        let notify: Notify = Arc::new(notify);
        let (send, receive) = mpsc::sync_channel(16);
        let controls = Arc::new(Controls {
            admission: Mutex::new(Admission {
                media_busy,
                ..Admission::default()
            }),
            ..Controls::default()
        });
        let data_dir = data_dir.map(Path::to_owned);
        let worker_controls = Arc::clone(&controls);
        let worker_notify = Arc::clone(&notify);
        notify(Status {
            automatic: false,
            preference_reply: None,
            stage: Stage::Detecting,
        });
        if std::thread::Builder::new()
            .name("studio-updates".to_owned())
            .spawn(move || {
                if let Some(worker) =
                    Worker::open(data_dir.as_deref(), worker_controls, worker_notify)
                {
                    worker.run(&receive);
                }
            })
            .is_err()
        {
            notify(Status {
                automatic: false,
                preference_reply: None,
                stage: Stage::Failed(Failure::Worker),
            });
        }
        Self { send, controls }
    }

    /// Requests a manual check. Returns false if a request is already in progress.
    #[must_use]
    pub fn check(&self, media_busy: bool) -> bool {
        self.set_media_busy(media_busy);
        self.controls
            .begin(Kind::Manual)
            .is_some_and(|flight| self.send.try_send(Command::Check(flight)).is_ok())
    }

    /// Pauses download admission during media work. Wakes the updater on idle.
    pub fn set_media_busy(&self, busy: bool) {
        if self.controls.set_media_busy(busy) && !busy {
            let _ = self.send.try_send(Command::Wake);
        }
    }

    /// Requests an automatic update preference change.
    #[must_use]
    pub fn set_automatic(&self, enabled: bool) -> Option<PreferenceRequest> {
        let request = self.controls.next_preference();
        self.controls
            .set_automatic(request, enabled, || {
                self.send
                    .try_send(Command::Automatic(request, enabled))
                    .is_ok()
            })
            .then_some(request)
    }

    /// Cancels a check or download so pending settings can save before exit.
    pub fn cancel_transfer_for_quit(&self) {
        self.controls.cancel(|kind| kind != Kind::Apply);
    }

    /// Requests that Studio keep the current version until another manual check
    /// or a newer release arrives.
    #[must_use]
    pub fn defer(&self) -> Option<PreferenceRequest> {
        let request = self.controls.next_preference();
        self.controls
            .begin(Kind::Manual)
            .is_some_and(|flight| self.send.try_send(Command::Defer(flight, request)).is_ok())
            .then_some(request)
    }

    pub(crate) fn handoff_ready(&self) -> bool {
        !self.controls.media_busy() && self.controls.apply_available.load(Ordering::Acquire)
    }

    /// Requests a verified handoff. The caller must complete all shutdown
    /// checks before calling this method, and exit only after [`Stage::ApplyLaunched`].
    #[must_use]
    pub fn handoff(&self, restart: bool) -> bool {
        self.handoff_ready()
            && self.controls.begin(Kind::Apply).is_some_and(|flight| {
                self.send
                    .try_send(Command::Handoff(flight, restart))
                    .is_ok()
            })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.controls.closing.store(true, Ordering::Release);
        self.controls.cancel(|_| true);
    }
}

struct Ready {
    source: Arc<VerifiedSource>,
    manager: VerifiedManager,
}

struct Worker {
    controls: Arc<Controls>,
    notify: Notify,
    settings_path: PathBuf,
    settings: Settings,
    locator: VelopackLocatorConfig,
    next_check: Option<Instant>,
    available: Option<(VerifiedSource, Kind)>,
    ready: Option<Ready>,
    stage: Stage,
}

impl Worker {
    fn open(data_dir: Option<&Path>, controls: Arc<Controls>, notify: Notify) -> Option<Self> {
        let mut locator = match update_install::installed() {
            Ok(locator) => locator,
            Err(reason) => {
                notify(Status {
                    automatic: false,
                    preference_reply: None,
                    stage: Stage::Unavailable(reason),
                });
                return None;
            }
        };
        let Some(data_dir) = data_dir else {
            notify(Status {
                automatic: false,
                preference_reply: None,
                stage: Stage::Unavailable(Unavailable::NoDataFolder),
            });
            return None;
        };
        if !update_install::can_replace(&locator) {
            notify(Status {
                automatic: false,
                preference_reply: None,
                stage: Stage::Unavailable(Unavailable::ReadOnly),
            });
            return None;
        }
        let settings_path = data_dir.join("updates.json");
        locator.PackagesDir = data_dir.join("verified-update-packages");
        let settings = Settings::read(&settings_path).and_then(|settings| {
            private_directory(&locator.PackagesDir).map_err(io::Error::other)?;
            Ok(settings)
        });
        let Ok(settings) = settings else {
            notify(Status {
                automatic: false,
                preference_reply: None,
                stage: Stage::Failed(Failure::SettingsUnavailable),
            });
            return None;
        };
        Some(Self {
            controls,
            notify,
            settings_path,
            settings,
            locator,
            next_check: None,
            available: None,
            ready: None,
            stage: Stage::Idle,
        })
    }

    fn run(mut self, receive: &Receiver<Command>) {
        self.publish(Stage::Idle);
        self.check_if_due();
        while let Ok(command) = receive.recv() {
            match command {
                Command::Check(flight) => self.check(&flight),
                Command::Wake => {}
                Command::Automatic(request, enabled) => {
                    if self.automatic(request, enabled) {
                        self.check_if_due();
                    }
                }
                Command::Defer(_flight, request) => {
                    let saved = self.defer();
                    self.notify_preference(request, saved);
                }
                Command::Handoff(flight, restart) => self.apply(&flight, restart),
            }
            if let Some((_, kind)) = self.available.as_ref()
                && !self.controls.media_busy()
                && let Some(flight) = self.controls.begin(*kind)
            {
                self.download(&flight);
            }
        }
    }

    fn due_automatic(&self) -> Option<Flight> {
        if self.settings.automatic
            && self.available.is_none()
            && self.ready.is_none()
            && self.settings.due(now_epoch_seconds())
        {
            return self.controls.begin(Kind::Automatic);
        }
        None
    }

    fn check_if_due(&mut self) {
        if let Some(flight) = self.due_automatic() {
            self.check(&flight);
        }
    }

    fn publish(&mut self, stage: Stage) {
        self.controls.apply_available.store(
            self.ready.is_some()
                && matches!(stage, Stage::Ready { .. } | Stage::ApplyFailed { .. }),
            Ordering::Release,
        );
        self.stage = stage;
        (self.notify)(Status {
            automatic: self.settings.automatic,
            preference_reply: None,
            stage: self.stage.clone(),
        });
    }

    fn notify_preference(&self, request: PreferenceRequest, saved: bool) {
        (self.notify)(Status {
            automatic: self.settings.automatic,
            stage: self.stage.clone(),
            preference_reply: Some((request, saved)),
        });
    }

    fn store(&mut self, settings: Settings) -> bool {
        self.store_with_sync(settings, crate::journal::sync_parent)
    }

    fn store_with_sync(
        &mut self,
        settings: Settings,
        sync: impl FnOnce(&Path) -> io::Result<()>,
    ) -> bool {
        let replaced = serde_json::to_vec(&settings)
            .map_err(io::Error::from)
            .and_then(|bytes| crate::journal::replace_atomically(&self.settings_path, &bytes));
        let failure = if replaced.is_ok() {
            // Rename already changed the file. Keep reporting and enforcing
            // those contents even if the directory sync fails.
            self.settings = settings;
            if sync(&self.settings_path).is_ok() {
                return true;
            }
            Failure::SettingsDurability
        } else {
            Failure::Storage
        };
        self.available = None;
        self.ready = None;
        self.next_check = None;
        self.publish(Stage::Failed(failure));
        false
    }

    fn automatic(&mut self, request: PreferenceRequest, enabled: bool) -> bool {
        let mut settings = self.settings.clone();
        settings.automatic = enabled;
        let saved = self.store(settings);
        let latest = self
            .controls
            .settle_automatic(request, self.settings.automatic);
        self.notify_preference(request, saved);
        saved && enabled && latest
    }

    fn defer(&mut self) -> bool {
        let Some(source) = self
            .ready
            .as_ref()
            .map(|ready| ready.source.as_ref())
            .or_else(|| self.available.as_ref().map(|(source, _)| source))
        else {
            return false;
        };
        let version = source.version().to_owned();
        let mut settings = self.settings.clone();
        settings.deferred = Some(version.clone());
        settings.pending = None;
        if self.store(settings) {
            self.available = None;
            self.ready = None;
            self.publish(Stage::Deferred { version });
            return true;
        }
        false
    }

    fn check(&mut self, flight: &Flight) {
        if flight.cancelled() || self.ready.is_some() {
            return;
        }
        let now = Instant::now();
        if self.next_check.is_some_and(|deadline| deadline > now) {
            if self.available.is_none()
                && !matches!(self.stage, Stage::Failed(Failure::RateLimited))
            {
                self.publish(Stage::Failed(Failure::RetryLater));
            }
            return;
        }
        self.available = None;
        #[cfg(target_os = "macos")]
        if !update_install::can_replace(&self.locator) {
            self.publish(Stage::Unavailable(Unavailable::ReadOnly));
            return;
        }
        self.publish(Stage::Checking);
        let result = TrustStore::production().and_then(|trust| {
            VerifiedSource::discover(
                &trust,
                Target::current(),
                env!("CARGO_PKG_VERSION"),
                &self.locator.PackagesDir,
                &flight.cancel,
            )
        });
        self.next_check = Some(Instant::now() + CHECK_INTERVAL);
        if flight.cancelled() {
            self.publish(Stage::Idle);
            return;
        }
        match result {
            Ok(source) => self.discovered(source, flight),
            Err(error) => self.failed(error),
        }
    }

    fn discovered(&mut self, source: Option<VerifiedSource>, flight: &Flight) {
        let mut settings = self.settings.clone();
        settings.last_success = Some(now_epoch_seconds());
        let Some(source) = source else {
            settings.pending = None;
            settings.deferred = None;
            if self.store(settings) {
                self.publish(Stage::Current);
            }
            return;
        };
        let version = source.version().to_owned();
        if flight.kind == Kind::Automatic && settings.deferred.as_deref() == Some(&version) {
            if self.store(settings) {
                self.publish(Stage::Deferred { version });
            }
            return;
        }
        settings.deferred = None;
        settings.pending = Some(version.clone());
        if self.store(settings) {
            self.available = Some((source, flight.kind));
            self.publish(Stage::Available { version });
            if !self.controls.media_busy() {
                self.download(flight);
            }
        }
    }

    fn download(&mut self, flight: &Flight) {
        let Some((source, kind)) = self.available.take() else {
            return;
        };
        if flight.cancelled() || (kind == Kind::Automatic && !self.settings.automatic) {
            self.publish(Stage::Idle);
            return;
        }
        let version = source.version().to_owned();
        let manager = match source.manager(self.locator.clone()) {
            Ok(manager) => manager,
            Err(error) => {
                self.failed(error);
                return;
            }
        };
        // This is the transfer admission point. Setting media busy before
        // this point defers the package. Setting it later lets the transfer finish.
        if !flight.admit_download() {
            if flight.cancelled() {
                self.publish(Stage::Idle);
            } else {
                self.available = Some((source, kind));
            }
            return;
        }
        let source = Arc::new(source);
        let result = {
            self.publish(Stage::Downloading {
                version: version.clone(),
                percent: 0,
            });
            source.download(&manager, &flight.cancel, &|percent| {
                (self.notify)(Status {
                    automatic: self.settings.automatic,
                    preference_reply: None,
                    stage: Stage::Downloading {
                        version: version.clone(),
                        percent,
                    },
                });
            })
        };
        if flight.cancelled() {
            self.publish(Stage::Idle);
            return;
        }
        match result {
            Ok(()) => {
                self.ready = Some(Ready { source, manager });
                flight.finish();
                self.publish(Stage::Ready { version });
            }
            Err(error) => self.failed(error),
        }
    }

    fn failed(&mut self, error: TrustError) {
        let failure = Failure::from_trust(error);
        let interval = if failure == Failure::RateLimited {
            RATE_LIMIT_INTERVAL
        } else {
            CHECK_INTERVAL
        };
        self.next_check = Some(Instant::now() + interval);
        self.publish(Stage::Failed(failure));
    }

    fn apply(&mut self, flight: &Flight, restart: bool) {
        let Some(ready) = self.ready.take() else {
            return;
        };
        let version = ready.source.version().to_owned();
        self.publish(Stage::Applying);
        if self.controls.media_busy() {
            self.ready = Some(ready);
            self.publish(Stage::ApplyFailed {
                version,
                failure: Failure::MediaBusy,
            });
            return;
        }
        let result = if flight.cancelled() {
            Err(TrustError::Cancelled)
        } else {
            ready.source.wait_exit_then_apply(&ready.manager, restart)
        };
        match result {
            Ok(()) => self.publish(Stage::ApplyLaunched),
            Err(error) => {
                let failure = if matches!(error, TrustError::Manager | TrustError::Cancelled) {
                    self.ready = Some(ready);
                    Failure::Apply
                } else {
                    self.next_check = None;
                    Failure::from_trust(error)
                };
                self.publish(Stage::ApplyFailed { version, failure });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn one_operation_owns_admission_and_receives_cancellation() {
        let controls = Arc::new(Controls::default());
        let Some(automatic) = controls.begin(Kind::Automatic) else {
            unreachable!("First check must acquire admission.");
        };
        assert!(controls.begin(Kind::Manual).is_none());
        assert!(controls.begin(Kind::Apply).is_none());
        controls.cancel(|kind| kind == Kind::Automatic);
        assert!(automatic.cancelled());
        assert!(controls.begin(Kind::Manual).is_none());
        automatic.finish();

        let Some(manual) = controls.begin(Kind::Manual) else {
            unreachable!("Manual check must acquire released admission.");
        };
        drop(automatic);
        assert!(controls.begin(Kind::Apply).is_none());
        controls.cancel(|kind| kind == Kind::Automatic);
        assert!(!manual.cancelled());
        controls.closing.store(true, Ordering::Release);
        controls.cancel(|_| true);
        assert!(manual.cancelled());
        drop(manual);
        assert!(controls.begin(Kind::Manual).is_none());
    }

    #[test]
    fn opting_out_blocks_automatic_admission_before_the_worker_saves() {
        let (send, receive) = mpsc::sync_channel(2);
        let service = Service {
            send,
            controls: Arc::new(Controls::default()),
        };
        service.set_media_busy(true);
        service.set_media_busy(false);
        assert!(service.set_automatic(false).is_some());
        assert!(matches!(receive.try_recv(), Ok(Command::Wake)));
        assert!(service.controls.begin(Kind::Automatic).is_none());
        assert!(matches!(
            receive.try_recv(),
            Ok(Command::Automatic(_, false))
        ));
        assert!(service.controls.begin(Kind::Manual).is_some());
        assert!(service.set_automatic(true).is_some());
        assert!(service.controls.begin(Kind::Automatic).is_some());
    }

    fn worker_for_preferences(
        settings_path: PathBuf,
        automatic: bool,
    ) -> (Worker, Receiver<Status>) {
        let (notify, receive) = mpsc::channel();
        (
            Worker {
                controls: Arc::new(Controls::default()),
                notify: Arc::new(move |status| {
                    let _ = notify.send(status);
                }),
                settings_path,
                settings: Settings {
                    automatic,
                    ..Settings::default()
                },
                locator: VelopackLocatorConfig::default(),
                next_check: None,
                available: None,
                ready: None,
                stage: Stage::Idle,
            },
            receive,
        )
    }

    #[test]
    fn saved_opt_in_acknowledges_before_admitting_a_due_check() {
        let scratch = Scratch::new("opt-in-due");
        let (mut worker, statuses) = worker_for_preferences(scratch.path("settings.json"), false);
        assert!(worker.due_automatic().is_none());

        let request = worker.controls.next_preference();
        assert!(worker.controls.set_automatic(request, true, || true));
        assert!(worker.due_automatic().is_none());
        assert!(worker.automatic(request, true));
        assert!(Settings::read(&worker.settings_path).is_ok_and(|settings| settings.automatic));
        assert!(statuses.try_recv().is_ok_and(|status| {
            status.automatic
                && status.stage == Stage::Idle
                && status.preference_reply == Some((request, true))
        }));
        assert!(worker.due_automatic().is_some());

        worker.settings.last_success = Some(now_epoch_seconds());
        assert!(worker.due_automatic().is_none());
    }

    #[test]
    fn failed_opt_out_restores_the_saved_gate_only_for_the_latest_request() {
        let scratch = Scratch::new("opt-out-save-failure");
        // A directory at the settings path makes replacement fail.
        let path = scratch.path("settings.json");
        assert!(fs::create_dir(&path).is_ok());
        let (mut worker, statuses) = worker_for_preferences(path, true);
        let older = worker.controls.next_preference();
        let latest = worker.controls.next_preference();
        assert!(worker.controls.set_automatic(older, false, || true));
        assert!(worker.controls.set_automatic(latest, false, || true));
        assert!(!worker.automatic(older, false));
        assert!(worker.due_automatic().is_none());
        assert!(worker.controls.begin(Kind::Manual).is_some());
        assert!(!worker.automatic(latest, false));
        assert!(worker.due_automatic().is_some());

        let replies: Vec<_> = statuses
            .try_iter()
            .filter_map(|status| {
                status
                    .preference_reply
                    .map(|reply| (status.automatic, reply))
            })
            .collect();
        assert_eq!(replies, [(true, (older, false)), (true, (latest, false))]);
    }

    #[test]
    fn failed_directory_sync_preserves_the_visible_replacement() {
        let scratch = Scratch::new("opt-out-sync-failure");
        let (mut worker, statuses) = worker_for_preferences(scratch.path("settings.json"), true);
        let request = worker.controls.next_preference();
        assert!(worker.controls.set_automatic(request, false, || true));
        let settings = Settings {
            automatic: false,
            ..worker.settings.clone()
        };
        assert!(!worker.store_with_sync(settings, |path| {
            assert!(Settings::read(path).is_ok_and(|settings| !settings.automatic));
            Err(io::Error::other("The directory sync failed."))
        }));
        assert!(!worker.settings.automatic);
        assert!(
            worker
                .controls
                .settle_automatic(request, worker.settings.automatic)
        );
        assert!(worker.controls.begin(Kind::Automatic).is_none());
        assert!(worker.controls.begin(Kind::Manual).is_some());
        assert!(statuses.try_recv().is_ok_and(|status| {
            !status.automatic && status.stage == Stage::Failed(Failure::SettingsDurability)
        }));
    }

    #[test]
    fn new_media_work_blocks_a_discovered_package_until_idle() {
        let controls = Arc::new(Controls::default());
        let Some(flight) = controls.begin(Kind::Automatic) else {
            unreachable!("Discovery must acquire admission.");
        };
        assert!(!controls.set_media_busy(true));
        assert!(!flight.admit_download());
        assert!(controls.set_media_busy(false));
        assert!(flight.admit_download());
    }

    #[test]
    fn handoff_requires_ready_and_idle_media() {
        let (send, receive) = mpsc::sync_channel(2);
        let service = Service {
            send,
            controls: Arc::new(Controls::default()),
        };
        assert!(!service.handoff(true));
        service
            .controls
            .apply_available
            .store(true, Ordering::Release);
        service.set_media_busy(true);
        assert!(!service.handoff(true));
        service.set_media_busy(false);
        assert!(service.handoff(true));
        assert!(matches!(receive.try_recv(), Ok(Command::Wake)));
        assert!(matches!(receive.try_recv(), Ok(Command::Handoff(_, true))));
    }

    #[test]
    fn settings_preserve_opt_out_and_pending_revalidation_across_restart() {
        let scratch = Scratch::new("update-settings");
        let path = scratch.path("updates.json");
        let now = 100_000;
        let mut settings = Settings::read(&path).unwrap_or_else(|error| unreachable!("{error}"));
        assert!(settings.automatic);
        assert!(settings.due(now));
        settings.automatic = false;
        settings.last_success = Some(now);
        settings.pending = Some("1.2.3".to_owned());
        let encoded = serde_json::to_vec(&settings);
        assert!(encoded.is_ok());
        assert!(crate::journal::write_atomically(&path, &encoded.unwrap_or_default()).is_ok());
        let mut loaded = Settings::read(&path).unwrap_or_else(|error| unreachable!("{error}"));
        assert!(!loaded.automatic);
        assert!(loaded.due(now));
        loaded.pending = None;
        assert!(!loaded.due(now));
        assert!(loaded.due(now + AUTO_INTERVAL.as_secs()));
        assert!(loaded.due(now - 1));
    }

    #[test]
    fn storage_rejects_an_oversized_preference_file() {
        let scratch = Scratch::new("update-settings-large");
        let path = scratch.path("updates.json");
        assert!(fs::write(&path, [b' '; 4097]).is_ok());
        assert!(Settings::read(&path).is_err());
    }
}
