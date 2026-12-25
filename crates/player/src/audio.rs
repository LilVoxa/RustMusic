//! Sound through `rodio`, decoded by the pure-Rust Symphonia decoders.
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

/// Asks the window to draw a new frame; called from other threads.
pub type Repaint = Arc<dyn Fn() + Send + Sync>;

/// How often the audio thread publishes the position while nothing else happens.
const POSITION_INTERVAL: Duration = Duration::from_millis(100);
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
    Seek(Duration),
    Volume(f32),
    /// Look for a device again (none was found before).
    Reconnect,
    Shutdown,
}

struct Shared {
    device: AtomicU8,
    /// Generation of the last file started by the window.
    generation: AtomicU64,
    position_ms: AtomicU64,
    events: Mutex<Vec<(u64, OutputEvent)>>,
}

impl Shared {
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
}

impl RodioOutput {
    /// Starts the audio thread, which opens the default device. Until it has, the output
    /// counts as available and commands wait for it; without a device it becomes unavailable.
    pub fn open(repaint: Repaint) -> Self {
        let shared = Arc::new(Shared {
            device: AtomicU8::new(OPENING),
            generation: AtomicU64::new(0),
            position_ms: AtomicU64::new(0),
            events: Mutex::new(Vec::new()),
        });
        let (commands, receiver) = mpsc::channel();
        let thread_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("rustmusic-audio".to_owned())
            .spawn(move || audio_thread(&receiver, &thread_shared, &repaint));
        if let Err(error) = spawned {
            log::error!("cannot start the audio thread: {error}");
            shared.device.store(UNAVAILABLE, Ordering::Relaxed);
        }
        Self { commands, shared }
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
        let ms = u64::try_from(position.as_millis()).unwrap_or(u64::MAX);
        self.shared.position_ms.store(ms, Ordering::Relaxed);
        self.send(Command::Seek(position));
    }

    fn set_volume(&mut self, volume: f32) {
        self.send(Command::Volume(volume));
    }

