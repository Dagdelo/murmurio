//! MurmurIO engine. For now only `capture-test`: proves mic and per-app capture on this PC.
#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod sessions;

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("capture-test") => {
            let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10);
            let wav_dir = args.iter().position(|a| a == "--wav").and_then(|i| args.get(i + 1)).cloned();
            if let Err(e) = capture_test(secs, wav_dir) {
                eprintln!("capture-test failed: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("usage: murmurio-engine capture-test [seconds] [--wav DIR]");
            std::process::exit(2);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("murmurio-engine runs on Windows only");
    std::process::exit(2);
}

/// Captures the mic and every session-owning process tree for `secs`, then prints per-stream stats.
/// Audio is written only when `wav_dir` is given; by default nothing is stored.
#[cfg(windows)]
fn capture_test(secs: u64, wav_dir: Option<String>) -> capture::Res<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    sessions::init_com()?;
    let pids = sessions::session_pids()?;
    let apps = sessions::tree_roots(&pids, &sessions::process_table()?);
    eprintln!("{} session pids, {} tree roots", pids.len(), apps.len());

    let mut targets = vec![("mic".to_string(), capture::Target::Mic)];
    targets.extend(apps.iter().map(|a| (format!("{}-{}", a.exe, a.pid), capture::Target::App { pid: a.pid })));

    let stop = Arc::new(AtomicBool::new(false));
    let handles: Vec<_> = targets
        .into_iter()
        .map(|(name, target)| {
            let stop = stop.clone();
            let wav_path = wav_dir.as_ref().map(|d| std::path::Path::new(d).join(format!("{name}.wav")));
            let handle = std::thread::spawn(move || {
                let spec = hound::WavSpec {
                    channels: 1,
                    sample_rate: capture::RATE as u32,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                };
                // create_new: never overwrite an earlier recording.
                let mut writer = match &wav_path {
                    Some(p) => Some(hound::WavWriter::new(
                        std::io::BufWriter::new(std::fs::File::create_new(p)?),
                        spec,
                    )?),
                    None => None,
                };
                let stats = capture::run(target, stop, |samples| {
                    if let Some(w) = writer.as_mut() {
                        for &s in samples {
                            w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
                        }
                    }
                    Ok(())
                })?;
                if let Some(w) = writer {
                    w.finalize()?;
                }
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(stats)
            });
            (name, handle)
        })
        .collect();

    std::thread::sleep(std::time::Duration::from_secs(secs));
    stop.store(true, Ordering::Relaxed);

    println!("stream\tseconds\tcoverage\tlongest_wait_ms\tgap_s\tpackets\tsilent\tdiscont\tts_err\ttimeouts\tpeak\trms");
    let mut failed = 0;
    for (name, handle) in handles {
        match handle.join().expect("capture thread panicked") {
            Ok(s) => println!(
                "{name}\t{:.2}\t{:.3}\t{}\t{:.2}\t{}\t{}\t{}\t{}\t{}\t{:.3}\t{:.4}",
                s.frames as f64 / capture::RATE as f64,
                s.coverage(),
                s.longest_wait.as_millis(),
                s.gap_hns as f64 / 1e7,
                s.packets,
                s.silent_packets,
                s.discontinuities,
                s.timestamp_errors,
                s.timeouts,
                s.peak,
                s.rms()
            ),
            Err(e) => {
                failed += 1;
                println!("{name}\terror: {e}");
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} stream(s) failed").into());
    }
    Ok(())
}
