//! MurmurIO session process and the original file and capture diagnostics.
#[cfg(windows)]
use murmurio_engine::{capture, sessions};
#[cfg(windows)]
mod decode;
#[cfg(any(windows, test))]
mod words;

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        #[cfg(feature = "service")]
        Some("--observe-chrome") if args.len() == 2 => {
            if murmurio_engine::attribution::observe_once().is_err() {
                std::process::exit(1);
            }
        }
        #[cfg(feature = "service")]
        Some("--supervised") if args.len() == 2 => {
            if murmurio_engine::listener::run().is_err() {
                std::process::exit(1);
            }
        }
        #[cfg(feature = "service")]
        Some("--list-sources") if args.len() == 2 => {
            if murmurio_engine::listener::list_sources().is_err() {
                std::process::exit(1);
            }
        }
        #[cfg(feature = "service")]
        Some("replay") => {
            if let Err(error) = murmurio_engine::native::replay(&args[2..]) {
                eprintln!("replay failed: {error:#}");
                std::process::exit(1);
            }
        }
        Some("capture-test") => {
            if let Err(e) = capture_test(&args[2..]) {
                eprintln!("capture-test failed: {e}");
                std::process::exit(1);
            }
        }
        Some("transcribe") => {
            if let Err(e) = transcribe(&args[2..]) {
                eprintln!("transcribe failed: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("usage: murmurio-engine capture-test [seconds] [--wav DIR]");
            eprintln!("       murmurio-engine transcribe WAV --model FILE [--lang pt|en] [--cpu] [--repeat N]");
            #[cfg(feature = "service")]
            eprintln!("       murmurio-engine replay ROOT WAV [--cpu] [--small] [--pt]");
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
fn capture_test(args: &[String]) -> capture::Res<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let secs: u64 = match args.first().filter(|a| !a.starts_with("--")) {
        Some(s) => s.parse().map_err(|e| format!("seconds: {e}"))?,
        None => 10,
    };
    let wav_dir = opt(args, "--wav")?;

    let _com = sessions::init_com()?;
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
            Ok(s) if s.frames == 0 => {
                failed += 1;
                println!("{name}\terror: no audio delivered");
            }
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

/// The value after `name`, or None when the option isn't given.
#[cfg(windows)]
fn opt<'a>(args: &'a [String], name: &str) -> capture::Res<Option<&'a str>> {
    let Some(i) = args.iter().position(|a| a == name) else { return Ok(None) };
    match args.get(i + 1).filter(|v| !v.starts_with("--")) {
        Some(v) => Ok(Some(v)),
        None => Err(format!("{name} needs a value").into()),
    }
}

/// Decodes a 16 kHz mono WAV `--repeat` times and prints each decode's time, then the words with their confidence.
#[cfg(windows)]
fn transcribe(args: &[String]) -> capture::Res<()> {
    let wav = args.first().filter(|a| !a.starts_with("--")).ok_or("missing WAV")?;
    let model = opt(args, "--model")?.ok_or("missing --model FILE")?;
    let lang = opt(args, "--lang")?;
    if lang.is_some_and(|l| l != "pt" && l != "en") {
        return Err("--lang must be pt or en".into());
    }
    let repeat: std::num::NonZeroUsize = opt(args, "--repeat")?.unwrap_or("1").parse().map_err(|e| format!("--repeat: {e}"))?;

    let mut reader = hound::WavReader::open(wav)?;
    let spec = reader.spec();
    if spec.channels != 1 || spec.sample_rate != capture::RATE as u32 || spec.bits_per_sample != 16 {
        return Err(format!("{wav} must be 16 kHz mono 16-bit, got {spec:?}").into());
    }
    let audio = reader.samples::<i16>().map(|s| s.map(|s| s as f32 / 32768.0)).collect::<Result<Vec<_>, _>>()?;

    let started = std::time::Instant::now();
    let mut decoder = decode::Decoder::load(model, !args.iter().any(|a| a == "--cpu"))?;
    println!("load_ms\t{}", started.elapsed().as_millis());
    let mut words = Vec::new();
    for _ in 0..repeat.get() {
        let started = std::time::Instant::now();
        words = decoder.decode(&audio, lang)?;
        println!("decode_ms\t{}", started.elapsed().as_millis());
    }
    println!("start_s\tend_s\tp\tword");
    for w in words {
        println!("{:.2}\t{:.2}\t{:.3}\t{}", w.start as f64 / 100.0, w.end as f64 / 100.0, w.p, w.text);
    }
    Ok(())
}
