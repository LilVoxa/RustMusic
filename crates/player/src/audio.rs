//! Sound, decoded by the pure-Rust Symphonia decoders (through `rodio`) and played by
//! [`crate::sound`].
//!
//! The device and the decoders live on their own thread: the window only sends commands and
//! reads a few shared values, so it never waits for the sound system, even when a device hangs
//! or disappears. Each started file gets a generation number, so that an event about a file
//! that was replaced in the meantime is ignored.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rodio::Source;

use crate::playback::{AudioOutput, OutputEvent};
use crate::sound::{Converter, Device, Store};

/// Asks the window to draw a new frame; called from other threads.
pub type Repaint = Arc<dyn Fn() + Send + Sync>;

/// The store of the device is filled up again when it lasts less than this.
const REFILL_BELOW: Duration = Duration::from_millis(400);
/// Shortest sleep of the audio thread while music plays.
const SHORTEST_WAIT: Duration = Duration::from_millis(5);
/// Most samples decoded at once.
const PIECE: usize = 16_384;
/// How long the sound device stays open while nothing sounds.
const DEVICE_KEPT: Duration = Duration::from_secs(10);

const OPENING: u8 = 0;
const READY: u8 = 1;
const UNAVAILABLE: u8 = 2;

enum Command {
    Start {
        path: PathBuf,
        generation: u64,
    },
    Pause,
    Resume,
    Stop,
    Seek {
        position: Duration,
        /// Counts the jumps, see [`Clock::seeks`].
        number: u64,
    },
    Volume(f32),
    /// Look for a device again (none was found before).
    Reconnect,
    Shutdown,
}

struct Shared {
    device: AtomicU8,
    /// Generation of the last file started by the window.
    generation: AtomicU64,
    /// The position while there is no clock for the file last started or the last jump.
    position_ms: AtomicU64,
    clock: Mutex<Option<Clock>>,
    events: Mutex<Vec<(u64, OutputEvent)>>,
}

/// Where the file being played is, read from the store of the device.
struct Clock {
    generation: u64,
    /// The last jump that is part of it.
    seeks: u64,
    store: Arc<Store>,
    start: u64,
    offset: Duration,
}

impl Shared {
    fn set_position(&self, position: Duration) {
        let ms = u64::try_from(position.as_millis()).unwrap_or(u64::MAX);
        self.position_ms.store(ms, Ordering::Relaxed);
    }

    fn push(&self, generation: u64, event: OutputEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((generation, event));
    }
}

/// Opens a file for decoding. The extension is given to the decoder as a hint.
pub fn open_decoder(path: &Path) -> Result<rodio::Decoder<BufReader<File>>, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let len = file.metadata().map_err(|error| error.to_string())?.len();
    let mut builder = rodio::Decoder::builder()
        .with_data(BufReader::new(file))
        .with_byte_len(len)
        .with_seekable(true);
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        builder = builder.with_hint(&extension.to_ascii_lowercase());
    }
    builder.build().map_err(|error| error.to_string())
}

/// Reads a whole file through the decoder, without any device: its duration as the decoder
/// reports it, its channel count and sample rate, and the number of samples it produced.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodeReport {
    pub duration: Option<Duration>,
    pub channels: u16,
    pub sample_rate: u32,
    pub samples: usize,
}

/// Decodes `path` from `start` to the end and reports what came out.
pub fn decode_file(path: &Path, start: Duration) -> Result<DecodeReport, String> {
    let mut decoder = open_decoder(path)?;
    let duration = decoder.total_duration();
    let channels = decoder.channels().get();
    let sample_rate = decoder.sample_rate().get();
    if !start.is_zero() {
        decoder.try_seek(start).map_err(|error| error.to_string())?;
    }
    let samples = decoder.count();
    Ok(DecodeReport {
        duration,
        channels,
        sample_rate,
        samples,
    })
}

/// The real output: the default sound device of the computer.
pub struct RodioOutput {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    /// Jumps asked for so far.
    seeks: u64,
}

