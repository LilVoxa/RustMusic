//! Discord Rich Presence: while a track plays, the Discord program running on this computer
//! shows "Listening to RustMusic" on the user's profile, with the title, the artist, the cover
//! and how far the track has played.
//!
//! Everything goes through Discord's local connection (a named pipe on Windows, a Unix socket
//! elsewhere) on a thread of its own: the window never waits for Discord. The application
//! tells the thread what it wants shown (the newest wish wins); the thread connects when
//! Discord runs, tries again every half minute when it does not, paces the updates, and says
//! whether it is connected. No account, token or secret is involved.

pub mod activity;
pub mod covers;
pub mod hold;
pub mod ipc;
pub mod pacing;

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

pub use activity::Activity;
use ipc::{Opcode, Transport};
use pacing::Pacer;

use crate::audio::Repaint;

/// The ID of the "RustMusic" application registered on Discord. It is a public identifier
/// (Discord shows it to anyone), not a secret: it only tells Discord which application's name
/// to show in "Listening to RustMusic".
pub const APPLICATION_ID: &str = "1578867972728946688";

/// The logo's web address, shown when the album's cover is not known: the 1024-pixel logo in
/// the repository, at this version's tag.
pub const LOGO_URL: &str = concat!(
    "https://raw.githubusercontent.com/LilVoxa/RustMusic/",
    env!("CARGO_PKG_VERSION"),
    "/assets/icon-1024.png"
);

/// How long to wait for Discord's answer to the handshake.
const HANDSHAKE_TIME: Duration = Duration::from_secs(3);
/// How long closing may take when the program exits.
const CLOSE_TIME: Duration = Duration::from_millis(500);
/// How often the connection is looked at for Discord's messages.
const POLL: Duration = Duration::from_millis(100);

/// Where the connection to Discord is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceStatus {
    Connected,
    NotRunning,
    Off,
}

impl PresenceStatus {
    /// The status line of the settings.
    pub fn text(self) -> &'static str {
        match self {
            Self::Connected => "Connected to Discord.",
            Self::NotRunning => "Discord is not running on this computer.",
            Self::Off => "Off.",
        }
    }
}

/// The timing of the connection.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Quiet time after the last change before an update is sent.
    pub settle: Duration,
    /// Shortest time between two updates. Discord's documentation gives no number; at most one
    /// update every 4 seconds stays within the five per 20 seconds Discord is known to allow.
    pub interval: Duration,
    /// Time between two tries to connect while Discord is not running.
    pub retry: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            settle: Duration::from_secs(1),
            interval: Duration::from_secs(4),
            retry: Duration::from_secs(30),
        }
    }
}

enum Command {
    Want(Option<Activity>),
    Enable(bool),
    Shutdown,
}

/// The connection to Discord, run on its own thread.
pub struct Presence {
    commands: Sender<Command>,
    status: Arc<Mutex<PresenceStatus>>,
    done: Option<Receiver<()>>,
}

impl Presence {
    /// Starts the connection to the real Discord (its usual places on this system).
    pub fn start(enabled: bool, repaint: Repaint) -> Self {
        let env = |name: &str| std::env::var(name).ok();
        let candidates = ipc::candidate_paths(&env, ipc::System::this());
        Self::start_with(candidates, Timing::default(), enabled, repaint)
    }

    /// Starts the connection to a Discord listening at one of `candidates` (the tests' fake
    /// Discord gives its own place here).
    pub fn start_with(
        candidates: Vec<PathBuf>,
        timing: Timing,
        enabled: bool,
        repaint: Repaint,
    ) -> Self {
        let (commands, receiver) = mpsc::channel();
        let (done_sender, done) = mpsc::channel();
        let initial = if enabled {
            PresenceStatus::NotRunning
        } else {
            PresenceStatus::Off
        };
        let status = Arc::new(Mutex::new(initial));
        let worker = Worker {
            candidates,
            timing,
            enabled,
            connection: None,
            pacer: Pacer::new(timing.settle, timing.interval),
            wanted: None,
            next_attempt: Instant::now(),
            nonce: 0,
            status: Arc::clone(&status),
            repaint,
            commands: receiver,
            done: done_sender,
        };
        let spawned = std::thread::Builder::new()
            .name("rustmusic-discord".to_owned())
            .spawn(move || worker.run());
        if let Err(error) = spawned {
            log::warn!("cannot start the Discord thread: {error}");
        }
        Self {
            commands,
            status,
            done: Some(done),
        }
    }

    /// What Discord should show now: a playing track, or nothing (`None` clears it).
    pub fn want(&self, activity: Option<Activity>) {
        let _ = self.commands.send(Command::Want(activity));
    }

