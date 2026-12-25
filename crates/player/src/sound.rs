//! The sound device, fed from a store of sound that is ready to play.
//!
//! The system asks for sound about a hundred times a second, on a thread that must never wait.
//! Here that thread only copies samples out of a [`Store`]; the audio thread decodes into it
//! ahead of time, a second at once. That takes far less processor time than decoding a hundred
//! small pieces, and a slow disk is not heard.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use rodio::cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rodio::cpal::{
    self, BufferSize, ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig,
    SupportedStreamConfig,
};

/// Samples on their way to the device. One thread writes, the device's thread reads; places are
/// counted from the first sample ever written.
pub struct Store {
    /// A ring; its length is a power of two.
    samples: Box<[AtomicU32]>,
    written: AtomicU64,
    read: AtomicU64,
    /// What lies before this place is not to be played any more.
    skip_to: AtomicU64,
    paused: AtomicBool,
    volume: AtomicU32,
    /// The device is gone or has to be opened again.
    lost: AtomicBool,
    channels: u16,
    rate: u32,
}

impl Store {
    fn new(channels: u16, rate: u32) -> Self {
        let second = usize::from(channels) * rate as usize;
        Self {
            samples: (0..second.next_power_of_two())
                .map(|_| AtomicU32::new(0))
                .collect(),
            written: AtomicU64::new(0),
            read: AtomicU64::new(0),
            skip_to: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(1.0_f32.to_bits()),
            lost: AtomicBool::new(false),
            channels,
            rate,
        }
    }

    /// Where the next sample goes.
    pub fn end(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// The place the device has come to.
    fn place(&self) -> u64 {
        let skip_to = self.skip_to.load(Ordering::Acquire);
        self.read.load(Ordering::Acquire).max(skip_to)
    }

    /// How many samples wait to be played.
    fn waiting(&self) -> u64 {
        self.end().saturating_sub(self.place())
    }

    /// How long the samples waiting last.
    pub fn lasts(&self) -> Duration {
        self.time(self.waiting())
    }

    /// Whether everything before `end` was played.
    pub fn has_played(&self, end: u64) -> bool {
        self.place() >= end
    }

    /// How long has been played since `start`.
    pub fn played_since(&self, start: u64) -> Duration {
        self.time(self.place().saturating_sub(start))
    }

    fn time(&self, samples: u64) -> Duration {
        let frames = samples / u64::from(self.channels.max(1));
        Duration::from_secs_f64(frames as f64 / f64::from(self.rate.max(1)))
    }

    /// Room for more samples, in whole frames. What was cleared makes room only once the
    /// device has moved past it: it may be copying from there right now.
    pub fn room(&self) -> usize {
        let held = self.end().saturating_sub(self.read.load(Ordering::Acquire));
        let held = usize::try_from(held).unwrap_or(usize::MAX);
        let room = self.samples.len().saturating_sub(held);
        room - room % usize::from(self.channels.max(1))
    }

    /// Adds samples; those there is no [`Self::room`] for are left out.
    pub fn write(&self, samples: &[f32]) {
        let start = self.written.load(Ordering::Relaxed);
        let count = samples.len().min(self.room());
        let (first, rest) = self.places(start, count);
        for (slot, sample) in first.iter().chain(rest).zip(samples) {
            slot.store(sample.to_bits(), Ordering::Relaxed);
        }
        self.written.store(start + count as u64, Ordering::Release);
    }

    /// The places of `count` samples from `start` on, in up to two pieces.
    fn places(&self, start: u64, count: usize) -> (&[AtomicU32], &[AtomicU32]) {
        // The length is a power of two that fits, so nothing is lost.
        let from = (start % self.samples.len().max(1) as u64) as usize;
        let (head, tail) = self.samples.split_at(from);
        let first = count.min(tail.len());
        let rest = (count - first).min(head.len());
        (
            tail.get(..first).unwrap_or_default(),
            head.get(..rest).unwrap_or_default(),
        )
    }

    /// Forgets what waits to be played.
    pub fn clear(&self) {
        self.skip_to.store(self.end(), Ordering::Release);
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume.to_bits(), Ordering::Relaxed);
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Fills what the device asks for; silence where there is nothing.
    fn read<T: SizedSample + FromSample<f32>>(&self, out: &mut [T]) {
        if self.is_paused() {
            out.fill(T::EQUILIBRIUM);
            self.read.store(self.place(), Ordering::Release);
            return;
        }
        let start = self.place();
        let waiting = usize::try_from(self.end().saturating_sub(start)).unwrap_or(usize::MAX);
        let count = waiting.min(out.len());
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let (first, rest) = self.places(start, count);
        let (sound, silence) = out.split_at_mut(count);
        let (sound_first, sound_rest) = sound.split_at_mut(first.len());
        for (part, slots) in [(sound_first, first), (sound_rest, rest)] {
            for (sample, slot) in part.iter_mut().zip(slots) {
                let value = f32::from_bits(slot.load(Ordering::Relaxed)) * volume;
                *sample = T::from_sample(value);
            }
        }
        silence.fill(T::EQUILIBRIUM);
        self.read.store(start + count as u64, Ordering::Release);
    }
}

/// An open sound device, playing what is in its store. Dropping it stops the sound.
pub struct Device {
    pub store: Arc<Store>,
    _stream: cpal::Stream,
}

impl Device {
    /// The default sound device, or else the first other one that works.
    pub fn open() -> Result<Self, String> {
        let host = cpal::default_host();
        let default = host
            .default_output_device()
            .ok_or_else(|| "there is none".to_owned())
            .and_then(|device| Self::with_default_config(&device));
        default.or_else(|error| {
            let others = host.output_devices().map_err(|_| error.clone())?;
            others
                .filter(|device| {
                    // A device that throws the sound away is no help.
                    device
                        .description()
                        .is_ok_and(|about| about.driver().is_some_and(|driver| driver != "null"))
                })
                .find_map(|device| {
                    Self::with_default_config(&device)
                        .ok()
                        .or_else(|| Self::with_any_config(&device))
                })
                .ok_or(error)
        })
    }

