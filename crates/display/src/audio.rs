//! Off-UI-thread PCM audio playback for QEMU D-Bus `AudioOutListener` using `cpal`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Stream, StreamConfig};
use qemu_display::{AudioOutHandler, PCMInfo, Volume};
use tracing::{debug, warn};

const MAX_BUFFER_SAMPLES: usize = 48_000 * 2; // ~1s stereo cap to prevent runaway latency

struct SharedAudio {
    ring: Mutex<VecDeque<f32>>,
    user_muted: AtomicBool,
    guest_muted: AtomicBool,
    enabled: AtomicBool,
    gain: Mutex<f32>,
}

/// Handle returned to the UI so the user can toggle mute immediately without blocking.
#[derive(Clone)]
pub struct AudioControl {
    shared: Arc<SharedAudio>,
}

impl AudioControl {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(SharedAudio {
                ring: Mutex::new(VecDeque::with_capacity(16_384)),
                user_muted: AtomicBool::new(false),
                guest_muted: AtomicBool::new(false),
                enabled: AtomicBool::new(true),
                gain: Mutex::new(1.0),
            }),
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.user_muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.shared.user_muted.load(Ordering::Relaxed)
    }

    pub fn make_handler(&self) -> DbusAudioOut {
        DbusAudioOut {
            shared: Arc::clone(&self.shared),
            pcm: None,
            stream: None,
        }
    }
}

impl Default for AudioControl {
    fn default() -> Self {
        Self::new()
    }
}

/// `Stream` is held on the audio handler behind a `Mutex` or recreated on init.
/// Since `cpal::Stream` is `!Send` on some platforms, we keep stream ownership on a
/// tiny dedicated audio thread controlled via `std::sync::mpsc`.
enum AudioThreadCmd {
    Init { channels: u16, sample_rate: u32 },
    Fini,
    Shutdown,
}

struct AudioThreadHandle {
    tx: std::sync::mpsc::Sender<AudioThreadCmd>,
}

impl Drop for AudioThreadHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(AudioThreadCmd::Shutdown);
    }
}

pub struct DbusAudioOut {
    shared: Arc<SharedAudio>,
    pcm: Option<PCMInfo>,
    stream: Option<AudioThreadHandle>,
}

impl DbusAudioOut {
    fn ensure_thread(&mut self) -> &AudioThreadHandle {
        if self.stream.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<AudioThreadCmd>();
            let shared = Arc::clone(&self.shared);
            let _ = std::thread::Builder::new()
                .name("vmui-audio".into())
                .spawn(move || audio_thread_main(rx, shared));
            self.stream = Some(AudioThreadHandle { tx });
        }
        self.stream.as_ref().unwrap()
    }
}

#[async_trait::async_trait]
impl AudioOutHandler for DbusAudioOut {
    async fn init(&mut self, _id: u64, info: PCMInfo) {
        debug!(
            "QEMU audio out init: {}Hz {}ch {}bit signed={} float={} be={}",
            info.freq, info.nchannels, info.bits, info.is_signed, info.is_float, info.be
        );
        let channels = u16::from(info.nchannels.max(1));
        let sample_rate = info.freq.max(8_000);
        self.pcm = Some(info);
        if let Ok(mut q) = self.shared.ring.lock() {
            q.clear();
        }
        let handle = self.ensure_thread();
        let _ = handle.tx.send(AudioThreadCmd::Init {
            channels,
            sample_rate,
        });
    }

    async fn fini(&mut self, _id: u64) {
        if let Some(h) = &self.stream {
            let _ = h.tx.send(AudioThreadCmd::Fini);
        }
        if let Ok(mut q) = self.shared.ring.lock() {
            q.clear();
        }
    }

    async fn set_enabled(&mut self, _id: u64, enabled: bool) {
        self.shared.enabled.store(enabled, Ordering::Relaxed);
    }

