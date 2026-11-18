//! Streaming audio engine: HTTP (Icecast) -> ADTS/HE-AAC decoder (fdk-aac)
//! -> small ring buffer -> system output (WASAPI via cpal).
//!
//! Everything runs on one thread per playback session plus the audio
//! callback. The ring buffer holds at most a few seconds of PCM, which keeps
//! memory use at roughly one megabyte.

use std::collections::VecDeque;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use fdk_aac::dec::{Decoder, DecoderError, Transport};

use crate::api;

/// Audio needed before playback (re)starts.
const PREBUFFER_SECS: f32 = 1.0;
/// Upper bound of buffered audio.
const BUFFER_SECS: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Stopped = 0,
    Connecting = 1,
    Buffering = 2,
    Playing = 3,
    Reconnecting = 4,
}

impl State {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => State::Connecting,
            2 => State::Buffering,
            3 => State::Playing,
            4 => State::Reconnecting,
            _ => State::Stopped,
        }
    }
    pub fn is_active(self) -> bool {
        self != State::Stopped
    }
}

struct Shared {
    /// Incremented on every start/stop so stale sessions can't change state.
    generation: AtomicU64,
    state: AtomicU8,
    volume: AtomicU32,
    error: Mutex<Option<String>>,
}

impl Shared {
    fn set_state(&self, generation: u64, state: State, ctx: &egui::Context) {
        if self.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        let old = self.state.swap(state as u8, Ordering::SeqCst);
        if old != state as u8 {
            if state == State::Playing
                && let Ok(mut e) = self.error.lock() {
                    *e = None;
                }
            ctx.request_repaint();
        }
    }

    fn set_error(&self, generation: u64, msg: String, ctx: &egui::Context) {
        if self.generation.load(Ordering::SeqCst) != generation {
            return;
        }
        if let Ok(mut e) = self.error.lock() {
            *e = Some(msg);
        }
        ctx.request_repaint();
    }
}

pub struct Player {
    shared: Arc<Shared>,
    stop_flag: Option<Arc<AtomicBool>>,
    ctx: egui::Context,
}

