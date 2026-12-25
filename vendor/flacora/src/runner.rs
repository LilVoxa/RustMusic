//! Runs an extension's executable and streams its output.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How long the processes of a finished run have to be gone.
const GONE_WITHIN: Duration = Duration::from_secs(5);
/// How long a run waits for the browser, which another RustMusic may be using.
const BROWSER_WAIT: Duration = Duration::from_secs(5 * 60);

/// Maximum bytes buffered per output line before excess bytes are discarded until newline.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum JobEvent {
    Line(String),
    /// Exit code, or why the process could not be waited for.
    Exit(Result<i32, String>),
}

struct ProcessState {
    child: Option<Child>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    #[cfg(unix)]
    pgid: Option<u32>,
}

/// Lets the UI stop a running job and its entire descendant process tree.
#[derive(Clone)]
pub struct JobHandle {
    state: Arc<Mutex<ProcessState>>,
    cancelled: Arc<AtomicBool>,
}

impl JobHandle {
    /// A handle with no process behind it, for tests, headless scenes, or pending spawns.
    pub fn detached() -> JobHandle {
        JobHandle {
            state: Arc::new(Mutex::new(ProcessState {
                child: None,
                #[cfg(windows)]
                job: None,
                #[cfg(unix)]
                pgid: None,
            })),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(mut state) = self.state.lock() {
            // They stay in the state: the thread that waits for the exit sees to it that
            // everything they stand for is gone.
            #[cfg(windows)]
            if let Some(job) = &state.job {
                terminate_job(job);
            }
            #[cfg(unix)]
            if let Some(pgid) = state.pgid {
                signal_group(libc::SIGKILL, pgid);
            }
            if let Some(child) = state.child.as_mut() {
                let _ = child.kill();
            }
        }
    }
}

pub struct Spec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    /// The shared browser's folder, for an extension that starts the browser. Only one run at a
    /// time may have it, in every RustMusic that is open: the browser refuses to start on a
    /// profile that another one still uses.
    pub browser: Option<PathBuf>,
}

/// Waits for the browser in `folder` to be free and keeps it until the file is dropped (also
/// when the program ends in any other way). `None` when the run was cancelled meanwhile.
fn take_browser(folder: &Path, handle: &JobHandle) -> Result<Option<File>, String> {
    let open = || {
        std::fs::create_dir_all(folder)?;
        File::create(folder.join("in-use.lock"))
    };
    let file = open().map_err(|e| format!("Could not open the browser's folder: {e}"))?;
    let until = Instant::now() + BROWSER_WAIT;
    loop {
        if handle.is_cancelled() {
            return Ok(None);
        }
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => {
                thread::sleep(Duration::from_millis(100));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err("The browser is busy in another RustMusic window.".into());
            }
            // A drive without locks: better a browser that may refuse than none.
            Err(std::fs::TryLockError::Error(_)) => return Ok(Some(file)),
        }
    }
}

/// Starts the process; every stdout/stderr line and finally the exit arrive through `send`.
pub fn spawn(spec: Spec, send: Arc<dyn Fn(JobEvent) + Send + Sync>) -> Result<JobHandle, String> {
    let handle = JobHandle::detached();
    spawn_into(handle.clone(), spec, send)?;
    Ok(handle)
}

