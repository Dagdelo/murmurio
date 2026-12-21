//! Process-isolated decoder with bounded pipes. The host remains responsive to lease loss.
use crate::{
    host::Host,
    sidecar::{self, Message, Stream},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use murmurio_protocol::{Backend, Device, Glossary, Language, Model, RATE, Report, Settings};
use murmurio_supervisor::{Worker, spawn_worker};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    os::windows::fs::MetadataExt,
    path::Path,
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

pub struct Decoder {
    recognizer: Pipe,
    vad: Option<Pipe>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Whisper,
    Silero,
    Nemotron,
}

struct Pipe {
    role: Role,
    child: Worker,
    input: SyncSender<Vec<u8>>,
    messages: Receiver<Result<Message>>,
    last_message: Instant,
    ping: Option<Instant>,
}

fn regular(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.file_attributes() & 0x400 == 0,
        "invalid runtime file"
    );
    Ok(())
}

fn digest(path: &Path) -> Result<String> {
    regular(path)?;
    let mut input = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(murmurio_protocol::hex(&hash.finalize()))
}

// The installer authenticates this manifest and locks the version directory against user writes.
fn verify_native(dir: &Path) -> Result<String> {
    ensure!(
        dir.symlink_metadata()?.file_attributes() & 0x400 == 0,
        "invalid runtime directory"
    );
    let manifest = dir.join("murmurio-stt.sha256");
    regular(&manifest)?;
    ensure!(manifest.metadata()?.len() <= 16384, "invalid manifest");
    let entries = fs::read_to_string(manifest)?;
    let mut files = BTreeMap::new();
    for line in entries.lines() {
        let (hash, name) = line.split_once("  ").context("malformed manifest")?;
        ensure!(
            hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && (name == "murmurio-stt.exe" || name.ends_with(".dll"))
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
                && files.insert(name, hash).is_none(),
            "invalid native inventory"
        );
    }
    let executable = files
        .get("murmurio-stt.exe")
        .context("missing native worker")?
        .to_string();
    for entry in fs::read_dir(dir)? {
        let item = entry?;
        if item.file_name() == "murmurio-stt.sha256" {
            continue;
        }
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| anyhow!("invalid filename"))?;
        let expected = files
            .remove(name.as_str())
            .context("unexpected native file")?;
        ensure!(digest(&item.path())? == expected, "native digest mismatch");
    }
    ensure!(files.is_empty(), "incomplete runtime");
    Ok(executable)
}

fn verify_model(folder: &Path, (name, expected): (&str, &str)) -> Result<String> {
    let path = folder.join(name);
    ensure!(digest(&path)? == expected, "model digest mismatch");
    Ok(path.to_str().context("invalid model path")?.to_owned())
}

// The optional local kit is separate from both the Whisper DLL set and the service package.
pub fn verify_nemotron(root: &Path) -> Result<()> {
    let kit = root.join("nemotron");
    ensure!(
        kit.symlink_metadata()?.file_attributes() & 0x400 == 0,
        "linked test kit"
    );
    verify_native(&kit.join("asr"))?;
    verify_native(&kit.join("vad"))?;
    verify_model(&kit, sidecar::model_file(Model::Nemotron))?;
    verify_model(&root.join("models"), sidecar::SILERO)?;
    Ok(())
}