impl RodioOutput {
    /// Starts the audio thread, which opens the default device. Until it has, the output
    /// counts as available and commands wait for it; without a device it becomes unavailable.
    pub fn open(repaint: Repaint) -> Self {
        let shared = Arc::new(Shared {
            device: AtomicU8::new(OPENING),
            generation: AtomicU64::new(0),
            position_ms: AtomicU64::new(0),
            clock: Mutex::new(None),
            events: Mutex::new(Vec::new()),
        });
        let (commands, receiver) = mpsc::channel();
        let engine_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("rustmusic-audio".to_owned())
            .spawn(move || {
                // Made here: a device stays on the thread that opened it.
                let engine = Engine {
                    shared: engine_shared,
                    repaint,
                    device: None,
                    started: None,
                    parked: None,
                    volume: 1.0,
                    seeks: 0,
                    silent_since: Instant::now(),
                };
                engine.run(&receiver);
            });
        if let Err(error) = spawned {
            log::error!("cannot start the audio thread: {error}");
            shared.device.store(UNAVAILABLE, Ordering::Relaxed);
        }
        Self {
            commands,
            shared,
            seeks: 0,
        }
    }

    fn send(&self, command: Command) {
        // The thread only ends at shutdown or when it cannot run; then there is nothing to do.
        let _ = self.commands.send(command);
    }
}

impl AudioOutput for RodioOutput {
    fn is_available(&self) -> bool {
        self.shared.device.load(Ordering::Relaxed) != UNAVAILABLE
    }

    fn start(&mut self, path: &Path) {
        let generation = self.shared.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.shared.position_ms.store(0, Ordering::Relaxed);
        self.send(Command::Start {
            path: path.to_path_buf(),
            generation,
        });
    }

    fn pause(&mut self) {
        self.send(Command::Pause);
    }

    fn resume(&mut self) {
        self.send(Command::Resume);
    }

    fn stop(&mut self) {
        self.shared.generation.fetch_add(1, Ordering::Relaxed);
        self.shared.position_ms.store(0, Ordering::Relaxed);
        self.send(Command::Stop);
    }

    fn seek(&mut self, position: Duration) {
        self.seeks += 1;
        self.shared.set_position(position);
        self.send(Command::Seek {
            position,
            number: self.seeks,
        });
    }

    fn set_volume(&mut self, volume: f32) {
        self.send(Command::Volume(volume));
    }

    fn position(&self) -> Duration {
        let clock = self
            .shared
            .clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let generation = self.shared.generation.load(Ordering::Relaxed);
        match &*clock {
            Some(clock) if clock.generation == generation && clock.seeks == self.seeks => {
                clock.offset + clock.store.played_since(clock.start)
            }
            _ => Duration::from_millis(self.shared.position_ms.load(Ordering::Relaxed)),
        }
    }

    fn reconnect(&mut self) {
        self.send(Command::Reconnect);
    }

    fn poll_event(&mut self) -> Option<OutputEvent> {
        let current = self.shared.generation.load(Ordering::Relaxed);
        let mut events = self
            .shared
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        events.retain(|(generation, _)| *generation == current);
        if events.is_empty() {
            None
        } else {
            Some(events.remove(0).1)
        }
    }
}

impl Drop for RodioOutput {
    fn drop(&mut self) {
        // The thread drops the player and the device, which stops the sound. It is not joined:
        // a hanging sound system must not keep the window from closing.
        self.send(Command::Shutdown);
    }
}

/// A file that is being played, decoded ahead into the store of the device.
struct Started {
    path: PathBuf,
    generation: u64,
    input: rodio::Decoder<BufReader<File>>,
    converter: Converter,
    /// Where in the store this file (or its part after a jump) begins, and where in the file.
    start: u64,
    offset: Duration,
    /// Whether the file is decoded to its end.
    decoded: bool,
    /// Where in the store it ends, once all of it is there.
    end: Option<u64>,
    /// A piece as decoded, and as the device wants it; kept to use their memory again.
    piece: Vec<f32>,
    ready: Vec<f32>,
}

impl Started {
    fn position(&self, store: &Store) -> Duration {
        self.offset + store.played_since(self.start)
    }