/// Starts the process attached to an existing `JobHandle` (supports cancellation before spawn).
pub fn spawn_into(
    handle: JobHandle,
    spec: Spec,
    send: Arc<dyn Fn(JobEvent) + Send + Sync>,
) -> Result<(), String> {
    if handle.is_cancelled() {
        send(JobEvent::Exit(Ok(-1)));
        return Ok(());
    }
    std::fs::create_dir_all(&spec.cwd).map_err(|e| e.to_string())?;
    let browser = match &spec.browser {
        None => None,
        Some(folder) => match take_browser(folder, &handle)? {
            Some(lock) => Some(lock),
            None => {
                send(JobEvent::Exit(Ok(-1)));
                return Ok(());
            }
        },
    };
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        // Ask for @flacora event lines (track, progress, saved files).
        .env("FLACORA_EVENTS", "1")
        .env("FLACORA_VERSION", crate::extensions::SPOKEN_VERSION)
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_console_window(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", name(&spec.program)))?;
    #[cfg(windows)]
    let job = assign_job_object(&child);
    #[cfg(unix)]
    let pgid = Some(child.id());
    let cancelled = handle.cancelled.clone();
    let readers: Vec<_> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .map(|stream| {
        let send = send.clone();
        let cancelled = cancelled.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut line = Vec::new();
            while read_bounded_line(&mut reader, &mut line, MAX_LINE_BYTES).is_ok_and(|n| n > 0) {
                if !cancelled.load(Ordering::Relaxed) {
                    let text = String::from_utf8_lossy(&line).trim_end().to_owned();
                    if !text.is_empty() {
                        send(JobEvent::Line(text));
                    }
                }
                line.clear();
            }
        })
    })
    .collect();
    if let Ok(mut state) = handle.state.lock() {
        state.child = Some(child);
        #[cfg(windows)]
        {
            state.job = job;
        }
        #[cfg(unix)]
        {
            state.pgid = pgid;
        }
    }
    if handle.is_cancelled() {
        handle.cancel();
    }
    let waiter = handle;
    thread::spawn(move || {
        // Poll try_wait unlocked so cancel() can acquire the mutex immediately; once the direct
        // child exits, terminate any orphaned descendants so inherited pipes close promptly.
        let mut delay_ms = 2u64;
        let exit = loop {
            let step = {
                let Ok(mut state) = waiter.state.lock() else {
                    break Err("The process state lock was poisoned".into());
                };
                match state.child.as_mut() {
                    Some(child) => match child.try_wait() {
                        Ok(Some(status)) => {
                            state.child = None;
                            Some(Ok(status.code().unwrap_or(-1)))
                        }
                        Ok(None) => None,
                        Err(e) => {
                            state.child = None;
                            Some(Err(e.to_string()))
                        }
                    },
                    None => Some(Err("The process handle was lost".into())),
                }
            };
            if let Some(result) = step {
                break result;
            }
            thread::sleep(std::time::Duration::from_millis(delay_ms));
            delay_ms = (delay_ms * 2).min(20);
        };
        // The next run may start as soon as this one is reported: a browser that is still
        // closing would keep its profile from it.
        #[cfg(windows)]
        let left = waiter.state.lock().ok().and_then(|mut s| s.job.take());
        #[cfg(windows)]
        if let Some(job) = left {
            let processes = processes_in(&job);
            terminate_job(&job);
            // A process lets go of its files a moment after it stops counting as active.
            wait_until_gone(|| processes.iter().all(has_ended) && processes_in(&job).is_empty());
        }
        #[cfg(unix)]
        let left = waiter.state.lock().ok().and_then(|mut s| s.pgid.take());
        #[cfg(unix)]
        if let Some(pgid) = left
            && signal_group(libc::SIGKILL, pgid)
        {
            wait_until_gone(|| !signal_group(0, pgid));
        }
        for reader in readers {
            let _ = reader.join();
        }
        drop(browser);
        send(JobEvent::Exit(exit));
    });
    Ok(())
}

fn wait_until_gone(gone: impl Fn() -> bool) {
    let until = Instant::now() + GONE_WITHIN;
    while !gone() && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
}

/// Sends a signal to every process of a group (0 only asks); whether there was one to get it.
///
/// Not through the `kill` program: the one of Ubuntu 22.04 (procps 3.3.17) reads the group in
/// `kill -KILL -1234` as 0, its own group, and so ended RustMusic itself.
#[cfg(unix)]
fn signal_group(signal: libc::c_int, pgid: u32) -> bool {
    match libc::pid_t::try_from(pgid) {
        // 0 and 1 would stand for our own group and for every process.
        // SAFETY: `killpg` takes two numbers and touches no memory of ours.
        Ok(group) if group > 1 => unsafe { libc::killpg(group, signal) == 0 },
        _ => false,
    }
}

/// Reads until `\n` or `\r`, storing at most `limit` bytes in `out` and discarding any overflow.
fn read_bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    limit: usize,
) -> io::Result<usize> {
    let mut total = 0usize;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(total);
        }
        let newline = buf.iter().position(|&b| b == b'\n' || b == b'\r');
        let consume = newline.map_or(buf.len(), |i| i + 1);
        let payload = newline.map_or(buf, |i| &buf[..i]);
        let room = limit.saturating_sub(out.len());
        if room > 0 {
            let take = payload.len().min(room);
            out.extend_from_slice(&payload[..take]);
        }
        reader.consume(consume);
        total += consume;
        if newline.is_some() {
            return Ok(total);
        }
    }
}