    fn with_default_config(device: &cpal::Device) -> Result<Self, String> {
        let config = device
            .default_output_config()
            .map_err(|error| error.to_string())?;
        Self::with_config(device, &config)
    }

    fn with_any_config(device: &cpal::Device) -> Option<Self> {
        let mut ranges: Vec<_> = device.supported_output_configs().ok()?.collect();
        ranges.sort_by(|a, b| b.cmp_default_heuristics(a));
        ranges.into_iter().find_map(|range| {
            let usual = 44_100.clamp(range.min_sample_rate(), range.max_sample_rate());
            [
                range.with_max_sample_rate(),
                range.with_sample_rate(usual),
                range.with_sample_rate(range.min_sample_rate()),
            ]
            .iter()
            .find_map(|config| Self::with_config(device, config).ok())
        })
    }

    fn with_config(device: &cpal::Device, config: &SupportedStreamConfig) -> Result<Self, String> {
        let mut wanted: StreamConfig = config.config();
        // About 50 ms, as a power of two.
        wanted.buffer_size =
            BufferSize::Fixed(((wanted.sample_rate / 20).max(2) / 2 + 1).next_power_of_two());
        let store = Arc::new(Store::new(wanted.channels, wanted.sample_rate));
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(device, wanted, &store),
            SampleFormat::F64 => build::<f64>(device, wanted, &store),
            SampleFormat::I8 => build::<i8>(device, wanted, &store),
            SampleFormat::I16 => build::<i16>(device, wanted, &store),
            SampleFormat::I24 => build::<cpal::I24>(device, wanted, &store),
            SampleFormat::I32 => build::<i32>(device, wanted, &store),
            SampleFormat::I64 => build::<i64>(device, wanted, &store),
            SampleFormat::U8 => build::<u8>(device, wanted, &store),
            SampleFormat::U16 => build::<u16>(device, wanted, &store),
            SampleFormat::U24 => build::<cpal::U24>(device, wanted, &store),
            SampleFormat::U32 => build::<u32>(device, wanted, &store),
            SampleFormat::U64 => build::<u64>(device, wanted, &store),
            other => return Err(format!("it wants {other} samples")),
        }
        .and_then(|stream| stream.play().map(|()| stream))
        .map_err(|error| error.to_string())?;
        Ok(Self {
            store,
            _stream: stream,
        })
    }

