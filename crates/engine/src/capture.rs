//! One capture stream: the default microphone, or one process tree's output by process loopback.
//! Windows converts to 16 kHz mono f32 for us (AUTOCONVERTPCM), so there is no resampler here.
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use wasapi::*;
use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::WaitForSingleObject;

pub const RATE: usize = 16_000;

/// A gap shorter than this between packet timestamps is scheduling jitter, not lost audio.
const GAP_THRESHOLD_HNS: u64 = 50_000;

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
    /// Packets whose timestamp Windows flagged as unreliable; left out of gap accounting.
    pub timestamp_errors: u64,
    /// Total length of every timestamp gap over the threshold (100 ns units).
    pub gap_hns: u64,
    /// Event waits that timed out while running.
    pub timeouts: u64,
    /// Longest wall-clock wait between two reads that returned data. Catches stalls that timestamps can't.
    pub longest_wait: Duration,
    /// Wall-clock time from start_stream to stop.
    pub elapsed: Duration,
    pub peak: f32,
    sum_sq: f64,
}

impl Stats {
    pub fn rms(&self) -> f32 {
        if self.frames == 0 { 0.0 } else { (self.sum_sq / self.frames as f64).sqrt() as f32 }
    }

    /// Captured audio as a share of wall-clock time; 1.0 means nothing was missed.
    pub fn coverage(&self) -> f64 {
        let secs = self.elapsed.as_secs_f64();
        if secs == 0.0 { 0.0 } else { self.frames as f64 / RATE as f64 / secs }
    }
}

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Captures until `stop` is set, handing every batch of samples read after an event to `sink`. A sink error stops
/// the capture and is returned. Runs on its own thread.
pub fn run(target: Target, stop: Arc<AtomicBool>, mut sink: impl FnMut(&[f32]) -> Res<()>) -> Res<Stats> {
    run_timed(target, stop, || true, |samples, _, _| sink(samples))
}

pub fn run_timed(
    target: Target,
    stop: Arc<AtomicBool>,
    allowed: impl Fn() -> bool,
    mut sink: impl FnMut(&[f32], Option<u64>, bool) -> Res<()>,
) -> Res<Stats> {
    let _com = crate::sessions::init_com()?;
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
    if stop.load(Ordering::Acquire) || !allowed() {
        return Err("capture authorization expired".into());
    }
    client.start_stream()?;
    let started = Instant::now();

    let mut stats = Stats::default();
    let mut bytes: VecDeque<u8> = VecDeque::new();
    let mut samples: Vec<f32> = Vec::new();
    let mut next_ts: Option<u64> = None;
    let mut last_data = started;
    while !stop.load(Ordering::Acquire) && allowed() {
        // Loopback keeps delivering (silent) packets while the app is quiet, as measured on 2026-12-18; the timeout
        // only lets us notice `stop` if the device stops delivering.
        // wasapi's own wait reports a failed wait as a timeout.
        match unsafe { WaitForSingleObject(event.as_handle(), 200) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => {
                stats.timeouts += 1;
                continue;
            }
            _ => return Err(std::io::Error::last_os_error().into()),
        }
        let mut first_timestamp = None;
        let mut gap = false;
        while !stop.load(Ordering::Acquire) && allowed() && capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            let before = bytes.len();
            let info = capture.read_from_device_to_deque(&mut bytes)?;
            let frames = ((bytes.len() - before) / 4) as u64;
            if before == 0 && !info.flags.timestamp_error {
                first_timestamp = Some(info.timestamp);
            }
            gap |= info.flags.data_discontinuity && stats.packets > 0;
            stats.packets += 1;
            stats.silent_packets += info.flags.silent as u64;
            stats.discontinuities += info.flags.data_discontinuity as u64;
            if info.flags.timestamp_error {
                stats.timestamp_errors += 1;
                next_ts = None;
                continue;
            }
            // `index` counts device-rate frames, not converted ones, so gaps are measured in time.
            if let Some(expected) = next_ts {
                let missing = info.timestamp.saturating_sub(expected);
                if missing > GAP_THRESHOLD_HNS {
                    stats.gap_hns += missing;
                    gap = true;
                }
            }
            next_ts = Some(info.timestamp + frames * 10_000_000 / RATE as u64);
        }
        let whole = bytes.len() / 4 * 4;
        if whole == 0 {
            continue;
        }
        let now = Instant::now();
        stats.longest_wait = stats.longest_wait.max(now - last_data);
        last_data = now;
        samples.clear();
        let raw = &bytes.make_contiguous()[..whole];
        samples.extend(raw.as_chunks::<4>().0.iter().map(|&b| f32::from_le_bytes(b)));
        bytes.drain(..whole);
        for &s in &samples {
            stats.peak = stats.peak.max(s.abs());
            stats.sum_sq += (s as f64) * (s as f64);
        }
        stats.frames += samples.len() as u64;
        if allowed() && !stop.load(Ordering::Acquire) {
            sink(&samples, first_timestamp, gap)?;
        }
    }
    stats.elapsed = started.elapsed();
    // A stall right before stop shows up here rather than between two reads.
    stats.longest_wait = stats.longest_wait.max(Instant::now() - last_data);
    client.stop_stream()?;
    Ok(stats)
}