#[cfg(windows)]
fn assign_job_object(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    use std::{
        mem,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    unsafe {
        let handle = CreateJobObjectW(ptr::null(), ptr::null());
        if handle.is_null() {
            return None;
        }
        let job = OwnedHandle::from_raw_handle(handle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(handle, child.as_raw_handle()) == 0
        {
            return None;
        }
        Some(job)
    }
}

#[cfg(windows)]
fn terminate_job(job: &std::os::windows::io::OwnedHandle) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;
    unsafe {
        let _ = TerminateJobObject(job.as_raw_handle(), 1);
    }
}

/// The processes of a job that still run, opened to see them end.
#[cfg(windows)]
fn processes_in(job: &std::os::windows::io::OwnedHandle) -> Vec<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::{mem, ptr};
    use windows_sys::Win32::System::{
        JobObjects::{JobObjectBasicProcessIdList, QueryInformationJobObject},
        Threading::{OpenProcess, PROCESS_SYNCHRONIZE},
    };
    /// JOBOBJECT_BASIC_PROCESS_ID_LIST with room for more processes than a browser has.
    #[repr(C)]
    struct Ids {
        assigned: u32,
        listed: u32,
        ids: [usize; 256],
    }
    // SAFETY: the structure is laid out as the call expects, as large as it is told, and the
    // handle is open while `job` is borrowed; a handle from `OpenProcess` is ours to close.
    unsafe {
        let mut list: Ids = mem::zeroed();
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicProcessIdList,
            (&mut list as *mut Ids).cast(),
            mem::size_of::<Ids>() as u32,
            ptr::null_mut(),
        );
        list.ids
            .iter()
            .take(list.listed as usize)
            .map(|id| OpenProcess(PROCESS_SYNCHRONIZE, 0, *id as u32))
            .filter(|process| !process.is_null())
            .map(|process| OwnedHandle::from_raw_handle(process))
            .collect()
    }
}

#[cfg(windows)]
fn has_ended(process: &std::os::windows::io::OwnedHandle) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};
    // SAFETY: the handle is open while it is borrowed.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_OBJECT_0 }
}

fn name(program: &Path) -> String {
    program
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Keeps console programs from flashing a window when the GUI starts them.
#[cfg(windows)]
pub fn no_console_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn no_console_window(_: &mut Command) {}

const ALLOWED_OPEN_EXTENSIONS: [&str; 22] = [
    "flac", "m4a", "mp3", "ogg", "wav", "opus", "aac", "alac", "aiff", "lrc", "ttml", "srt", "vtt",
    "txt", "json", "jpg", "jpeg", "png", "webp", "cue", "log", "pdf",
];

pub fn is_safe_open_file(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ALLOWED_OPEN_EXTENSIONS
            .iter()
            .any(|good| ext.eq_ignore_ascii_case(good))
    })
}

fn spawn_detached(mut command: Command) -> io::Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    #[cfg(unix)]
    thread::spawn(move || {
        let _ = child.wait();
    });
    #[cfg(not(unix))]
    let _ = &mut child;
    Ok(())
}

/// Opens a local file or folder with the system's default app.
pub fn open_path(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("File or folder not found: {}", path.display()));
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Could not resolve path: {e}"))?;
    if canonical.is_file() && !is_safe_open_file(&canonical) {
        return Err("Refusing to open an unsupported file type.".into());
    }
    #[cfg(target_os = "macos")]
    if canonical.is_dir()
        && canonical
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        return Err("Refusing to open an application bundle.".into());
    }
    let target = strip_win_verbatim(&canonical);
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(program);
    command.arg(&target);
    spawn_detached(command).map_err(|e| format!("Could not open {}: {e}", target.display()))
}