    async fn set_volume(&mut self, _id: u64, volume: Volume) {
        self.shared
            .guest_muted
            .store(volume.mute, Ordering::Relaxed);
        if !volume.volume.is_empty() {
            let avg = volume.volume.iter().map(|&v| f32::from(v)).sum::<f32>()
                / (volume.volume.len() as f32 * 255.0);
            if let Ok(mut g) = self.shared.gain.lock() {
                *g = avg.clamp(0.0, 1.0);
            }
        }
    }

    async fn write(&mut self, _id: u64, data: Vec<u8>) {
        if !self.shared.enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(pcm) = &self.pcm else { return };
        let Ok(mut ring) = self.shared.ring.lock() else {
            return;
        };

        decode_pcm_to_f32(pcm, &data, &mut ring);
        while ring.len() > MAX_BUFFER_SAMPLES {
            ring.pop_front();
        }
    }
}

fn decode_pcm_to_f32(pcm: &PCMInfo, data: &[u8], out: &mut VecDeque<f32>) {
    match (pcm.bits, pcm.is_float, pcm.is_signed, pcm.be) {
        (16, false, true, false) => {
            for chunk in data.chunks_exact(2) {
                let s = i16::from_le_bytes([chunk[0], chunk[1]]);
                out.push_back(f32::from(s) / 32768.0);
            }
        }
        (16, false, true, true) => {
            for chunk in data.chunks_exact(2) {
                let s = i16::from_be_bytes([chunk[0], chunk[1]]);
                out.push_back(f32::from(s) / 32768.0);
            }
        }
        (32, true, _, false) => {
            for chunk in data.chunks_exact(4) {
                let s = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                out.push_back(s.clamp(-1.0, 1.0));
            }
        }
        (32, false, true, false) => {
            for chunk in data.chunks_exact(4) {
                let s = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                out.push_back((s as f64 / 2_147_483_648.0) as f32);
            }
        }
        (8, false, false, _) => {
            for &b in data {
                out.push_back((f32::from(b) - 128.0) / 128.0);
            }
        }
        _ => {}
    }
}

fn audio_thread_main(rx: std::sync::mpsc::Receiver<AudioThreadCmd>, shared: Arc<SharedAudio>) {
    let mut active_stream: Option<Stream> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            AudioThreadCmd::Init {
                channels,
                sample_rate,
            } => {
                drop(active_stream.take());
                let host = cpal::default_host();
                let Some(device) = host.default_output_device() else {
                    warn!("no host audio output device available");
                    continue;
                };
                let config = StreamConfig {
                    channels,
                    sample_rate,
                    buffer_size: cpal::BufferSize::Default,
                };
                let shared_cb = Arc::clone(&shared);
                match device.build_output_stream(
                    config,
                    move |data: &mut [f32], _| {
                        let muted = shared_cb.user_muted.load(Ordering::Relaxed)
                            || shared_cb.guest_muted.load(Ordering::Relaxed)
                            || !shared_cb.enabled.load(Ordering::Relaxed);
                        let gain = shared_cb.gain.lock().map(|g| *g).unwrap_or(1.0);
                        let Ok(mut ring) = shared_cb.ring.lock() else {
                            data.fill(0.0);
                            return;
                        };
                        for sample in data.iter_mut() {
                            let v = ring.pop_front().unwrap_or(0.0);
                            *sample = if muted { 0.0 } else { v * gain };
                        }
                    },
                    |err| warn!("audio stream error: {err}"),
                    None,
                ) {
                    Ok(stream) => {
                        if let Err(e) = stream.play() {
                            warn!("failed to start audio stream: {e}");
                        } else {
                            let _ = active_stream.replace(stream);
                        }
                    }
                    Err(e) => warn!("failed to open cpal audio output stream: {e}"),
                }
            }
            AudioThreadCmd::Fini => {
                drop(active_stream.take());
            }
            AudioThreadCmd::Shutdown => break,
        }
    }
    drop(active_stream);
}