    /// Decodes until the store is full or the file ends.
    fn fill(&mut self, store: &Store) {
        while self.end.is_none() {
            let fits = store.room().min(self.ready.len());
            store.write(self.ready.get(..fits).unwrap_or_default());
            self.ready.drain(..fits);
            if !self.ready.is_empty() {
                return;
            }
            if self.decoded {
                self.end = Some(store.end());
            } else if !self.decode() {
                self.converter.finish(&mut self.ready);
                self.decoded = true;
            }
        }
    }

    /// Decodes the next piece of the file; false at its end.
    fn decode(&mut self) -> bool {
        // The first sample makes the decoder read the piece that it then describes.
        let Some(first) = self.input.next() else {
            return false;
        };
        let channels = self.input.channels().get();
        let whole = self.input.current_span_len().unwrap_or(PIECE).min(PIECE);
        let whole = whole.next_multiple_of(usize::from(channels));
        self.piece.clear();
        self.piece.push(first);
        self.piece
            .extend(self.input.by_ref().take(whole.saturating_sub(1)));
        let rate = self.input.sample_rate().get();
        self.converter
            .convert(&self.piece, channels, rate, &mut self.ready);
        true
    }
}

/// A file to start, or a paused one whose device was let go: where to go on from.
struct Parked {
    path: PathBuf,
    generation: u64,
    position: Duration,
}

/// The audio thread: what it plays, and on what.
struct Engine {
    shared: Arc<Shared>,
    repaint: Repaint,
    device: Option<Device>,
    started: Option<Started>,
    parked: Option<Parked>,
    volume: f32,
    /// The last jump asked for that was carried out.
    seeks: u64,
    /// Since when nothing sounds.
    silent_since: Instant,
}

impl Engine {
    /// Opens the sound device unless it is open, and says in `shared` whether there is one.
    fn open_device(&mut self) {
        if self.device.is_some() {
            return;
        }
        match Device::open() {
            Ok(device) => {
                device.store.set_volume(self.volume);
                self.device = Some(device);
                self.shared.device.store(READY, Ordering::Relaxed);
            }
            Err(error) => {
                log::warn!("no audio device: {error}");
                self.shared.device.store(UNAVAILABLE, Ordering::Relaxed);
            }
        }
        (self.repaint)();
    }

    fn sounds(&self) -> bool {
        self.started.is_some()
            && self
                .device
                .as_ref()
                .is_some_and(|device| !device.store.is_paused())
    }

    /// Stops the file and forgets it.
    fn stop(&mut self) {
        self.parked = None;
        self.started = None;
        self.publish();
        if let Some(device) = &self.device {
            device.store.clear();
        }
    }

    /// Plays the parked file; without a device it stays parked, for the next try. A file that
    /// cannot be decoded is reported as an event.
    fn start(&mut self, paused: bool) {
        self.open_device();
        let Some(device) = &self.device else {
            return;
        };
        let Some(file) = self.parked.take() else {
            return;
        };
        let Parked {
            path,
            generation,
            position,
        } = file;
        let mut input = match open_decoder(&path) {
            Ok(input) => input,
            Err(reason) => {
                self.shared.push(generation, OutputEvent::Failed(reason));
                (self.repaint)();
                return;
            }
        };
        let mut offset = Duration::ZERO;
        if !position.is_zero() {
            match input.try_seek(position) {
                Ok(()) => offset = position,
                Err(error) => log::warn!("cannot go on from {position:?}: {error}"),
            }
        }
        let store = &device.store;
        store.clear();
        store.set_paused(paused);
        let mut started = Started {
            path,
            generation,
            input,
            converter: device.converter(),
            start: store.end(),
            offset,
            decoded: false,
            end: None,
            piece: Vec::new(),
            ready: Vec::new(),
        };
        started.fill(store);
        self.started = Some(started);
        self.publish();
    }

    /// Stops the file but remembers its place.
    fn park(&mut self) {
        if let (Some(file), Some(device)) = (self.started.take(), &self.device) {
            let position = file.position(&device.store);
            self.shared.set_position(position);
            self.parked = Some(Parked {
                path: file.path,
                generation: file.generation,
                position,
            });
        }
        self.publish();
    }

