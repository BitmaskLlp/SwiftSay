mod devices;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cpal::{
    Device, DeviceId, SampleFormat, StreamError,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use thiserror::Error;

pub const MAX_DURATION: Duration = Duration::from_secs(120);
const WARNING_SECONDS: usize = 10;
const OUTPUT_RATE: u32 = 16_000;
const START_TIMEOUT: Duration = Duration::from_secs(3);
const WORKER_POLL: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureStatus {
    Recording,
    NearingLimit,
    LimitReached,
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    #[error("No microphone is available")]
    NoDevice,
    #[error("The selected microphone was disconnected or its configuration changed")]
    Disconnected,
    #[error("Microphone permission was denied")]
    PermissionDenied,
    #[error("The microphone format is unsupported")]
    UnsupportedFormat,
    #[error("Audio was lost because the microphone buffer overran")]
    Overrun,
    #[error("No audible microphone signal was captured")]
    Silence,
    #[error("The microphone did not provide audio in time")]
    StartTimeout,
    #[error("The microphone backend failed")]
    Backend,
    #[error("The audio worker stopped")]
    Worker,
}

pub struct WavRecording {
    pub bytes: Vec<u8>,
    pub duration: Duration,
}

#[derive(Default)]
struct Shared {
    meter: AtomicU32,
    frames: AtomicUsize,
    sample_rate: AtomicUsize,
    error: AtomicU8,
    stop_input: AtomicBool,
}

impl Shared {
    fn error(&self) -> Result<(), AudioError> {
        match self.error.load(Ordering::Acquire) {
            0 => Ok(()),
            1 => Err(AudioError::Disconnected),
            2 => Err(AudioError::PermissionDenied),
            3 => Err(AudioError::Overrun),
            _ => Err(AudioError::Backend),
        }
    }

    fn fail(&self, error: AudioError) {
        let code = match error {
            AudioError::Disconnected => 1,
            AudioError::PermissionDenied => 2,
            AudioError::Overrun => 3,
            _ => 4,
        };
        let _ = self
            .error
            .compare_exchange(0, code, Ordering::Release, Ordering::Relaxed);
    }
}

enum Command {
    Finish,
    Cancel,
}

pub struct Microphone {
    state: Arc<Shared>,
    commands: Sender<Command>,
    worker: Option<JoinHandle<Result<WavRecording, AudioError>>>,
}

impl Microphone {
    pub fn devices() -> Result<Vec<InputDevice>, AudioError> {
        let host = cpal::default_host();
        let default = host
            .default_input_device()
            .and_then(|device| device.id().ok());
        let devices = host
            .input_devices()
            .map_err(|error| backend_error(&error))?
            .filter_map(|device| {
                let id = device.id().ok()?;
                let description = device.description().ok()?;
                let name = description.name().trim();
                let name = if name.is_empty() {
                    id.1.clone()
                } else {
                    name.to_owned()
                };
                Some(InputDevice {
                    is_default: default.as_ref() == Some(&id),
                    id: id.to_string(),
                    name,
                })
            })
            .collect();
        Ok(devices::normalize_devices(devices))
    }

    pub fn start(device: Option<&str>) -> Result<Self, AudioError> {
        let device = device
            .map(str::parse::<DeviceId>)
            .transpose()
            .map_err(|_| AudioError::NoDevice)?;
        let state = Arc::new(Shared::default());
        let (commands, receive_commands) = mpsc::channel();
        let (startup, receive_startup) = mpsc::sync_channel(1);
        let capture_state = state.clone();
        let worker = thread::Builder::new()
            .name("swiftsay-microphone".into())
            .spawn(move || capture(device, capture_state, receive_commands, startup))
            .map_err(|_| AudioError::Worker)?;

        let microphone = Self {
            state,
            commands,
            worker: Some(worker),
        };
        receive_startup.recv().map_err(|_| AudioError::Worker)??;
        Ok(microphone)
    }

    pub fn meter(&self) -> f32 {
        f32::from_bits(self.state.meter.load(Ordering::Relaxed))
    }

    pub fn status(&self) -> Result<CaptureStatus, AudioError> {
        self.state.error()?;
        let rate = self.state.sample_rate.load(Ordering::Acquire);
        if rate == 0 {
            return Ok(CaptureStatus::Recording);
        }
        let frames = self.state.frames.load(Ordering::Acquire);
        let limit = MAX_DURATION.as_secs() as usize * rate;
        Ok(if frames >= limit {
            CaptureStatus::LimitReached
        } else if limit.saturating_sub(frames) <= WARNING_SECONDS * rate {
            CaptureStatus::NearingLimit
        } else {
            CaptureStatus::Recording
        })
    }

    pub fn finish(mut self) -> Result<WavRecording, AudioError> {
        self.state.stop_input.store(true, Ordering::Release);
        let _ = self.commands.send(Command::Finish);
        self.join()
    }

    fn join(&mut self) -> Result<WavRecording, AudioError> {
        self.worker
            .take()
            .ok_or(AudioError::Worker)?
            .join()
            .map_err(|_| AudioError::Worker)?
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.state.stop_input.store(true, Ordering::Release);
            let _ = self.commands.send(Command::Cancel);
            let _ = self.join();
        }
    }
}