impl Pipe {
    fn launch(
        root: &Path,
        role: Role,
        config: &Settings,
        glossary: &Glossary,
        worker: u64,
    ) -> Result<(Self, Backend, String)> {
        let models = root.join("models");
        let kit = root.join("nemotron");
        let model = sidecar::model_file(config.model);
        let vad = sidecar::SILERO;
        let (native, args, commit, model_hash, vad_hash, device) = match role {
            Role::Whisper => (
                root.join("native"),
                vec![verify_model(&models, model)?, verify_model(&models, vad)?],
                sidecar::WHISPER,
                model.1,
                vad.1,
                config.device,
            ),
            Role::Silero => (
                kit.join("vad"),
                vec!["--vad-only".to_owned(), verify_model(&models, vad)?],
                sidecar::WHISPER,
                "",
                vad.1,
                Device::Cpu,
            ),
            Role::Nemotron => (
                kit.join("asr"),
                vec![verify_model(&kit, model)?],
                sidecar::NEMO,
                model.1,
                "",
                Device::Cuda,
            ),
        };
        let exe_hash = verify_native(&native)?;
        let child = spawn_worker(&native.join("murmurio-stt.exe"), &args)?;
        let mut stdout = child.stdout.try_clone()?;
        let mut stdin = child.stdin.try_clone()?;
        let (input, commands) = mpsc::sync_channel::<Vec<u8>>(64);
        let (reply, messages) = mpsc::sync_channel(64);
        thread::spawn(move || {
            while let Ok(bytes) = commands.recv() {
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        thread::spawn(move || {
            loop {
                let message = sidecar::read(&mut stdout, commit);
                let failed = message.is_err();
                if reply.send(message).is_err() || failed {
                    break;
                }
            }
        });
        let mut decoder = Self {
            role,
            child,
            input,
            messages,
            last_message: Instant::now(),
            ping: None,
        };
        decoder.send(sidecar::load(
            worker,
            config.sources.first().map_or(Language::En, |s| s.language),
            device,
            (role == Role::Nemotron).then_some(glossary),
        ))?;
        let ready = decoder.messages.recv_timeout(Duration::from_secs(40))??;
        let Message::Ready {
            worker: loaded,
            backend,
            adapter,
            model_hash: actual_model,
            vad_hash: actual_vad,
            exe_hash: actual_exe,
        } = ready
        else {
            bail!("recognizer rejected initialization")
        };
        ensure!(
            loaded == worker
                && model_hash == actual_model
                && vad_hash == actual_vad
                && exe_hash == actual_exe,
            "recognizer identity mismatch"
        );
        ensure!(
            match device {
                Device::Auto => true,
                Device::Cpu => backend == Backend::Cpu,
                Device::Cuda => backend == Backend::Cuda,
                Device::Gpu => backend != Backend::Cpu,
            },
            "requested backend unavailable"
        );
        decoder.last_message = Instant::now();
        Ok((decoder, backend, adapter))
    }

    fn send(&self, bytes: Vec<u8>) -> Result<()> {
        self.input
            .try_send(bytes)
            .map_err(|_| anyhow!("worker write stalled"))
    }

    fn poll(&mut self, host: &mut Host, now_ms: i64, asr: Option<&Pipe>) -> Result<()> {
        ensure!(!self.child.try_wait()?, "native worker stopped");
        for _ in 0..64 {
            match self.messages.try_recv() {
                Ok(message) => {
                    self.last_message = Instant::now();
                    self.ping = None;
                    let message = message?;
                    ensure!(
                        match self.role {
                            Role::Whisper => true,
                            Role::Silero => matches!(
                                message,
                                Message::Opened(_)
                                    | Message::Reset(_)
                                    | Message::Vad { .. }
                                    | Message::Pong
                            ),
                            Role::Nemotron => matches!(
                                message,
                                Message::Result { .. } | Message::Cancelled(_) | Message::Pong
                            ),
                        },
                        "unexpected message for worker role"
                    );
                    if let Some(cancel) = host.handle(message, now_ms)? {
                        asr.unwrap_or(self).send(cancel)?;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => bail!("worker stream closed"),
            }
        }
        if let Some(at) = self.ping {
            ensure!(
                at.elapsed() < Duration::from_secs(4),
                "worker ping timed out"
            );
        } else if self.last_message.elapsed() >= Duration::from_secs(2) {
            self.send(sidecar::ping())?;
            self.ping = Some(Instant::now());
        }
        Ok(())
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

impl Decoder {
    pub fn launch(
        root: &Path,
        config: &Settings,
        glossary: &Glossary,
        worker: u64,
    ) -> Result<(Self, Report)> {
        config.validate()?;
        let streaming = config.model == Model::Nemotron;
        let role = if streaming {
            ensure!(
                root.join("nemotron").symlink_metadata()?.file_attributes() & 0x400 == 0,
                "linked test kit"
            );
            Role::Nemotron
        } else {
            Role::Whisper
        };
        let (recognizer, backend, mut adapter) =
            Pipe::launch(root, role, config, glossary, worker)?;
        let vad = if streaming {
            adapter = format!("Nemotron · {adapter}");
            Some(Pipe::launch(root, Role::Silero, config, glossary, worker)?.0)
        } else {
            None
        };
        Ok((Self { recognizer, vad }, Report::Ready { backend, adapter }))
    }

    pub fn send(&self, bytes: Vec<u8>) -> Result<()> {
        if let Some(vad) = &self.vad {
            match bytes.get(4) {
                Some(2 | 7) => return vad.send(bytes), // VAD / open
                Some(4) => vad.send(bytes.clone())?,   // both reset, only Silero acknowledges
                Some(3 | 5) => {}                      // decode / cancel
                _ => bail!("unexpected host frame"),
            }
        }
        self.recognizer.send(bytes)
    }

    pub fn step(&mut self, host: &mut Host, now_ms: i64) -> Result<()> {
        if let Some(vad) = &mut self.vad {
            vad.poll(host, now_ms, Some(&self.recognizer))?;
        }
        self.recognizer.poll(host, now_ms, None)?;
        host.tick(&mut |bytes| self.send(bytes))
    }
}

/// Exercise the same bounded host and worker without touching live endpoints.
pub fn replay(args: &[String]) -> Result<()> {
    ensure!(
        args.len() >= 2
            && args[2..].iter().all(|a| matches!(
                a.as_str(),
                "--cpu" | "--small" | "--pt" | "--dual" | "--nemotron" | "--glossary-stdin"
            )),
        "usage: replay ROOT WAV [--cpu] [--small | --nemotron] [--pt] [--dual] [--glossary-stdin]"
    );
    let root = Path::new(&args[0]).canonicalize()?;
    let flag = |name: &str| args[2..].iter().any(|a| a == name);
    ensure!(
        !(flag("--nemotron") && (flag("--small") || flag("--cpu"))),
        "Nemotron requires its CUDA model"
    );
    let settings = Settings {
        device: if flag("--cpu") {
            Device::Cpu
        } else {
            Device::Cuda
        },
        model: if flag("--nemotron") {
            Model::Nemotron
        } else if flag("--small") {
            Model::Small
        } else {
            Model::Turbo
        },
        ..Default::default()
    };
    let lang = if flag("--pt") {
        Language::Pt
    } else {
        Language::En
    };
    let glossary = if flag("--glossary-stdin") {
        let mut input = Vec::new();
        std::io::stdin().take(131073).read_to_end(&mut input)?;
        ensure!(input.len() <= 131072, "glossary too large");
        let mut glossary: Glossary =
            serde_json::from_slice(&input).map_err(|_| anyhow!("invalid glossary JSON"))?;
        glossary.normalize()?;
        glossary.active([lang])
    } else {
        Glossary::default()
    };
    let mut wav = hound::WavReader::open(&args[1])?;
    let spec = wav.spec();
    ensure!(
        spec.sample_rate == RATE as u32
            && spec.channels == 1
            && spec.bits_per_sample == 16
            && spec.sample_format == hound::SampleFormat::Int,
        "expected PCM16 mono at 16 kHz"
    );
    let duration = wav.duration() as u64;
    let mut samples = wav.samples::<i16>();
    let (mut decoder, ready) = Decoder::launch(&root, &settings, &glossary, 1)?;
    println!("{}", serde_json::to_string(&ready)?);
    let mut host = Host::for_model(settings.model, &glossary);
    let count = if flag("--dual") { 2 } else { 1 };
    let streams = (0..count)
        .map(|slot| Stream {
            slot,
            generation: 1,
        })
        .collect::<Vec<_>>();
    for &s in &streams {
        decoder.send(host.open(s, lang, 0, false)?)?;
    }
    let start = Instant::now();
    let mut fed = 0u64;
    let mut end = None;
    loop {
        let now = start.elapsed();
        // Deliver a packet when its last sample has actually played.
        let next = (fed + 1600).min(duration);
        if end.is_none() && now.as_nanos() * RATE as u128 >= u128::from(next) * 1_000_000_000 {
            let chunk = samples
                .by_ref()
                .take((next - fed) as usize)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(chunk.len() as u64 == next - fed, "truncated audio");
            let eof = next == duration;
            for &s in &streams {
                host.append(s, &chunk, eof)?;
            }
            fed = next;
            if eof {
                end = Some(now);
            }
        }
        decoder.step(&mut host, now.as_millis() as i64)?;
        while let Some(out) = host.output.pop_front() {
            println!("{}", serde_json::to_string(&out.report)?);
        }
        if streams.iter().all(|&s| host.ready_to_close(s)) {
            break;
        }
        ensure!(
            end.is_none_or(|e| now - e < Duration::from_secs(35)),
            "tail not settled"
        );
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