impl Player {
    pub fn new(ctx: egui::Context, volume: f32) -> Self {
        Self {
            shared: Arc::new(Shared {
                generation: AtomicU64::new(0),
                state: AtomicU8::new(State::Stopped as u8),
                volume: AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()),
                error: Mutex::new(None),
            }),
            stop_flag: None,
            ctx,
        }
    }

    pub fn state(&self) -> State {
        State::from_u8(self.shared.state.load(Ordering::SeqCst))
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().ok().and_then(|e| e.clone())
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn play(&mut self, url: String) {
        self.stop();
        let generation = self.shared.generation.load(Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = Some(Arc::clone(&stop));
        self.shared
            .state
            .store(State::Connecting as u8, Ordering::SeqCst);

        let shared = Arc::clone(&self.shared);
        let ctx = self.ctx.clone();
        let spawned = thread::Builder::new()
            .name("rr-stream".into())
            .spawn(move || session(url, generation, stop, shared, ctx));
        if let Err(e) = spawned {
            self.shared
                .state
                .store(State::Stopped as u8, Ordering::SeqCst);
            if let Ok(mut err) = self.shared.error.lock() {
                *err = Some(e.to_string());
            }
        }
    }

    pub fn stop(&mut self) {
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
        self.shared
            .state
            .store(State::Stopped as u8, Ordering::SeqCst);
        if let Ok(mut e) = self.shared.error.lock() {
            *e = None;
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------------
// Ring buffer shared between decoder thread and audio callback

struct Ring {
    queue: Mutex<VecDeque<f32>>,
    capacity: usize,
    prebuffer: usize,
    /// Set by the callback once enough audio is buffered, cleared on underrun.
    primed: AtomicBool,
}

enum Push {
    Done,
    Stopped,
    DeviceLost,
}

impl Ring {
    fn new(sample_rate: u32) -> Self {
        let per_sec = sample_rate as f32 * 2.0;
        let capacity = (per_sec * BUFFER_SECS) as usize;
        Self {
            queue: Mutex::new(VecDeque::with_capacity(capacity)),
            capacity,
            prebuffer: (per_sec * PREBUFFER_SECS) as usize,
            primed: AtomicBool::new(false),
        }
    }

    /// Appends samples, waiting while the buffer is full (back-pressure on the socket).
    fn push(&self, samples: &[f32], stop: &AtomicBool, failed: &AtomicBool) -> Push {
        loop {
            if stop.load(Ordering::Relaxed) {
                return Push::Stopped;
            }
            if failed.load(Ordering::Relaxed) {
                return Push::DeviceLost;
            }
            if let Ok(mut q) = self.queue.lock()
                && q.len() + samples.len() <= self.capacity {
                    q.extend(samples.iter().copied());
                    return Push::Done;
                }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

struct Output {
    _stream: cpal::Stream,
    ring: Arc<Ring>,
    sample_rate: u32,
    failed: Arc<AtomicBool>,
    device_id: Option<cpal::DeviceId>,
    last_device_check: Instant,
}

impl Output {
    fn open(sample_rate: u32, shared: &Arc<Shared>, stop: &Arc<AtomicBool>) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "Kein Audioausgabegerät gefunden".to_string())?;
        let device_id = device.id().ok();
        let config = cpal::StreamConfig {
            channels: 2,
            sample_rate,
            buffer_size: cpal::BufferSize::Default,
        };

        let ring = Arc::new(Ring::new(sample_rate));
        let failed = Arc::new(AtomicBool::new(false));

        let cb_ring = Arc::clone(&ring);
        let cb_shared = Arc::clone(shared);
        let cb_stop = Arc::clone(stop);
        let mut gain = 0.0f32;
        let err_failed = Arc::clone(&failed);

        let stream = device
            .build_output_stream::<f32, _, _>(
                config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    if cb_stop.load(Ordering::Relaxed) {
                        data.fill(0.0);
                        return;
                    }
                    let vol = f32::from_bits(cb_shared.volume.load(Ordering::Relaxed));
                    let target = vol * vol; // perceptual volume curve
                    let Ok(mut q) = cb_ring.queue.lock() else {
                        data.fill(0.0);
                        return;
                    };
                    if !cb_ring.primed.load(Ordering::Relaxed) {
                        if q.len() >= cb_ring.prebuffer {
                            cb_ring.primed.store(true, Ordering::Relaxed);
                        } else {
                            data.fill(0.0);
                            return;
                        }
                    }
                    for frame in data.as_chunks_mut::<2>().0 {
                        gain += (target - gain) * 0.0015; // ~15 ms smoothing, no clicks
                        if q.len() >= 2 {
                            let l = q.pop_front().unwrap_or(0.0);
                            let r = q.pop_front().unwrap_or(0.0);
                            frame[0] = l * gain;
                            frame[1] = r * gain;
                        } else {
                            frame[0] = 0.0;
                            frame[1] = 0.0;
                            cb_ring.primed.store(false, Ordering::Relaxed);
                        }
                    }
                },
                move |_err| {
                    err_failed.store(true, Ordering::Relaxed);
                },
                None,
            )
            .map_err(|e| format!("Audioausgabe: {e}"))?;
        stream.play().map_err(|e| format!("Audioausgabe: {e}"))?;

        Ok(Self {
            _stream: stream,
            ring,
            sample_rate,
            failed,
            device_id,
            last_device_check: Instant::now(),
        })
    }

    /// Detects a changed default output device (e.g. headphones plugged in).
    fn device_changed(&mut self) -> bool {
        if self.last_device_check.elapsed() < Duration::from_secs(2) {
            return false;
        }
        self.last_device_check = Instant::now();
        let current = cpal::default_host()
            .default_output_device()
            .and_then(|d| d.id().ok());
        current.is_some() && current != self.device_id
    }
}

// ---------------------------------------------------------------------------
// Session

fn session(url: String, generation: u64, stop: Arc<AtomicBool>, shared: Arc<Shared>, ctx: egui::Context) {
    let agent = api::stream_agent();
    let mut output: Option<Output> = None;
    let mut failures = 0u32;

    while !stop.load(Ordering::SeqCst) {
        let state = if failures == 0 {
            State::Connecting
        } else {
            State::Reconnecting
        };
        shared.set_state(generation, state, &ctx);

        let result = agent
            .get(&url)
            .call()
            .map_err(|e| format!("Verbindung fehlgeschlagen: {e}"))
            .and_then(|resp| {
                let mut reader = resp.into_body().into_reader();
                pump(&mut reader, generation, &stop, &shared, &ctx, &mut output, &mut failures)
            });

        if stop.load(Ordering::SeqCst) {
            break;
        }
        if let Err(e) = result {
            shared.set_error(generation, e, &ctx);
        }
        failures = failures.saturating_add(1);
        shared.set_state(generation, State::Reconnecting, &ctx);

        let wait = Duration::from_secs(u64::from((1u32 << failures.min(4)).min(10)));
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(100));
        }
    }
    drop(output);
}

fn pump(
    reader: &mut impl Read,
    generation: u64,
    stop: &Arc<AtomicBool>,
    shared: &Arc<Shared>,
    ctx: &egui::Context,
    output: &mut Option<Output>,
    failures: &mut u32,
) -> Result<(), String> {
    let mut decoder = Decoder::new(Transport::Adts);
    let _ = decoder.set_max_output_channels(2);

    let mut input = vec![0u8; 8 * 1024];
    let mut pcm = vec![0i16; 2048 * 8];
    let mut samples: Vec<f32> = Vec::with_capacity(2048 * 2);
    let mut bad_frames = 0u32;
    let mut playing = false;

    shared.set_state(generation, State::Buffering, ctx);

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let n = reader
            .read(&mut input)
            .map_err(|e| format!("Verbindung unterbrochen: {e}"))?;
        if n == 0 {
            return Err("Stream wurde vom Server beendet".into());
        }

        let mut offset = 0;
        let mut stuck = 0;
        while offset < n {
            let used = decoder
                .fill(&input[offset..n])
                .map_err(|e| format!("Decoder: {e}"))?;
            offset += used;
            if used == 0 {
                stuck += 1;
                if stuck > 4 {
                    return Err("Decoder blockiert".into());
                }
            } else {
                stuck = 0;
            }

            loop {
                match decoder.decode_frame(&mut pcm) {
                    Ok(()) => {
                        bad_frames = 0;
                        let info = decoder.stream_info();
                        let channels = info.numChannels.max(0) as usize;
                        let rate = info.sampleRate.max(0) as u32;
                        let frames = info.frameSize.max(0) as usize;
                        if channels == 0 || rate == 0 || frames == 0 || frames * channels > pcm.len() {
                            continue;
                        }

                        let reopen = match output.as_mut() {
                            None => true,
                            Some(o) => {
                                o.sample_rate != rate
                                    || o.failed.load(Ordering::Relaxed)
                                    || o.device_changed()
                            }
                        };
                        if reopen {
                            *output = None; // release the old device first
                            *output = Some(Output::open(rate, shared, stop)?);
                        }

                        samples.clear();
                        for f in 0..frames {
                            let base = f * channels;
                            let l = f32::from(pcm[base]) / 32768.0;
                            let r = if channels > 1 {
                                f32::from(pcm[base + 1]) / 32768.0
                            } else {
                                l
                            };
                            samples.push(l);
                            samples.push(r);
                        }

                        let Some(out) = output.as_ref() else { continue };
                        match out.ring.push(&samples, stop, &out.failed) {
                            Push::Done => {}
                            Push::Stopped => return Ok(()),
                            Push::DeviceLost => {
                                *output = None;
                                continue;
                            }
                        }

                        let primed = out.ring.primed.load(Ordering::Relaxed);
                        if primed != playing {
                            playing = primed;
                            if primed {
                                *failures = 0;
                                shared.set_state(generation, State::Playing, ctx);
                            } else {
                                shared.set_state(generation, State::Buffering, ctx);
                            }
                        }
                    }
                    Err(e) if e == DecoderError::NOT_ENOUGH_BITS || e == DecoderError::TRANSPORT_SYNC_ERROR => {
                        break;
                    }
                    Err(e) => {
                        bad_frames += 1;
                        if bad_frames > 200 {
                            return Err(format!("Dekodierfehler: {e}"));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes a few seconds of a live stream (network required):
    /// `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn decodes_live_he_aac_stream() {
        let url = std::env::var("RR_TEST_URL").unwrap_or_else(|_| "https://radiorecord.hostingradio.ru/rr_main96.aacp".into());
        let resp = api::stream_agent().get(&url).call().expect("connect");
        let mut reader = resp.into_body().into_reader();
        let mut decoder = Decoder::new(Transport::Adts);
        let _ = decoder.set_max_output_channels(2);
        let mut input = vec![0u8; 8192];
        let mut pcm = vec![0i16; 2048 * 8];
        let (mut frames_total, mut sum_sq, mut n) = (0usize, 0f64, 0usize);
        let mut info_line = String::new();
        while frames_total < 44_100 * 4 {
            let got = reader.read(&mut input).expect("read");
            assert!(got > 0, "eof");
            let mut off = 0;
            while off < got {
                off += decoder.fill(&input[off..got]).expect("fill");
                loop {
                    match decoder.decode_frame(&mut pcm) {
                        Ok(()) => {
                            let i = decoder.stream_info();
                            let len = (i.frameSize * i.numChannels) as usize;
                            for s in &pcm[..len] {
                                sum_sq += f64::from(*s).powi(2);
                            }
                            n += len;
                            frames_total += i.frameSize as usize;
                            info_line = format!(
                                "rate={} core_rate={} ch={} frame={} aot={} ext_aot={}",
                                i.sampleRate, i.aacSampleRate, i.numChannels, i.frameSize, i.aot, i.extAot
                            );
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        let rms = (sum_sq / n as f64).sqrt() / 32768.0;
        println!("{info_line} rms={rms:.4}");
        assert!(rms > 0.001, "silence");
    }
}