// One producer and one consumer. Release/acquire publication prevents either
// side from reading or reusing bytes before the other has finished with them.
struct NativeBuffer {
    bytes: Box<[AtomicU8]>,
    read: AtomicUsize,
    written: AtomicUsize,
}

impl NativeBuffer {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: (0..capacity.next_power_of_two())
                .map(|_| AtomicU8::new(0))
                .collect(),
            read: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
        }
    }

    fn push(&self, bytes: &[u8]) -> Result<(), AudioError> {
        let written = self.written.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        if bytes.len() > self.bytes.len() - written.wrapping_sub(read) {
            return Err(AudioError::Overrun);
        }
        for (index, byte) in bytes.iter().copied().enumerate() {
            self.bytes[written.wrapping_add(index) & (self.bytes.len() - 1)]
                .store(byte, Ordering::Relaxed);
        }
        self.written
            .store(written.wrapping_add(bytes.len()), Ordering::Release);
        Ok(())
    }

    fn drain(&self, frame_size: usize, mut consume: impl FnMut(usize)) {
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        for offset in (0..written.wrapping_sub(read)).step_by(frame_size) {
            consume(read.wrapping_add(offset) & (self.bytes.len() - 1));
        }
        self.read.store(written, Ordering::Release);
    }

    fn downmix(&self, frame: usize, format: SampleFormat, channels: usize) -> f32 {
        let sum: f64 = (0..channels)
            .map(|channel| self.sample(frame + channel * format.sample_size(), format))
            .filter(|sample| sample.is_finite())
            .map(f64::from)
            .sum();
        (sum / channels as f64).clamp(-1.0, 1.0) as f32
    }

    fn sample(&self, offset: usize, format: SampleFormat) -> f32 {
        let mut bytes = [0; 8];
        for (index, byte) in bytes[..format.sample_size()].iter_mut().enumerate() {
            *byte = self.bytes[(offset + index) & (self.bytes.len() - 1)].load(Ordering::Relaxed);
        }

        match format {
            SampleFormat::I8 => i8::from_ne_bytes([bytes[0]]) as f32 / 128.0,
            SampleFormat::U8 => (bytes[0] as f32 - 128.0) / 128.0,
            SampleFormat::I16 => {
                i16::from_ne_bytes(bytes[..2].try_into().unwrap()) as f32 / 32768.0
            }
            SampleFormat::U16 => {
                (u16::from_ne_bytes(bytes[..2].try_into().unwrap()) as f32 - 32768.0) / 32768.0
            }
            SampleFormat::I24 => {
                i32::from_ne_bytes(bytes[..4].try_into().unwrap()) as f32 / 8388608.0
            }
            SampleFormat::U24 => {
                (u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as f32 - 8388608.0) / 8388608.0
            }
            SampleFormat::I32 => {
                i32::from_ne_bytes(bytes[..4].try_into().unwrap()) as f32 / 2147483648.0
            }
            SampleFormat::U32 => {
                (u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as f32 - 2147483648.0)
                    / 2147483648.0
            }
            SampleFormat::I64 => i64::from_ne_bytes(bytes) as f32 / 9223372036854775808.0,
            SampleFormat::U64 => {
                (u64::from_ne_bytes(bytes) as f32 - 9223372036854775808.0) / 9223372036854775808.0
            }
            SampleFormat::F32 => f32::from_ne_bytes(bytes[..4].try_into().unwrap()),
            SampleFormat::F64 => f64::from_ne_bytes(bytes) as f32,
            _ => unreachable!("only PCM input formats are opened"),
        }
    }
}

