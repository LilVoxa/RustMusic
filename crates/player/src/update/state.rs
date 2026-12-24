//! The application's side of updates: the automatic check a few seconds after a normal start
//! and every few hours after that, Check now, what the settings and the notice show, and the request to restart.
//!
//! The check runs on its own thread and reports through a channel that
//! [`crate::app::PlayerApp::tick`] reads, so its result also arrives while the window is
//! minimised or hidden.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{CannotInstall, Config, Outcome, Progress, RestartPlan, Version, check_and_install};
use crate::audio::Repaint;

/// How long after the start the automatic check runs.
pub const AUTOMATIC_CHECK_DELAY: Duration = Duration::from_secs(5);
/// How long after a check the next automatic one runs, for a player that stays open for days.
pub const NEXT_CHECK: Duration = Duration::from_secs(6 * 60 * 60);
/// The same after GitHub could not be asked (no network yet when the computer started).
pub const NEXT_TRY: Duration = Duration::from_secs(15 * 60);

/// What the background check reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEvent {
    Progress(Progress),
    Finished(Outcome),
}

/// Where the state of updates is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    /// Nothing looked for yet in this run.
    NotChecked,
    Working(Progress),
    Done(Outcome),
}

impl UpdateStatus {
    /// The status line of the settings.
    pub fn text(&self) -> String {
        match self {
            Self::NotChecked => format!(
                "RustMusic {} has not looked for a new version yet.",
                Version::running()
            ),
            Self::Working(progress) => progress.text(),
            Self::Done(outcome) => outcome.text(),
        }
    }
}

/// The restart asked for, read by [`crate::run`] once the window has closed.
pub type RestartSlot = Arc<Mutex<Option<RestartPlan>>>;

/// The state of updates in the application.
pub struct Updates {
    status: UpdateStatus,
    sender: Sender<UpdateEvent>,
    events: Receiver<UpdateEvent>,
    /// Whether this run may go online for updates (the real program; never tests or the
    /// self-test).
    allowed: bool,
    /// When the next automatic check is due; none while one runs, or once a restart is waited
    /// for.
    automatic_at: Option<Instant>,
    /// "Later" was pressed on the notice of an installed version.
    installed_notice_hidden: bool,
    /// "Later" was pressed on the notice of a version that was not installed.
    available_notice_hidden: bool,
    restart: RestartSlot,
    restart_requested: bool,
}

/// The notice about updates, over the page just above the floating player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateNotice {
    /// A newer program is in place: the text, with Restart now and Later.
    Restart(String),
    /// A new version exists but was not installed: the text, with Open the releases page and
    /// Later.
    Available(String),
}

impl Updates {
    /// The state at start. When `allowed`, an automatic check is due
    /// [`AUTOMATIC_CHECK_DELAY`] after `now` (it runs only if the setting is still on then).
    pub fn new(allowed: bool, now: Instant) -> Self {
        let (sender, events) = mpsc::channel();
        Self {
            status: UpdateStatus::NotChecked,
            sender,
            events,
            allowed,
            automatic_at: allowed.then(|| now + AUTOMATIC_CHECK_DELAY),
            installed_notice_hidden: false,
            available_notice_hidden: false,
            restart: RestartSlot::default(),
            restart_requested: false,
        }
    }

    pub fn status(&self) -> &UpdateStatus {
        &self.status
    }

    /// A sender of events, as the background check uses (tests send their own).
    pub fn sender(&self) -> Sender<UpdateEvent> {
        self.sender.clone()
    }

    /// Whether a check is running.
    pub fn is_working(&self) -> bool {
        matches!(self.status, UpdateStatus::Working(_))
    }

    /// The version installed in this run, waiting for a restart.
    pub fn installed(&self) -> Option<Version> {
        match &self.status {
            UpdateStatus::Done(Outcome::Installed { version, .. }) => Some(*version),
            _ => None,
        }
    }

    /// Whether a newer program is in place and waits for a restart: installed in this run, or
    /// found already in place of this one.
    pub fn restart_pending(&self) -> bool {
        matches!(
            self.status,
            UpdateStatus::Done(Outcome::Installed { .. } | Outcome::Replaced { .. })
        )
    }

    /// Whether Check now may be pressed: nothing running, and nothing waiting for a restart
    /// (the running program was moved aside; a second update waits for the restart).
    pub fn can_check(&self) -> bool {
        !self.is_working() && !self.restart_pending()
    }