    fn position(&self) -> Duration {
        Duration::from_millis(self.shared.position_ms.load(Ordering::Relaxed))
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

/// A file that was started.
struct Started {
    path: PathBuf,
    generation: u64,
    player: rodio::Player,
    /// Where in the file the player began; it counts from there.
    offset: Duration,
}

impl Started {
    fn position(&self) -> Duration {
        self.offset + self.player.get_pos()
    }
}

/// A paused file whose device was let go: where to go on from.
struct Parked {
    path: PathBuf,
    generation: u64,
    position: Duration,
}

/// Starts `path` at `position`; a file that cannot be decoded is reported as an event.
fn start_file(
    sink: &rodio::MixerDeviceSink,
    parked: Parked,
    volume: f32,
    shared: &Arc<Shared>,
    repaint: &Repaint,
) -> Option<Started> {
    let Parked {
        path,
        generation,
        position,
    } = parked;
    let mut decoder = match open_decoder(&path) {
        Ok(decoder) => decoder,
        Err(reason) => {
            shared.push(generation, OutputEvent::Failed(reason));
            repaint();
            return None;
        }
    };
    let mut offset = Duration::ZERO;
    if !position.is_zero() {
        match decoder.try_seek(position) {
            Ok(()) => offset = position,
            Err(error) => log::warn!("cannot go on from {position:?}: {error}"),
        }
    }
    let player = rodio::Player::connect_new(sink.mixer());
    player.set_volume(volume);
    player.append(decoder);
    let events = Arc::clone(shared);
    let repaint = Arc::clone(repaint);
    player.append(rodio::source::EmptyCallback::new(Box::new(move || {
        events.push(generation, OutputEvent::Finished);
        repaint();
    })));
    Some(Started {
        path,
        generation,
        player,
        offset,
    })
}

fn audio_thread(commands: &Receiver<Command>, shared: &Arc<Shared>, repaint: &Repaint) {
    // The thread stays even without a device, and looks again when asked to (headphones
    // plugged in later) or when something is started.
    let mut device = open_device(shared, repaint);
    let mut started: Option<Started> = None;
    let mut parked: Option<Parked> = None;
    let mut volume = 1.0;
    // Since when nothing sounds.
    let mut silent_since = Instant::now();
    loop {
        let sounds = started
            .as_ref()
            .is_some_and(|file| !file.player.is_paused() && !file.player.empty());
        if sounds {
            silent_since = Instant::now();
        }
        let command = if sounds {
            commands.recv_timeout(POSITION_INTERVAL)
        } else if device.is_some() {
            commands.recv_timeout(DEVICE_KEPT.saturating_sub(silent_since.elapsed()))
        } else {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match command {
            Ok(Command::Start { path, generation }) => {
                // Dropping the previous player stops it.
                started = None;
                parked = None;
                if device.is_none() {
                    device = open_device(shared, repaint);
                }
                if let Some(sink) = &device {
                    let file = Parked {
                        path,
                        generation,
                        position: Duration::ZERO,
                    };
                    started = start_file(sink, file, volume, shared, repaint);
                }
            }
            Ok(Command::Pause) => {
                if let Some(file) = &started {
                    file.player.pause();
                }
            }
            Ok(Command::Resume) => {
                if let Some(file) = &started {
                    file.player.play();
                } else if parked.is_some() {
                    if device.is_none() {
                        device = open_device(shared, repaint);
                    }
                    // Without a device the file stays parked, for the next try.
                    if let Some(sink) = &device
                        && let Some(file) = parked.take()
                    {
                        started = start_file(sink, file, volume, shared, repaint);
                    }
                }
            }
            Ok(Command::Stop) => {
                started = None;
                parked = None;
            }
            Ok(Command::Seek(position)) => {
                if let Some(file) = &mut parked {
                    file.position = position;
                } else if let Some(file) = &mut started {
                    if let Err(error) = file.player.try_seek(position) {
                        log::warn!("cannot seek: {error}");
                    }
                    // The player now counts from the start of the file (also when it could not
                    // seek: it takes the place asked for either way).
                    file.offset = Duration::ZERO;
                }
            }
            Ok(Command::Volume(level)) => {
                volume = level;
                if let Some(file) = &started {
                    file.player.set_volume(level);
                }
            }
            Ok(Command::Reconnect) => {
                if device.is_none() {
                    device = open_device(shared, repaint);
                }
            }
            Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if !sounds && silent_since.elapsed() >= DEVICE_KEPT {
                    // An open device asks for sound a hundred times a second, also for silence.
                    if let Some(file) = started.take()
                        && !file.player.empty()
                    {
                        parked = Some(Parked {
                            position: file.position(),
                            path: file.path,
                            generation: file.generation,
                        });
                    }
                    device = None;
                }
            }
        }
        if let Some(file) = &started {
            let ms = u64::try_from(file.position().as_millis()).unwrap_or(u64::MAX);
            shared.position_ms.store(ms, Ordering::Relaxed);
        }
    }
    // Leaving drops the player and the device, which stops the sound.
}

/// Opens the default sound device, and says in `shared` whether there is one.
fn open_device(shared: &Shared, repaint: &Repaint) -> Option<rodio::MixerDeviceSink> {
    let opened = match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(mut device) => {
            device.log_on_drop(false);
            shared.device.store(READY, Ordering::Relaxed);
            Some(device)
        }
        Err(error) => {
            log::warn!("no audio device: {error}");
            shared.device.store(UNAVAILABLE, Ordering::Relaxed);
            None
        }
    };
    repaint();
    opened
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

    #[test]
    fn a_file_that_is_not_audio_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake.mp3");
        std::fs::write(&path, b"this is not audio at all").unwrap();
        assert!(open_decoder(&path).is_err());
        assert!(open_decoder(&dir.path().join("missing.flac")).is_err());
    }
}