fn backend_error(error: &impl std::fmt::Display) -> AudioError {
    classify_backend(&error.to_string())
}

fn classify_backend(message: &str) -> AudioError {
    // CPAL 0.17 passes permissions through as a backend diagnostic.
    if [
        "permission denied",
        "access is denied",
        "access denied",
        "e_accessdenied",
        "0x80070005",
    ]
    .iter()
    .any(|description| {
        message
            .as_bytes()
            .windows(description.len())
            .any(|bytes| bytes.eq_ignore_ascii_case(description.as_bytes()))
    }) {
        AudioError::PermissionDenied
    } else {
        AudioError::Backend
    }
}

fn get_device(id: Option<DeviceId>) -> Result<Device, AudioError> {
    let host = cpal::default_host();
    if let Some(id) = id {
        host.device_by_id(&id).ok_or(AudioError::Disconnected)
    } else {
        host.default_input_device().ok_or(AudioError::NoDevice)
    }
}

fn capture(
    device: Option<DeviceId>,
    state: Arc<Shared>,
    commands: Receiver<Command>,
    startup: SyncSender<Result<(), AudioError>>,
) -> Result<WavRecording, AudioError> {
    let mut started = false;
    let result = run_capture(device, &state, commands, || {
        started = true;
        let _ = startup.send(Ok(()));
    });
    if !started {
        let _ = startup.send(result.as_ref().map(|_| ()).map_err(|error| *error));
    }
    result
}