    /// The notice to show, if any (one at a time, until "Later").
    pub fn notice(&self) -> Option<UpdateNotice> {
        let UpdateStatus::Done(outcome) = &self.status else {
            return None;
        };
        match outcome {
            Outcome::Installed { version, .. } if !self.installed_notice_hidden => Some(
                UpdateNotice::Restart(format!("RustMusic {version} is installed.")),
            ),
            Outcome::Replaced { .. } if !self.installed_notice_hidden => Some(
                UpdateNotice::Restart("A newer RustMusic is already installed.".to_owned()),
            ),
            Outcome::Available {
                version,
                reason:
                    CannotInstall::NotWritable
                    | CannotInstall::Translocated
                    | CannotInstall::OtherBuild
                    | CannotInstall::NotAppImage,
            }
            | Outcome::Failed { version, .. }
                if !self.available_notice_hidden =>
            {
                Some(UpdateNotice::Available(format!(
                    "RustMusic {version} is available."
                )))
            }
            _ => None,
        }
    }

    /// Whether a notice is shown.
    pub fn notice_visible(&self) -> bool {
        self.notice().is_some()
    }

    /// "Later": the notice shown is hidden for this run.
    pub fn hide_notice(&mut self) {
        match self.notice() {
            Some(UpdateNotice::Restart(_)) => self.installed_notice_hidden = true,
            Some(UpdateNotice::Available(_)) => self.available_notice_hidden = true,
            None => {}
        }
    }

    /// Takes the events of the background check and starts the automatic check when it is
    /// due and `automatic` (the setting) is on. Returns how long until the automatic check,
    /// while it waits, so that a repaint is asked for then.
    pub fn tick(&mut self, now: Instant, automatic: bool, repaint: &Repaint) -> Option<Duration> {
        for event in self.events.try_iter() {
            match event {
                UpdateEvent::Progress(progress) => self.status = UpdateStatus::Working(progress),
                UpdateEvent::Finished(outcome) => {
                    log::info!("update: {}", outcome.report());
                    let next = match &outcome {
                        Outcome::Installed { .. } | Outcome::Replaced { .. } => None,
                        Outcome::CouldNotCheck { .. } => Some(NEXT_TRY),
                        _ => Some(NEXT_CHECK),
                    };
                    self.automatic_at = next.filter(|_| self.allowed).map(|wait| now + wait);
                    self.status = UpdateStatus::Done(outcome);
                }
            }
        }
        let due = self.automatic_at?;
        if now < due {
            return Some(due - now);
        }
        if automatic {
            self.automatic_at = None;
            self.start(repaint);
            return None;
        }
        // Switched off: it may be switched on again later in this run.
        self.automatic_at = Some(now + NEXT_CHECK);
        Some(NEXT_CHECK)
    }

    /// Check now: the same check and install, on request, also with the setting off.
    pub fn check_now(&mut self, repaint: &Repaint) {
        self.automatic_at = None;
        self.start(repaint);
    }

    fn start(&mut self, repaint: &Repaint) {
        if !self.allowed || !self.can_check() {
            return;
        }
        self.status = UpdateStatus::Working(Progress::Looking);
        let sender = self.sender.clone();
        let repaint = Arc::clone(repaint);
        let spawned = std::thread::Builder::new()
            .name("rustmusic-update".to_owned())
            .spawn(move || {
                let config = Config::from_environment();
                let progress_sender = sender.clone();
                let progress_repaint = Arc::clone(&repaint);
                let outcome = check_and_install(&config, &move |progress| {
                    let _ = progress_sender.send(UpdateEvent::Progress(progress));
                    progress_repaint();
                });
                // The window may be gone; then nobody needs the answer.
                let _ = sender.send(UpdateEvent::Finished(outcome));
                repaint();
            });
        if let Err(error) = spawned {
            log::error!("cannot start the update check: {error}");
            self.status = UpdateStatus::Done(Outcome::CouldNotCheck {
                error: error.to_string(),
            });
        }
    }

    /// The slot [`crate::run`] reads after the window has closed.
    pub fn set_restart_slot(&mut self, slot: RestartSlot) {
        self.restart = slot;
    }