    /// Switches the feature on or off; off clears the activity and closes the connection.
    pub fn set_enabled(&self, on: bool) {
        let _ = self.commands.send(Command::Enable(on));
    }

    pub fn status(&self) -> PresenceStatus {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Clears the activity and closes the connection, waiting a moment at most.
    pub fn shutdown(&mut self) {
        let Some(done) = self.done.take() else {
            return;
        };
        if self.commands.send(Command::Shutdown).is_ok() {
            let _ = done.recv_timeout(CLOSE_TIME);
        }
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// An open connection, after the handshake.
struct Connection {
    transport: Box<dyn Transport>,
    buffer: Vec<u8>,
}

impl Connection {
    /// Connects to the first candidate where Discord answers the handshake.
    fn open(candidates: &[PathBuf]) -> Option<Self> {
        for path in candidates {
            let Ok(transport) = ipc::connect(path) else {
                continue;
            };
            let mut connection = Self {
                transport,
                buffer: Vec::new(),
            };
            match connection.handshake() {
                Ok(()) => {
                    log::info!("connected to Discord at {}", path.display());
                    return Some(connection);
                }
                Err(error) => log::debug!("Discord at {} refused: {error}", path.display()),
            }
        }
        None
    }

    fn handshake(&mut self) -> Result<(), String> {
        let hello = activity::handshake(APPLICATION_ID);
        self.transport
            .send(&ipc::encode(Opcode::Handshake, hello.as_bytes()))
            .map_err(|error| error.to_string())?;
        let deadline = Instant::now() + HANDSHAKE_TIME;
        while Instant::now() < deadline {
            self.transport
                .receive(&mut self.buffer)
                .map_err(|error| error.to_string())?;
            while let Some((opcode, payload)) =
                ipc::take_frame(&mut self.buffer).map_err(|error| format!("{error:?}"))?
            {
                match opcode {
                    Opcode::Frame if event(&payload).as_deref() == Some("READY") => return Ok(()),
                    Opcode::Frame if event(&payload).as_deref() == Some("ERROR") => {
                        return Err(String::from_utf8_lossy(&payload).into_owned());
                    }
                    Opcode::Close => return Err(String::from_utf8_lossy(&payload).into_owned()),
                    Opcode::Ping => self.pong(&payload).map_err(|error| error.to_string())?,
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("no answer".to_owned())
    }

    fn pong(&mut self, payload: &[u8]) -> std::io::Result<()> {
        self.transport.send(&ipc::encode(Opcode::Pong, payload))
    }

    /// Reads what Discord sent: answers its pings, notes its errors (never acts on anything
    /// else). An error means the connection is over.
    fn poll(&mut self) -> Result<(), String> {
        self.transport
            .receive(&mut self.buffer)
            .map_err(|error| error.to_string())?;
        while let Some((opcode, payload)) =
            ipc::take_frame(&mut self.buffer).map_err(|error| format!("{error:?}"))?
        {
            match opcode {
                Opcode::Ping => self.pong(&payload).map_err(|error| error.to_string())?,
                Opcode::Close => return Err("Discord closed the connection".to_owned()),
                Opcode::Frame if event(&payload).as_deref() == Some("ERROR") => {
                    log::debug!("Discord: {}", String::from_utf8_lossy(&payload));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn send_activity(&mut self, activity: Option<&Activity>, nonce: u64) -> std::io::Result<()> {
        let command = activity::set_activity(std::process::id(), activity, &nonce.to_string());
        self.transport
            .send(&ipc::encode(Opcode::Frame, command.as_bytes()))
    }
}

/// The `evt` of a payload, if it has one.
fn event(payload: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
    value.get("evt")?.as_str().map(str::to_owned)
}

struct Worker {
    candidates: Vec<PathBuf>,
    timing: Timing,
    enabled: bool,
    connection: Option<Connection>,
    pacer: Pacer<Option<Activity>>,
    /// What the application wants shown now.
    wanted: Option<Activity>,
    next_attempt: Instant,
    nonce: u64,
    status: Arc<Mutex<PresenceStatus>>,
    repaint: Repaint,
    commands: Receiver<Command>,
    done: Sender<()>,
}

impl Worker {
    fn run(mut self) {
        loop {
            let wait = self.wait();
            match self.commands.recv_timeout(wait) {
                Ok(Command::Want(activity)) => {
                    self.wanted = activity.clone();
                    if self.enabled {
                        self.pacer.offer(activity, Instant::now());
                    }
                }
                Ok(Command::Enable(on)) => self.enable(on),
                Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    self.close();
                    let _ = self.done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            if self.enabled && self.connection.is_none() && now >= self.next_attempt {
                self.connect(now);
            }
            if let Some(connection) = &mut self.connection
                && let Err(error) = connection.poll()
            {
                self.lost(&error, now);
            }
            if self.connection.is_some()
                && let Some(activity) = self.pacer.take(now)
            {
                self.nonce += 1;
                let nonce = self.nonce;
                let sent = self
                    .connection
                    .as_mut()
                    .map(|connection| connection.send_activity(activity.as_ref(), nonce));
                if let Some(Err(error)) = sent {
                    self.lost(&error.to_string(), now);
                }
            }
        }
    }

    /// How long to wait for a command before looking at the connection again.
    fn wait(&self) -> Duration {
        let now = Instant::now();
        let mut until = if self.connection.is_some() {
            now + POLL
        } else if self.enabled {
            self.next_attempt
        } else {
            now + Duration::from_secs(3600)
        };
        if self.connection.is_some()
            && let Some(due) = self.pacer.due_at()
        {
            until = until.min(due);
        }
        until
            .saturating_duration_since(now)
            .max(Duration::from_millis(10))
    }

    fn enable(&mut self, on: bool) {
        if on == self.enabled {
            return;
        }
        self.enabled = on;
        if on {
            self.next_attempt = Instant::now();
            self.queue_wanted(Instant::now());
            self.set_status(PresenceStatus::NotRunning);
        } else {
            self.close();
            self.pacer.reset();
            self.set_status(PresenceStatus::Off);
        }
    }

    fn connect(&mut self, now: Instant) {
        match Connection::open(&self.candidates) {
            Some(connection) => {
                self.connection = Some(connection);
                // What is wanted now is sent as soon as allowed.
                self.queue_wanted(now);
                self.set_status(PresenceStatus::Connected);
            }
            None => {
                log::debug!(
                    "Discord is not running (tried {} places)",
                    self.candidates.len()
                );
                self.next_attempt = now + self.timing.retry;
                self.set_status(PresenceStatus::NotRunning);
            }
        }
    }

    fn lost(&mut self, error: &str, now: Instant) {
        log::debug!("the connection to Discord ended: {error}");
        self.connection = None;
        // Try again soon: Discord may have restarted.
        self.next_attempt = now + self.timing.retry.min(Duration::from_secs(2));
        self.queue_wanted(now);
        self.set_status(PresenceStatus::NotRunning);
    }

    /// Nothing is known to be shown on a new connection: what is wanted now is sent as soon as
    /// allowed; when nothing is wanted, nothing is sent (there is nothing to clear).
    fn queue_wanted(&mut self, now: Instant) {
        match self.wanted.clone() {
            Some(activity) => self.pacer.resend(Some(activity), now),
            None => self.pacer.reset(),
        }
    }

    /// Clears the activity and closes the connection (best effort).
    fn close(&mut self) {
        if let Some(mut connection) = self.connection.take() {
            self.nonce += 1;
            if let Err(error) = connection.send_activity(None, self.nonce) {
                log::debug!("cannot clear the Discord activity: {error}");
            }
            let _ = connection
                .transport
                .send(&ipc::encode(Opcode::Close, b"{}"));
        }
    }

    fn set_status(&self, status: PresenceStatus) {
        let mut current = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if *current != status {
            *current = status;
            drop(current);
            (self.repaint)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_application_id_and_the_logo_are_fixed() {
        assert_eq!(APPLICATION_ID, "1578867972728946688");
        assert!(LOGO_URL.starts_with("https://raw.githubusercontent.com/LilVoxa/RustMusic/"));
        assert!(LOGO_URL.ends_with(&format!(
            "/{}/assets/icon-1024.png",
            env!("CARGO_PKG_VERSION")
        )));
    }

    #[test]
    fn status_lines() {
        assert_eq!(PresenceStatus::Connected.text(), "Connected to Discord.");
        assert_eq!(
            PresenceStatus::NotRunning.text(),
            "Discord is not running on this computer."
        );
        assert_eq!(PresenceStatus::Off.text(), "Off.");
    }

    #[test]
    fn nothing_listening_means_not_running_and_off_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let timing = Timing {
            retry: Duration::from_millis(50),
            ..Timing::default()
        };
        let mut presence = Presence::start_with(
            vec![dir.path().join("discord-ipc-0")],
            timing,
            true,
            Arc::new(|| {}),
        );
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(presence.status(), PresenceStatus::NotRunning);
        presence.set_enabled(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while presence.status() != PresenceStatus::Off {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let started = Instant::now();
        presence.shutdown();
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