    fn seek(&mut self, position: Duration) {
        if let Some(file) = &mut self.parked {
            file.position = position;
        } else if let (Some(file), Some(device)) = (&mut self.started, &self.device) {
            let store = &device.store;
            if file.decoded {
                // Decoded to its end: a decoder does not always come back from there.
                let paused = store.is_paused();
                self.parked = self.started.take().map(|file| Parked {
                    path: file.path,
                    generation: file.generation,
                    position,
                });
                self.start(paused);
                return;
            }
            match file.input.try_seek(position) {
                Ok(()) => {
                    store.clear();
                    file.converter.reset();
                    file.ready.clear();
                    file.start = store.end();
                    file.offset = position;
                    file.fill(store);
                }
                Err(error) => log::warn!("cannot seek: {error}"),
            }
        }
        self.publish();
    }

    /// Lets the window read the position from the store.
    fn publish(&self) {
        let clock = match (&self.started, &self.device) {
            (Some(file), Some(device)) => Some(Clock {
                generation: file.generation,
                seeks: self.seeks,
                store: Arc::clone(&device.store),
                start: file.start,
                offset: file.offset,
            }),
            _ => None,
        };
        *self
            .shared
            .clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = clock;
    }

    /// Keeps the store filled, and reports the end of the file.
    fn tend(&mut self) {
        let Some(device) = &self.device else {
            return;
        };
        let store = &device.store;
        if store.is_lost() {
            // Unplugged or changed: go on with what there is now.
            let plays = self.sounds();
            self.park();
            self.device = None;
            if plays {
                self.start(false);
            }
            return;
        }
        let Some(file) = &mut self.started else {
            return;
        };
        if store.lasts() < REFILL_BELOW {
            file.fill(store);
        }
        if file.end.is_some_and(|end| store.has_played(end)) {
            self.shared.set_position(file.position(store));
            self.shared.push(file.generation, OutputEvent::Finished);
            self.started = None;
            self.publish();
            (self.repaint)();
        }
    }

    /// How long the thread can sleep; `None` until the next command.
    fn wait(&self) -> Option<Duration> {
        let device = self.device.as_ref()?;
        if !self.sounds() {
            return Some(DEVICE_KEPT.saturating_sub(self.silent_since.elapsed()));
        }
        let left = device.store.lasts();
        let ended = self.started.as_ref().is_some_and(|file| file.end.is_some());
        let wait = if ended {
            left
        } else {
            left.saturating_sub(REFILL_BELOW)
        };
        Some(wait.max(SHORTEST_WAIT))
    }