    /// "Restart now": remembers how to start the new program. Returns whether there is one
    /// (then the caller closes the window).
    pub fn request_restart(&mut self) -> bool {
        let UpdateStatus::Done(Outcome::Installed { restart, .. } | Outcome::Replaced { restart }) =
            &self.status
        else {
            return false;
        };
        *self.restart.lock().unwrap_or_else(PoisonError::into_inner) = Some(restart.clone());
        self.restart_requested = true;
        true
    }

    pub fn restart_requested(&self) -> bool {
        self.restart_requested
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn no_repaint() -> Repaint {
        Arc::new(|| {})
    }

    fn installed() -> Outcome {
        Outcome::Installed {
            version: Version::new(9, 9, 9),
            restart: RestartPlan {
                program: PathBuf::from("/a/rustmusic"),
                bundle: None,
            },
        }
    }

    #[test]
    fn the_automatic_check_waits_a_few_seconds() {
        let start = Instant::now();
        // Not allowed (tests, the self-test): never due, nothing started.
        let mut updates = Updates::new(false, start);
        assert_eq!(updates.tick(start, true, &no_repaint()), None);
        assert_eq!(
            updates.tick(start + Duration::from_secs(60), true, &no_repaint()),
            None
        );
        assert_eq!(updates.status(), &UpdateStatus::NotChecked);
        updates.check_now(&no_repaint());
        assert_eq!(updates.status(), &UpdateStatus::NotChecked);

        // Allowed, with the setting turned off in the meantime: due, but nothing starts until
        // the next time.
        let mut updates = Updates::new(true, start);
        assert_eq!(
            updates.tick(start, true, &no_repaint()),
            Some(AUTOMATIC_CHECK_DELAY)
        );
        assert_eq!(
            updates.tick(start + AUTOMATIC_CHECK_DELAY, false, &no_repaint()),
            Some(NEXT_CHECK)
        );
        assert_eq!(updates.status(), &UpdateStatus::NotChecked);
        assert_eq!(
            updates.tick(start + 2 * AUTOMATIC_CHECK_DELAY, true, &no_repaint()),
            Some(NEXT_CHECK - AUTOMATIC_CHECK_DELAY)
        );
        assert_eq!(updates.status(), &UpdateStatus::NotChecked);
    }

    #[test]
    fn a_player_that_stays_open_looks_again() {
        let start = Instant::now();
        let wait_after = |outcome: Outcome| {
            let mut updates = Updates::new(true, start);
            updates.automatic_at = None;
            let finished = UpdateEvent::Finished(outcome);
            updates.sender().send(finished).unwrap();
            updates.tick(start, true, &no_repaint())
        };
        let current = Version::running();
        let up_to_date = Outcome::UpToDate {
            current,
            latest: None,
        };
        assert_eq!(wait_after(up_to_date), Some(NEXT_CHECK));
        let failed = Outcome::Failed {
            version: Version::new(9, 9, 9),
            error: "bad sum".to_owned(),
        };
        assert_eq!(wait_after(failed), Some(NEXT_CHECK));
        let offline = Outcome::CouldNotCheck {
            error: "offline".to_owned(),
        };
        assert_eq!(wait_after(offline), Some(NEXT_TRY));
        // In place: only the restart is left.
        assert_eq!(wait_after(installed()), None);
    }

    #[test]
    fn events_change_the_status_and_installed_shows_the_notice() {
        let start = Instant::now();
        let mut updates = Updates::new(false, start);
        let sender = updates.sender();
        sender
            .send(UpdateEvent::Progress(Progress::Downloading(Version::new(
                9, 9, 9,
            ))))
            .unwrap();
        updates.tick(start, true, &no_repaint());
        assert!(updates.is_working());
        assert!(!updates.can_check());
        assert_eq!(updates.status().text(), "Downloading 9.9.9…");
        assert!(!updates.notice_visible());

        sender.send(UpdateEvent::Finished(installed())).unwrap();
        updates.tick(start, true, &no_repaint());
        assert_eq!(updates.installed(), Some(Version::new(9, 9, 9)));
        assert!(updates.notice_visible());
        assert!(
            !updates.can_check(),
            "a second update waits for the restart"
        );
        updates.hide_notice();
        assert!(!updates.notice_visible());
        assert_eq!(
            updates.status().text(),
            "9.9.9 is installed. Restart RustMusic to use it."
        );
    }

    #[test]
    fn a_restart_is_only_asked_for_after_an_install() {
        let start = Instant::now();
        let slot = RestartSlot::default();
        let mut updates = Updates::new(false, start);
        updates.set_restart_slot(Arc::clone(&slot));
        assert!(!updates.request_restart());
        assert!(slot.lock().unwrap().is_none());
        updates
            .sender()
            .send(UpdateEvent::Finished(installed()))
            .unwrap();
        updates.tick(start, true, &no_repaint());
        assert!(updates.request_restart());
        assert!(updates.restart_requested());
        assert_eq!(
            slot.lock()
                .unwrap()
                .as_ref()
                .map(|plan| plan.program.clone()),
            Some(PathBuf::from("/a/rustmusic"))
        );
    }

    #[test]
    fn a_version_that_was_not_installed_has_its_own_notice() {
        let start = Instant::now();
        let v = Version::new(9, 9, 9);
        let shown = |outcome: Outcome| {
            let mut updates = Updates::new(false, start);
            updates
                .sender()
                .send(UpdateEvent::Finished(outcome))
                .unwrap();
            updates.tick(start, true, &no_repaint());
            updates.notice()
        };
        let available = Some(UpdateNotice::Available(
            "RustMusic 9.9.9 is available.".to_owned(),
        ));
        for reason in [
            CannotInstall::NotWritable,
            CannotInstall::Translocated,
            CannotInstall::OtherBuild,
            CannotInstall::NotAppImage,
        ] {
            assert_eq!(
                shown(Outcome::Available {
                    version: v,
                    reason: reason.clone()
                }),
                available,
                "{reason:?}"
            );
        }
        assert_eq!(
            shown(Outcome::Failed {
                version: v,
                error: "bad sum".to_owned()
            }),
            available
        );
        for reason in [CannotInstall::Busy, CannotInstall::NoPackage] {
            assert_eq!(
                shown(Outcome::Available {
                    version: v,
                    reason: reason.clone()
                }),
                None,
                "{reason:?}"
            );
        }
        assert_eq!(
            shown(Outcome::CouldNotCheck {
                error: "offline".to_owned()
            }),
            None
        );
        assert_eq!(
            shown(Outcome::UpToDate {
                current: v,
                latest: None
            }),
            None
        );
        assert_eq!(
            shown(installed()),
            Some(UpdateNotice::Restart(
                "RustMusic 9.9.9 is installed.".to_owned()
            ))
        );
    }

    #[test]
    fn later_hides_the_available_notice_for_this_run() {
        let start = Instant::now();
        let mut updates = Updates::new(false, start);
        let failed = Outcome::Failed {
            version: Version::new(9, 9, 9),
            error: "bad sum".to_owned(),
        };
        updates
            .sender()
            .send(UpdateEvent::Finished(failed.clone()))
            .unwrap();
        updates.tick(start, true, &no_repaint());
        assert!(updates.notice_visible());
        assert!(updates.can_check());
        assert!(!updates.request_restart());
        updates.hide_notice();
        assert!(!updates.notice_visible());
        // Asked again: still hidden in this run; an install shows its own notice.
        updates
            .sender()
            .send(UpdateEvent::Finished(failed))
            .unwrap();
        updates.tick(start, true, &no_repaint());
        assert!(!updates.notice_visible());
        updates
            .sender()
            .send(UpdateEvent::Finished(installed()))
            .unwrap();
        updates.tick(start, true, &no_repaint());
        assert!(matches!(updates.notice(), Some(UpdateNotice::Restart(_))));
    }

    #[test]
    fn a_replaced_program_behaves_like_an_install() {
        let start = Instant::now();
        let slot = RestartSlot::default();
        let mut updates = Updates::new(false, start);
        updates.set_restart_slot(Arc::clone(&slot));
        updates
            .sender()
            .send(UpdateEvent::Finished(Outcome::Replaced {
                restart: RestartPlan {
                    program: PathBuf::from("/a/rustmusic"),
                    bundle: None,
                },
            }))
            .unwrap();
        updates.tick(start, true, &no_repaint());
        assert_eq!(
            updates.notice(),
            Some(UpdateNotice::Restart(
                "A newer RustMusic is already installed.".to_owned()
            ))
        );
        assert!(updates.restart_pending());
        assert!(!updates.can_check());
        assert!(updates.request_restart());
        assert!(slot.lock().unwrap().is_some());
    }
}
