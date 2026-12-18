//! One capture stream: the default microphone, or one process tree's output by process loopback.
//! Windows converts to 16 kHz mono f32 for us (AUTOCONVERTPCM), so there is no resampler here.
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use wasapi::*;

pub const RATE: usize = 16_000;

#[derive(Debug, Clone, Copy)]
pub enum Target {
    Mic,
    /// Process loopback including the whole process tree rooted at `pid`.
    App { pid: u32 },
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub frames: u64,
    pub packets: u64,
    pub silent_packets: u64,
    pub discontinuities: u64,
    /// Time between packets that no delivered frames cover, by packet timestamps (100 ns units).
    pub gap_hns: u64,
    pub peak: f32,
    sum_sq: f64,
}

impl Stats {
    pub fn rms(&self) -> f32 {
        if self.frames == 0 { 0.0 } else { (self.sum_sq / self.frames as f64).sqrt() as f32 }
    }
}

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Captures until `stop` is set, handing each packet's samples to `sink`. Runs on its own thread.
pub fn run(target: Target, stop: Arc<AtomicBool>, mut sink: impl FnMut(&[f32])) -> Res<Stats> {
    initialize_mta().ok()?;
    let format = WaveFormat::new(32, 32, SampleType::Float, RATE, 1, None);
    let mut client = match target {
        Target::Mic => DeviceEnumerator::new()?.get_default_device(Direction::Capture)?.get_iaudioclient()?,
        Target::App { pid } => AudioClient::new_application_loopback_client(pid, true)?,
    };
    // 100 ms buffer: small enough for streaming, large enough to ride out scheduling hiccups.
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 1_000_000 };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    let mut stats = Stats::default();
    let mut bytes: VecDeque<u8> = VecDeque::new();
    let mut samples: Vec<f32> = Vec::new();
    let mut next_ts: Option<u64> = None;
    while !stop.load(Ordering::Relaxed) {
        // Loopback keeps delivering (silent) packets while the app is quiet, as measured on 2026-12-18;
        // the timeout only lets us notice `stop` if the device stops delivering.
        if event.wait_for_event(200).is_err() {
            continue;
        }
        while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            let before = bytes.len();
            let info = capture.read_from_device_to_deque(&mut bytes)?;
            let frames = ((bytes.len() - before) / 4) as u64;
            // `index` counts device-rate frames, not converted ones, so gaps are measured in time.
            if let Some(expected) = next_ts {
                // Ignore jitter under 5 ms.
                stats.gap_hns += info.timestamp.saturating_sub(expected + 50_000);
            }
            next_ts = Some(info.timestamp + frames * 10_000_000 / RATE as u64);
            stats.packets += 1;
            stats.silent_packets += info.flags.silent as u64;
            stats.discontinuities += info.flags.data_discontinuity as u64;
        }
        samples.clear();
        let whole = bytes.len() / 4 * 4;
        let raw: Vec<u8> = bytes.drain(..whole).collect();
        samples.extend(raw.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
        for &s in &samples {
            stats.peak = stats.peak.max(s.abs());
            stats.sum_sq += (s as f64) * (s as f64);
        }
        stats.frames += samples.len() as u64;
        sink(&samples);
    }
    client.stop_stream()?;
    Ok(stats)
}