    /// Makes the sound of files fit the device.
    pub fn converter(&self) -> Converter {
        Converter::new(self.store.channels, self.store.rate)
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    store: &Arc<Store>,
) -> Result<cpal::Stream, cpal::Error> {
    let (reader, watcher) = (Arc::clone(store), Arc::clone(store));
    device.build_output_stream::<T, _, _>(
        config,
        move |out, _| reader.read(out),
        move |error| match error.kind() {
            ErrorKind::DeviceNotAvailable
            | ErrorKind::StreamInvalidated
            | ErrorKind::HostUnavailable => {
                log::warn!("the sound device is gone: {error}");
                watcher.lost.store(true, Ordering::Relaxed);
            }
            ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => {
                log::debug!("sound device: {error}");
            }
            _ => log::warn!("sound device: {error}"),
        },
        None,
    )
}

/// Changes the sample rate (in a straight line between two samples) and the number of channels
/// of the pieces of a file, one after the other.
pub struct Converter {
    channels: usize,
    rate: u32,
    from_channels: usize,
    from_rate: u32,
    /// A step in the file and in the output, as the smallest whole numbers.
    step: (u32, u32),
    /// Where the next output lies between `last` and the frame after it, out of `step.1`.
    phase: u32,
    last: Vec<f32>,
}

impl Converter {
    pub fn new(channels: u16, rate: u32) -> Self {
        Self {
            channels: usize::from(channels.max(1)),
            rate: rate.max(1),
            from_channels: 0,
            from_rate: 0,
            step: (1, 1),
            phase: 0,
            last: Vec::new(),
        }
    }

    /// Starts anew, after a jump in the file.
    pub fn reset(&mut self) {
        self.last.clear();
        self.phase = 0;
    }

    /// Adds `piece`, whole frames of `channels` samples at `rate`, to `out`.
    pub fn convert(&mut self, piece: &[f32], channels: u16, rate: u32, out: &mut Vec<f32>) {
        let from = (usize::from(channels.max(1)), rate.max(1));
        if (self.from_channels, self.from_rate) != from {
            self.finish(out);
            (self.from_channels, self.from_rate) = from;
            let common = common_divisor(self.from_rate, self.rate);
            self.step = (self.from_rate / common, self.rate / common);
        }
        let frames = piece.chunks_exact(self.from_channels);
        let (from_step, to_step) = self.step;
        if from_step == to_step {
            if self.from_channels == self.channels {
                out.extend_from_slice(piece);
            } else {
                for frame in frames {
                    push_frame(out, self.channels, frame.len(), |channel| {
                        frame.get(channel).copied()
                    });
                }
            }
            return;
        }
        let part = 1.0 / to_step as f32;
        for next in frames {
            if !self.last.is_empty() {
                while self.phase < to_step {
                    let along = self.phase as f32 * part;
                    push_frame(out, self.channels, next.len(), |channel| {
                        let (a, b) = (*self.last.get(channel)?, *next.get(channel)?);
                        Some(a + (b - a) * along)
                    });
                    self.phase += from_step;
                }
                self.phase -= to_step;
            }
            self.last.clear();
            self.last.extend_from_slice(next);
        }
    }

    /// Adds the last frame, which waited for the one after it.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if !self.last.is_empty() && self.phase < self.step.1 {
            push_frame(out, self.channels, self.last.len(), |channel| {
                self.last.get(channel).copied()
            });
        }
        self.reset();
    }
}

/// Adds one frame of `channels` samples made from one of `from`: a single channel goes to the
/// left and the right, other missing channels are silent, and extra ones are left out.
fn push_frame(
    out: &mut Vec<f32>,
    channels: usize,
    from: usize,
    sample: impl Fn(usize) -> Option<f32>,
) {
    for channel in 0..channels {
        let source = if from == 1 && channel == 1 {
            0
        } else {
            channel
        };
        out.push(sample(source).unwrap_or(0.0));
    }
}