    fn run(mut self, commands: &Receiver<Command>) {
        // The thread stays even without a device, and looks again when asked to (headphones
        // plugged in later) or when something is started.
        self.open_device();
        loop {
            self.tend();
            if self.sounds() {
                self.silent_since = Instant::now();
            } else if self.device.is_some() && self.silent_since.elapsed() >= DEVICE_KEPT {
                // An open device asks for sound a hundred times a second, also for silence.
                self.park();
                self.device = None;
            }
            let command = match self.wait() {
                Some(wait) => commands.recv_timeout(wait),
                None => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match command {
                Ok(Command::Start { path, generation }) => {
                    self.stop();
                    self.parked = Some(Parked {
                        path,
                        generation,
                        position: Duration::ZERO,
                    });
                    self.start(false);
                }
                Ok(Command::Pause) => self.pause(true),
                Ok(Command::Resume) => {
                    if self.parked.is_some() {
                        self.start(false);
                    } else {
                        self.pause(false);
                    }
                }
                Ok(Command::Stop) => self.stop(),
                Ok(Command::Seek { position, number }) => {
                    self.seeks = number;
                    self.seek(position);
                }
                Ok(Command::Volume(level)) => {
                    self.volume = level;
                    if let Some(device) = &self.device {
                        device.store.set_volume(level);
                    }
                }
                Ok(Command::Reconnect) => self.open_device(),
                Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        // Leaving drops the device, which stops the sound.
    }

    fn pause(&self, paused: bool) {
        if let Some(device) = &self.device {
            device.store.set_paused(paused);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mono 16-bit PCM WAV file holding `seconds` of a 440 Hz tone at `rate` Hz.
    fn write_tone(path: &Path, rate: u32, seconds: u32) {
        let samples = rate * seconds;
        let data_len = samples * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for index in 0..samples {
            let phase = f64::from(index) * 440.0 * std::f64::consts::TAU / f64::from(rate);
            let value = (phase.sin() * 8000.0) as i16;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_wav_file_decodes_without_a_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        write_tone(&path, 8000, 2);

        let report = decode_file(&path, Duration::ZERO).unwrap();
        assert_eq!(report.channels, 1);
        assert_eq!(report.sample_rate, 8000);
        assert_eq!(report.samples, 16_000);
        let duration = report.duration.unwrap();
        assert!((duration.as_secs_f64() - 2.0).abs() < 0.01, "{duration:?}");

        let rest = decode_file(&path, Duration::from_millis(1500)).unwrap();
        assert!(
            (3_900..=4_100).contains(&rest.samples),
            "about half a second is left: {}",
            rest.samples
        );
    }

    /// Needs a sound device (it plays silence): `cargo test -p rustmusic --lib
    /// a_long_pause -- --ignored`.
    #[test]
    #[ignore = "needs a sound device and takes 13 seconds"]
    fn a_long_pause_lets_go_of_the_device_and_goes_on_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        write_tone(&path, 8000, 60);
        let mut output = RodioOutput::open(Arc::new(|| {}));
        output.start(&path);
        output.set_volume(0.0);
        output.seek(Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(1000));
        output.pause();
        std::thread::sleep(DEVICE_KEPT + Duration::from_millis(700));
        let paused = output.position();
        assert!(
            (20_500..=21_500).contains(&paused.as_millis()),
            "{paused:?}"
        );
        output.resume();
        std::thread::sleep(Duration::from_millis(1000));
        let later = output.position();
        assert!(later > paused, "{later:?} after {paused:?}");
        assert!(later < paused + Duration::from_millis(1500), "{later:?}");
        assert!(output.is_available());
        assert_eq!(output.poll_event(), None);
    }

    /// Needs a sound device (it plays silence).
    #[test]
    #[ignore = "needs a sound device and takes 5 seconds"]
    fn a_file_plays_to_its_end_also_after_jumps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        write_tone(&path, 44_100, 3);
        let mut output = RodioOutput::open(Arc::new(|| {}));
        output.set_volume(0.0);
        output.start(&path);
        std::thread::sleep(Duration::from_millis(700));
        let position = output.position().as_millis();
        assert!((350..=900).contains(&position), "{position}");
        assert_eq!(output.poll_event(), None);
        output.pause();
        std::thread::sleep(Duration::from_millis(100));
        let paused = output.position();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(output.position(), paused);

        // Near the end everything is decoded; a jump back still works, and stays paused.
        output.seek(Duration::from_millis(2500));
        output.seek(Duration::from_millis(500));
        assert_eq!(output.position(), Duration::from_millis(500));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(output.position(), Duration::from_millis(500));
        output.resume();
        std::thread::sleep(Duration::from_millis(500));
        let position = output.position().as_millis();
        assert!((800..=1100).contains(&position), "{position}");
        output.seek(Duration::from_millis(2600));
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(output.poll_event(), None);
        std::thread::sleep(Duration::from_millis(450));
        assert_eq!(output.poll_event(), Some(OutputEvent::Finished));
        let end = output.position().as_millis();
        assert!((2990..=3010).contains(&end), "{end}");

        output.start(&dir.path().join("missing.wav"));
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(output.poll_event(), Some(OutputEvent::Failed(_))));
    }

    #[test]
    fn a_file_that_is_not_audio_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake.mp3");
        std::fs::write(&path, b"this is not audio at all").unwrap();
        assert!(open_decoder(&path).is_err());
        assert!(open_decoder(&dir.path().join("missing.flac")).is_err());
    }
}