/// Shows a local file selected in the system file manager.
pub fn reveal(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("File not found: {}", path.display()));
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Could not resolve path: {e}"))?;
    let target = strip_win_verbatim(&canonical);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let display = target.to_string_lossy();
        if display.contains('"') || display.chars().any(char::is_control) {
            return Err("Could not reveal path containing unsupported characters.".into());
        }
        let cleaned = display.trim_end_matches('\\');
        let mut command = Command::new("explorer");
        command.raw_arg(format!("/select,\"{cleaned}\""));
        spawn_detached(command).map_err(|e| format!("Could not reveal {}: {e}", target.display()))
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.arg("-R").arg(&target);
        spawn_detached(command).map_err(|e| format!("Could not reveal {}: {e}", target.display()))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let parent = target
            .parent()
            .ok_or_else(|| "File has no parent folder.".to_string())?;
        let mut command = Command::new("xdg-open");
        command.arg(parent);
        spawn_detached(command).map_err(|e| format!("Could not reveal {}: {e}", target.display()))
    }
}

/// Strips Windows `\\?\` verbatim prefix before handing a canonical path to Explorer.
pub(crate) fn strip_win_verbatim(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(stripped) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn bounded_line_reader_caps_overflow_and_splits_carriage_returns() {
        let mut cursor = io::Cursor::new(b"0123456789abcdef\nnext\rthird\r\n");
        let mut line = Vec::new();
        assert!(read_bounded_line(&mut cursor, &mut line, 8).unwrap() > 0);
        assert_eq!(line, b"01234567");
        line.clear();
        assert!(read_bounded_line(&mut cursor, &mut line, 8).unwrap() > 0);
        assert_eq!(line, b"next");
        line.clear();
        assert!(read_bounded_line(&mut cursor, &mut line, 8).unwrap() > 0);
        assert_eq!(line, b"third");
        line.clear();
        assert!(read_bounded_line(&mut cursor, &mut line, 8).unwrap() > 0);
        assert!(line.is_empty());
        assert_eq!(read_bounded_line(&mut cursor, &mut line, 8).unwrap(), 0);
    }

    #[test]
    fn spawn_streams_output_and_cancel_terminates_process_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = channel();
        let spec = if cfg!(windows) {
            Spec {
                program: PathBuf::from("cmd"),
                args: vec!["/C".into(), "echo hello".into()],
                env: Vec::new(),
                cwd: dir.path().to_path_buf(),
                browser: None,
            }
        } else {
            Spec {
                program: PathBuf::from("sh"),
                args: vec!["-c".into(), "echo hello".into()],
                env: Vec::new(),
                cwd: dir.path().to_path_buf(),
                browser: None,
            }
        };
        let _handle = spawn(
            spec,
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
        )
        .unwrap();
        let mut saw_hello = false;
        let mut exited_ok = false;
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(5)) {
            match event {
                JobEvent::Line(l) if l == "hello" => saw_hello = true,
                JobEvent::Exit(Ok(0)) => {
                    exited_ok = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_hello && exited_ok);

        // Cancel a long-running process with a child process and verify prompt exit.
        let (tx, rx) = channel();
        let spec = if cfg!(windows) {
            Spec {
                program: PathBuf::from("cmd"),
                args: vec!["/C".into(), "ping -n 30 127.0.0.1 >nul".into()],
                env: Vec::new(),
                cwd: dir.path().to_path_buf(),
                browser: None,
            }
        } else {
            Spec {
                program: PathBuf::from("sh"),
                args: vec!["-c".into(), "sleep 30".into()],
                env: Vec::new(),
                cwd: dir.path().to_path_buf(),
                browser: None,
            }
        };
        let handle = spawn(
            spec,
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(100));
        handle.cancel();
        let mut exited = false;
        while let Ok(event) = rx.recv_timeout(Duration::from_secs(5)) {
            if matches!(event, JobEvent::Exit(_)) {
                exited = true;
                break;
            }
        }
        assert!(exited, "cancelled process tree must exit promptly");
    }

    #[test]
    fn open_file_allowlist_permits_media_and_blocks_scripts() {
        for good in [
            "song.flac",
            "lyrics.LRC",
            "meta.json",
            "cover.webp",
            "track.m4a",
            "notes.txt",
        ] {
            assert!(
                is_safe_open_file(Path::new(good)),
                "{good} should be allowed"
            );
        }
        for bad in [
            "bad.exe", "bad.dll", "bad.hta", "bad.py", "bad.jar", "bad.app", "noext",
        ] {
            assert!(
                !is_safe_open_file(Path::new(bad)),
                "{bad} should be rejected"
            );
        }
    }
}