fn common_divisor(a: u32, b: u32) -> u32 {
    if b == 0 {
        a.max(1)
    } else {
        common_divisor(b, a % b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(range: std::ops::Range<usize>) -> Vec<f32> {
        range.map(|number| number as f32).collect()
    }

    #[test]
    fn what_is_written_is_read_in_order_and_silence_after_it() {
        let store = Store::new(2, 4);
        assert_eq!(store.room(), 8);
        let mut out = [9.0_f32; 4];
        // Around the end of the ring several times.
        for round in 0..5 {
            let start = round * 6;
            store.write(&numbers(start..start + 6));
            store.read(&mut out);
            assert_eq!(out[..], numbers(start..start + 4)[..]);
            store.read(&mut out);
            assert_eq!(out[..2], numbers(start + 4..start + 6)[..]);
            assert_eq!(out[2..], [0.0, 0.0]);
        }
        assert_eq!(store.played_since(0), Duration::from_millis(3750));
        store.write(&numbers(0..20));
        assert_eq!(store.room(), 0, "no more than fits is taken");
    }

    #[test]
    fn a_pause_keeps_the_place_and_clearing_skips_what_waits() {
        let store = Store::new(1, 8);
        store.write(&numbers(1..5));
        store.set_paused(true);
        let mut out = [9_i16; 2];
        store.read(&mut out);
        assert_eq!(out, [0, 0]);
        assert_eq!(store.lasts(), Duration::from_millis(500));
        store.clear();
        let mark = store.end();
        assert!(store.has_played(mark));
        assert_eq!(store.room(), 4, "the device may still be reading");
        store.read(&mut out);
        assert_eq!(store.room(), 8);
        store.set_paused(false);
        store.write(&[0.5, 0.25]);
        store.set_volume(0.5);
        let mut out = [9.0_f32; 3];
        store.read(&mut out);
        assert_eq!(out, [0.25, 0.125, 0.0]);
        assert_eq!(store.played_since(mark), Duration::from_millis(250));
    }

    #[test]
    fn pieces_are_converted_as_one() {
        let convert = |sizes: usize, channels: u16, from: u32, to: (u16, u32)| {
            let mut converter = Converter::new(to.0, to.1);
            let mut out = Vec::new();
            for piece in numbers(0..12).chunks(sizes) {
                converter.convert(piece, channels, from, &mut out);
            }
            converter.finish(&mut out);
            out
        };
        assert_eq!(convert(4, 2, 48_000, (2, 48_000)), numbers(0..12));
        // Twice the rate: a sample between each two.
        let double = convert(3, 1, 24_000, (1, 48_000));
        assert_eq!(double, convert(12, 1, 24_000, (1, 48_000)));
        assert_eq!(double.len(), 23);
        assert_eq!(double[..4], [0.0, 0.5, 1.0, 1.5]);
        // Half the rate: every other one.
        assert_eq!(
            convert(4, 1, 96_000, (1, 48_000)),
            [0.0, 2.0, 4.0, 6.0, 8.0, 10.0]
        );
        assert_eq!(
            convert(12, 1, 48_000, (2, 48_000))[..4],
            [0.0, 0.0, 1.0, 1.0]
        );
        assert_eq!(
            convert(12, 2, 48_000, (1, 48_000)),
            [0.0, 2.0, 4.0, 6.0, 8.0, 10.0]
        );
        assert_eq!(
            convert(12, 2, 48_000, (4, 48_000))[..4],
            [0.0, 1.0, 0.0, 0.0]
        );
        // 44.1 kHz to 48 kHz keeps the length and the shape.
        let mut converter = Converter::new(1, 48_000);
        let (tone, mut out) = (numbers(0..44_100), Vec::new());
        for piece in tone.chunks(1152) {
            converter.convert(piece, 1, 44_100, &mut out);
        }
        converter.finish(&mut out);
        assert!((47_998..=48_001).contains(&out.len()), "{}", out.len());
        for (index, sample) in out.iter().enumerate().take(47_990) {
            assert!(
                (sample - index as f32 * 0.918_75).abs() < 0.02,
                "{index}: {sample}"
            );
        }
    }
}