fn run_capture(
    device: Option<DeviceId>,
    state: &Arc<Shared>,
    commands: Receiver<Command>,
    started: impl FnOnce(),
) -> Result<WavRecording, AudioError> {
    let device = get_device(device)?;
    let config = device.default_input_config().map_err(|error| match error {
        cpal::DefaultStreamConfigError::DeviceNotAvailable => AudioError::Disconnected,
        cpal::DefaultStreamConfigError::StreamTypeNotSupported => AudioError::UnsupportedFormat,
        _ => backend_error(&error),
    })?;
    let format = config.sample_format();
    let channels = usize::from(config.channels());
    let rate = config.sample_rate() as usize;
    if channels == 0
        || channels > 64
        || rate == 0
        || rate > 384_000
        || !matches!(
            format,
            SampleFormat::I8
                | SampleFormat::I16
                | SampleFormat::I24
                | SampleFormat::I32
                | SampleFormat::I64
                | SampleFormat::U8
                | SampleFormat::U16
                | SampleFormat::U24
                | SampleFormat::U32
                | SampleFormat::U64
                | SampleFormat::F32
                | SampleFormat::F64
        )
    {
        return Err(AudioError::UnsupportedFormat);
    }

    let frame_size = channels * format.sample_size();
    let max_frames = rate * MAX_DURATION.as_secs() as usize;
    let buffer = Arc::new(NativeBuffer::new(rate.div_ceil(2) * frame_size));
    let callback_buffer = buffer.clone();
    let callback_state = state.clone();
    let error_state = state.clone();
    let mut received = 0;
    let stream = device
        .build_input_stream_raw(
            &config.config(),
            format,
            move |input, _| {
                if callback_state.stop_input.load(Ordering::Acquire) || received >= max_frames {
                    return;
                }
                let input = input.bytes();
                let frames = (input.len() / frame_size).min(max_frames - received);
                if let Err(error) = callback_buffer.push(&input[..frames * frame_size]) {
                    callback_state.fail(error);
                    return;
                }
                received += frames;
                callback_state.frames.store(received, Ordering::Release);
            },
            move |error| {
                error_state.fail(match error {
                    StreamError::DeviceNotAvailable | StreamError::StreamInvalidated => {
                        AudioError::Disconnected
                    }
                    StreamError::BufferUnderrun => AudioError::Overrun,
                    StreamError::BackendSpecific { err } => classify_backend(&err.description),
                });
            },
            Some(START_TIMEOUT),
        )
        .map_err(|error| match error {
            cpal::BuildStreamError::DeviceNotAvailable => AudioError::Disconnected,
            cpal::BuildStreamError::StreamConfigNotSupported => AudioError::UnsupportedFormat,
            _ => backend_error(&error),
        })?;
    stream.play().map_err(|error| match error {
        cpal::PlayStreamError::DeviceNotAvailable => AudioError::Disconnected,
        _ => backend_error(&error),
    })?;

    let deadline = Instant::now() + START_TIMEOUT;
    while state.frames.load(Ordering::Acquire) == 0 {
        state.error()?;
        if Instant::now() >= deadline {
            return Err(AudioError::StartTimeout);
        }
        thread::sleep(WORKER_POLL);
    }
    state.error()?;
    state.sample_rate.store(rate, Ordering::Release);
    started();

    let mut stream = Some(stream);
    let mut mono = Vec::with_capacity(rate.saturating_mul(10).min(max_frames));
    let mut drain = || {
        let before = mono.len();
        let mut sum_squares = 0.0;
        buffer.drain(frame_size, |frame| {
            let sample = buffer.downmix(frame, format, channels);
            sum_squares += sample * sample;
            mono.push(sample);
        });
        let count = mono.len() - before;
        if count != 0 {
            let rms = (sum_squares / count as f32).sqrt();
            state.meter.store(rms.to_bits(), Ordering::Relaxed);
        }
    };

    loop {
        if state.error().is_err() || state.frames.load(Ordering::Acquire) >= max_frames {
            drop(stream.take());
        }
        drain();

        match commands.recv_timeout(WORKER_POLL) {
            Ok(Command::Finish) => break,
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Command::Cancel) | Err(RecvTimeoutError::Disconnected) => {
                return Err(AudioError::Worker);
            }
        }
    }
    drop(stream.take());
    drain();
    state.error()?;
    encode(&mono, rate as u32)
}

