//! Flacora's browser: a run that used it is over only once the browser is really gone, and two
//! runs never have it at the same time, also in two windows of RustMusic. Otherwise the second
//! browser refuses to start ("ProcessSingleton for your profile directory"). A small program
//! that leaves another one behind stands for the browser.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use flacora::runner::{JobEvent, JobHandle, Spec, spawn_into};

/// A program that starts another one, which keeps `held` open for a minute, and then exits.
fn leaves_one_behind(dir: &Path, held: &Path) -> Spec {
    let held = held.display();
    let (program, args) = if cfg!(windows) {
        let left = format!("`$f=[IO.File]::Open('{held}','Create','Write','None');Start-Sleep 60");
        let start = format!(
            "Start-Process powershell -WindowStyle Hidden -ArgumentList \
             '-NoProfile','-Command',\"{left}\";while(!(Test-Path '{held}')){{Start-Sleep -m 50}}"
        );
        (
            "powershell",
            vec!["-NoProfile".to_owned(), "-Command".to_owned(), start],
        )
    } else {
        let start = format!("sleep 60 & echo $! > '{held}'");
        ("sh", vec!["-c".to_owned(), start])
    };
    Spec {
        program: PathBuf::from(program),
        args,
        env: Vec::new(),
        cwd: dir.to_path_buf(),
        browser: Some(dir.join("browser")),
    }
}

/// Starts it on a thread, as Flacora does; what it says arrives through the receiver.
fn start(handle: &JobHandle, spec: Spec) -> Receiver<JobEvent> {
    let (sender, events) = channel();
    let handle = handle.clone();
    std::thread::spawn(move || {
        let send = Arc::new(move |event| drop(sender.send(event)));
        spawn_into(handle, spec, send).unwrap();
    });
    events
}

fn wait_for_exit(events: &Receiver<JobEvent>) -> Result<i32, String> {
    loop {
        if let JobEvent::Exit(exit) = events.recv_timeout(Duration::from_secs(60)).unwrap() {
            return exit;
        }
    }
}

/// Whether the program left behind still runs.
fn still_runs(held: &Path) -> bool {
    if cfg!(windows) {
        // It lets nobody else write to the file.
        return std::fs::write(held, b"free").is_err();
    }
    let id = std::fs::read_to_string(held).unwrap();
    let asked = std::process::Command::new("kill")
        .args(["-0", id.trim()])
        .output()
        .unwrap();
    asked.status.success()
}

#[test]
fn a_run_is_over_only_once_everything_it_started_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    // One after the other, each as soon as the one before is reported.
    for name in ["first", "second", "third"] {
        let held = dir.path().join(name);
        let events = start(&JobHandle::detached(), leaves_one_behind(dir.path(), &held));
        assert_eq!(wait_for_exit(&events), Ok(0));
        assert!(held.exists(), "{name}: it started the other one");
        assert!(!still_runs(&held), "{name}: something still runs");
    }
}

/// The usual end of a run. Looking for leftovers must then end nothing else: on Ubuntu 22.04 it
/// once ended RustMusic itself.
#[test]
fn a_run_that_left_nothing_behind_ends_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    for _ in 0..3 {
        let (program, args) = if cfg!(windows) {
            ("cmd", ["/C", "exit 0"])
        } else {
            ("sh", ["-c", "exit 0"])
        };
        let spec = Spec {
            program: PathBuf::from(program),
            args: args.map(str::to_owned).to_vec(),
            env: Vec::new(),
            cwd: dir.path().to_path_buf(),
            browser: None,
        };
        assert_eq!(wait_for_exit(&start(&JobHandle::detached(), spec)), Ok(0));
    }
}

#[test]
fn a_cancelled_run_leaves_nothing_behind_either() {
    let dir = tempfile::tempdir().unwrap();
    let held = dir.path().join("held");
    let handle = JobHandle::detached();
    let mut spec = leaves_one_behind(dir.path(), &held);
    // This one does not exit by itself.
    if let Some(command) = spec.args.last_mut() {
        command.push_str(";sleep 60");
    }
    let events = start(&handle, spec);
    for _ in 0..600 {
        if held.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(held.exists() && still_runs(&held));
    handle.cancel();
    let _ = wait_for_exit(&events);
    assert!(!still_runs(&held));
}

#[test]
fn a_run_waits_for_the_browser_of_another_window_and_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let browser = dir.path().join("browser");
    std::fs::create_dir(&browser).unwrap();
    // Another RustMusic has it.
    let other = std::fs::File::create(browser.join("in-use.lock")).unwrap();
    other.lock().unwrap();
    let (first, second) = (dir.path().join("first"), dir.path().join("second"));
    let handle = JobHandle::detached();
    let waiting = start(&handle, leaves_one_behind(dir.path(), &first));
    assert!(waiting.recv_timeout(Duration::from_millis(500)).is_err());
    handle.cancel();
    assert_eq!(wait_for_exit(&waiting), Ok(-1));
    assert!(!first.exists(), "it never started");

    let waiting = start(
        &JobHandle::detached(),
        leaves_one_behind(dir.path(), &second),
    );
    assert!(waiting.recv_timeout(Duration::from_millis(500)).is_err());
    assert!(!second.exists());
    // The other window is done.
    drop(other);
    assert_eq!(wait_for_exit(&waiting), Ok(0));
    assert!(second.exists());
}
