//! Carries call sound between the modem's USB port and the computer.
use crate::modem::Port;
use cpal::{
    Device, FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::VecDeque,
    io,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread::{self, JoinHandle},
};

/// Samples per second on the modem side, 16-bit mono.
const RATE: f32 = 16_000.;
/// A quarter of a second. More would be heard as delay.
const BUFFER: usize = 4_000;

#[derive(Clone, Default)]
struct Queue(Arc<Mutex<VecDeque<f32>>>);

impl Queue {
    fn push(&self, sample: f32) {
        let mut queue = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() == BUFFER {
            queue.pop_front();
        }
        queue.push_back(sample);
    }

    fn pop(&self) -> f32 {
        let mut queue = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        queue.pop_front().unwrap_or(0.)
    }
}

/// Microphone rate to modem rate. Averaging also removes most of what would alias.
struct Down {
    step: f32,
    phase: f32,
    sum: f32,
    count: f32,
}

impl Down {
    fn new(rate: f32) -> Self {
        Self {
            step: RATE / rate,
            phase: 0.,
            sum: 0.,
            count: 0.,
        }
    }

    fn add(&mut self, sample: f32, mut out: impl FnMut(f32)) {
        self.sum += sample;
        self.count += 1.;
        self.phase += self.step;
        let average = self.sum / self.count;
        while self.phase >= 1. {
            self.phase -= 1.;
            out(average);
            (self.sum, self.count) = (0., 0.);
        }
    }
}

/// Modem rate to speaker rate, with straight lines between samples.
struct Up {
    step: f32,
    phase: f32,
    from: f32,
    to: f32,
}

impl Up {
    fn new(rate: f32) -> Self {
        Self {
            step: RATE / rate,
            phase: 0.,
            from: 0.,
            to: 0.,
        }
    }

    fn next(&mut self, mut read: impl FnMut() -> f32) -> f32 {
        self.phase += self.step;
        while self.phase >= 1. {
            self.phase -= 1.;
            self.from = self.to;
            self.to = read();
        }
        self.from + (self.to - self.from) * self.phase
    }
}

/// Sound runs until this is dropped.
pub struct Bridge {
    stop: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Bridge {
    pub fn start(port: Box<dyn Port>) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));
        let (ready, started) = mpsc::channel();
        let flags = (stop.clone(), muted.clone());
        // Streams cannot move between threads on every system.
        let thread = thread::spawn(move || {
            let (microphone, speaker) = (Queue::default(), Queue::default());
            let streams = open(&microphone, &speaker);
            let running = streams.is_ok();
            let _ = ready.send(streams.as_ref().map(|_| ()).map_err(Clone::clone));
            if running {
                carry(port, &microphone, &speaker, &flags.0, &flags.1);
            }
        });
        started
            .recv()
            .unwrap_or_else(|_| Err("The sound stopped.".into()))?;
        Ok(Self {
            stop,
            muted,
            thread: Some(thread),
        })
    }

    pub fn mute(&self, on: bool) {
        self.muted.store(on, Relaxed);
    }

    /// False when the modem's sound port failed.
    pub fn alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The modem sends all the time, so its samples also set the pace for sending.
/// A write that is ahead of the reads blocks the port.
fn carry(
    mut port: Box<dyn Port>,
    microphone: &Queue,
    speaker: &Queue,
    stop: &AtomicBool,
    muted: &AtomicBool,
) {
    let mut buffer = [0; 640];
    let mut kept = 0;
    let mut failures = 0;
    while !stop.load(Relaxed) {
        let count = match port.read(&mut buffer[kept..]) {
            Ok(0) => return,
            Ok(count) => kept + count,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return,
        };
        let samples = count / 2;
        let mut answer = Vec::with_capacity(count);
        for pair in buffer[..samples * 2].as_chunks::<2>().0 {
            speaker.push(i16::from_le_bytes(*pair).to_sample());
            let mut sample = microphone.pop();
            if muted.load(Relaxed) {
                sample = 0.;
            }
            answer.extend(i16::from_sample(sample).to_le_bytes());
        }
        // An odd byte is half of the next sample.
        kept = count % 2;
        buffer[0] = buffer[count - 1];
        // Hearing the caller matters more, so stop talking into a stuck port.
        if failures < 5 {
            failures = match port.write_all(&answer) {
                Ok(()) => 0,
                Err(_) => failures + 1,
            };
        }
    }
}

fn open(microphone: &Queue, speaker: &Queue) -> Result<(Option<Stream>, Stream), String> {
    let host = cpal::default_host();
    let output = host
        .default_output_device()
        .ok_or("No speaker or headphones.")?;
    let speaker = play(&output, speaker.clone()).map_err(|e| format!("Speaker: {e}"))?;
    // Listening without a microphone is still useful.
    let input = host
        .default_input_device()
        .and_then(|input| record(&input, microphone.clone()).ok());
    Ok((input, speaker))
}

fn play(device: &Device, queue: Queue) -> Result<Stream, String> {
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    match config.sample_format() {
        SampleFormat::F32 => play_as::<f32>(device, config.into(), queue),
        SampleFormat::I16 => play_as::<i16>(device, config.into(), queue),
        SampleFormat::I32 => play_as::<i32>(device, config.into(), queue),
        other => Err(format!("unsupported format {other}")),
    }
}

fn play_as<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: StreamConfig,
    queue: Queue,
) -> Result<Stream, String> {
    let mut up = Up::new(config.sample_rate as f32);
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                for frame in data.chunks_mut(config.channels.into()) {
                    frame.fill(T::from_sample(up.next(|| queue.pop())));
                }
            },
            |_| {},
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn record(device: &Device, queue: Queue) -> Result<Stream, String> {
    let config = device.default_input_config().map_err(|e| e.to_string())?;
    match config.sample_format() {
        SampleFormat::F32 => record_as::<f32>(device, config.into(), queue),
        SampleFormat::I16 => record_as::<i16>(device, config.into(), queue),
        SampleFormat::I32 => record_as::<i32>(device, config.into(), queue),
        other => Err(format!("unsupported format {other}")),
    }
}

fn record_as<T: SizedSample>(
    device: &Device,
    config: StreamConfig,
    queue: Queue,
) -> Result<Stream, String>
where
    f32: FromSample<T>,
{
    let mut down = Down::new(config.sample_rate as f32);
    let stream = device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                for frame in data.chunks(config.channels.into()) {
                    let sum: f32 = frame.iter().map(|s| f32::from_sample(*s)).sum();
                    down.add(sum / frame.len() as f32, |sample| queue.push(sample));
                }
            },
            |_| {},
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

#[test]
fn a_second_stays_a_second() {
    for rate in [8_000, 16_000, 44_100, 48_000] {
        let mut out = Vec::new();
        let mut down = Down::new(rate as f32);
        for _ in 0..rate {
            down.add(0.5, |sample| out.push(sample));
        }
        assert!(
            (15_990..=16_010).contains(&out.len()),
            "{rate}: {}",
            out.len()
        );
        assert!(out.iter().all(|sample| (sample - 0.5).abs() < 1e-5));
        let mut read = 0;
        let mut up = Up::new(rate as f32);
        let last = (0..rate).fold(0., |_, _| {
            up.next(|| {
                read += 1;
                0.5
            })
        });
        assert!((15_990..=16_010).contains(&read), "{rate}: {read}");
        assert!((last - 0.5).abs() < 1e-5);
    }
}