fn encode(mono: &[f32], rate: u32) -> Result<WavRecording, AudioError> {
    let frames = mono
        .len()
        .min(rate as usize * MAX_DURATION.as_secs() as usize);
    if frames == 0
        || mono[..frames]
            .iter()
            .map(|&sample| f64::from(sample) * f64::from(sample))
            .sum::<f64>()
            / (frames as f64)
            < 1e-6
    {
        return Err(AudioError::Silence);
    }

    let samples =
        ((frames as u64 * u64::from(OUTPUT_RATE) + u64::from(rate) / 2) / u64::from(rate)) as u32;
    let samples = samples.max(1);
    let payload = samples * 2;
    let mut bytes = Vec::with_capacity(payload as usize + 44);
    bytes.extend(b"RIFF");
    bytes.extend((36 + payload).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes()); // PCM
    bytes.extend(1_u16.to_le_bytes()); // mono
    bytes.extend(OUTPUT_RATE.to_le_bytes());
    bytes.extend((OUTPUT_RATE * 2).to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(payload.to_le_bytes());

    if rate == OUTPUT_RATE {
        for &sample in &mono[..samples as usize] {
            let pcm = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            bytes.extend(pcm.to_le_bytes());
        }
    } else {
        let ratio = f64::from(rate) / f64::from(OUTPUT_RATE);
        for output in 0..samples {
            // Average over each output interval when reducing the rate. Interpolate
            // when increasing it so quiet, low-rate devices do not produce steps.
            let offset = f64::from(output) * ratio;
            let first = (offset as usize).min(frames - 1);
            let sample = if ratio >= 1.0 {
                let end = (offset + ratio).min(frames as f64);
                let last = (end.ceil() as usize).min(frames);
                let mut weighted = 0.0;
                for (index, sample) in (first..).zip(&mono[first..last]) {
                    let overlap = ((index + 1) as f64).min(end) - (index as f64).max(offset);
                    weighted += overlap * f64::from(*sample);
                }
                (weighted / (end - offset)) as f32
            } else {
                let phase = offset.fract() as f32;
                mono[first] * (1.0 - phase) + mono[(first + 1).min(frames - 1)] * phase
            };
            let pcm = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            bytes.extend(pcm.to_le_bytes());
        }
    }

    Ok(WavRecording {
        bytes,
        duration: Duration::from_secs_f64(f64::from(samples) / f64::from(OUTPUT_RATE)),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn convert_fixture(
        format: SampleFormat,
        rate: u32,
        channels: usize,
        pcm: impl Iterator<Item = u8>,
    ) -> WavRecording {
        let pcm: Vec<_> = pcm.collect();
        let input = NativeBuffer::new(pcm.len());
        input.push(&pcm).unwrap();
        let mut mono = Vec::new();
        input.drain(channels * format.sample_size(), |frame| {
            mono.push(input.downmix(frame, format, channels));
        });
        encode(&mono, rate).unwrap()
    }

    fn decode_output(recording: WavRecording, seconds: u32) -> Vec<i16> {
        assert_eq!(recording.duration, Duration::from_secs(u64::from(seconds)));
        let mut reader = hound::WavReader::new(Cursor::new(recording.bytes)).unwrap();
        assert_eq!(reader.spec().channels, 1);
        assert_eq!(reader.spec().sample_rate, OUTPUT_RATE);
        assert_eq!(reader.spec().bits_per_sample, 16);
        assert_eq!(reader.duration(), OUTPUT_RATE * seconds);
        reader.samples().collect::<Result<Vec<_>, _>>().unwrap()
    }

    #[test]
    fn stereo_f32_48k_downmixes_and_clips() {
        let pcm = (0..48_000)
            .flat_map(|index| {
                if index < 24_000 {
                    [0.75_f32, 0.25]
                } else {
                    [2.0, 1.0]
                }
            })
            .flat_map(f32::to_ne_bytes);
        let wav = convert_fixture(SampleFormat::F32, 48_000, 2, pcm);
        let frames = decode_output(wav, 1);
        assert_eq!(frames[0], 16_384);
        assert_eq!(frames[8_000], i16::MAX);
    }

    #[test]
    fn mono_i16_44100_preserves_duration_and_negative_full_scale() {
        let pcm = (0..44_100).flat_map(|_| i16::MIN.to_ne_bytes());
        let wav = convert_fixture(SampleFormat::I16, 44_100, 1, pcm);
        let frames = decode_output(wav, 1);
        assert!(frames.iter().all(|sample| *sample == i16::MIN));
    }

    #[test]
    fn cap_and_silence_are_enforced() {
        assert!(matches!(
            encode(&[0.0; 320], OUTPUT_RATE),
            Err(AudioError::Silence)
        ));
        let frames = vec![0.5; (MAX_DURATION.as_secs() + 1) as usize * OUTPUT_RATE as usize];
        let wav = encode(&frames, OUTPUT_RATE).unwrap();
        assert_eq!(decode_output(wav, 120).len(), 1_920_000);
    }

    #[test]
    fn bounded_buffer_reports_overrun_and_preserves_frame_order_on_wrap() {
        let buffer = NativeBuffer::new(8);
        buffer.push(&[128, 129, 130, 131, 132, 133]).unwrap();
        assert_eq!(buffer.push(&[134, 135, 136]), Err(AudioError::Overrun));

        let mut samples = Vec::new();
        buffer.drain(1, |offset| {
            samples.push(buffer.sample(offset, SampleFormat::U8))
        });
        buffer.push(&[134, 135, 136, 137]).unwrap();
        buffer.drain(1, |offset| {
            samples.push(buffer.sample(offset, SampleFormat::U8))
        });
        assert!(
            samples
                .iter()
                .copied()
                .eq((0..10).map(|sample| sample as f32 / 128.0))
        );
    }
}
