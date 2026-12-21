//! MurmurIO v2. Only a matching worker/slot/request can consume a decode credit.
use anyhow::{Context, Result, bail, ensure};
use murmurio_protocol::{Backend, Device, Glossary, Language, MAX_STREAMS, MAX_TEXT, Model};
use std::io::{Cursor, Read};

pub const WHISPER: &str = "d1be6fde11ac6e0407606b4e42fe72d34add8037";
pub const NEMO: &str = "abb0523d8c9cd47737ebf0f6cbe389e5537ff0f8";
pub const SILERO: (&str, &str) = (
    "ggml-silero-v6.2.0.bin",
    "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
);
pub const MAX_FRAME: usize = 1 << 20;

pub fn model_file(model: Model) -> (&'static str, &'static str) {
    match model {
        Model::Turbo => (
            "ggml-large-v3-turbo-q5_0.bin",
            "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        ),
        Model::Small => (
            "ggml-small-q5_1.bin",
            "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        ),
        Model::Nemotron => (
            "asr.gguf",
            "3fc991d3badad7277c11030a7519832cddaf2057aafed6d4b25147e953a070b1",
        ),
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Stream {
    pub slot: u8,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub stream: Stream,
    pub id: u64,
    pub utterance: u64,
    pub base: u64,
    pub final_turn: bool,
    pub language: Language,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub probability: f32,
}

#[derive(Debug)]
pub enum Message {
    Ready {
        worker: u64,
        backend: Backend,
        adapter: String,
        model_hash: String,
        vad_hash: String,
        exe_hash: String,
    },
    Opened(Stream),
    Vad {
        stream: Stream,
        sequence: u64,
        processed: u64,
        spans: Vec<(u64, u64)>,
    },
    Result {
        request: Request,
        no_speech: f32,
        text: String,
        words: Vec<Word>,
    },
    Cancelled(Request),
    Error {
        id: u64,
    },
    Reset(Stream),
    Pong,
}

fn frame(kind: u8, write: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut buf = vec![0, 0, 0, 0, kind];
    write(&mut buf);
    let len = (buf.len() - 4) as u32;
    buf[..4].copy_from_slice(&len.to_le_bytes());
    buf
}

fn write_pcm(buf: &mut Vec<u8>, pcm: &[i16]) {
    buf.reserve(pcm.len() * 2);
    for sample in pcm {
        buf.extend_from_slice(&sample.to_le_bytes());
    }
}

fn write_language(buf: &mut Vec<u8>, lang: Language) {
    buf.push(2);
    buf.extend_from_slice(lang.code().as_bytes());
}

pub fn load(worker: u64, language: Language, device: Device, boost: Option<&Glossary>) -> Vec<u8> {
    frame(1, |buf| {
        buf.push(2);
        buf.extend_from_slice(&worker.to_le_bytes());
        buf.push(12);
        write_language(buf, language);
        buf.push(match device {
            Device::Auto => 0,
            Device::Cpu => 1,
            Device::Gpu => 2,
            Device::Cuda => 3,
        });
        buf.push(1);
        // Only the isolated NeMo process accepts the optional versioned speech-context extension.
        if let Some(terms) = boost.filter(|g| g.enabled && !g.is_empty()) {
            buf.push(1);
            for phrases in [&terms.en, &terms.pt] {
                buf.extend_from_slice(&(phrases.len() as u16).to_le_bytes());
                for phrase in phrases {
                    buf.extend_from_slice(&(phrase.len() as u16).to_le_bytes());
                    buf.extend_from_slice(phrase.as_bytes());
                }
            }
        }
    })
}

pub fn ping() -> Vec<u8> {
    frame(6, |_| {})
}

impl Stream {
    fn write(self, buf: &mut Vec<u8>) {
        buf.push(self.slot);
        buf.extend_from_slice(&self.generation.to_le_bytes());
    }
    pub fn open(self, start: u64) -> Vec<u8> {
        frame(7, |buf| {
            self.write(buf);
            buf.extend_from_slice(&start.to_le_bytes());
        })
    }
    pub fn reset(self) -> Vec<u8> {
        frame(4, |buf| self.write(buf))
    }
    pub fn vad(self, seq: u64, start: u64, eof: bool, pcm: &[i16]) -> Vec<u8> {
        frame(2, |buf| {
            self.write(buf);
            buf.extend_from_slice(&seq.to_le_bytes());
            buf.extend_from_slice(&start.to_le_bytes());
            buf.push(eof as u8);
            write_pcm(buf, pcm);
        })
    }
}

impl Request {
    fn write(&self, buf: &mut Vec<u8>) {
        self.stream.write(buf);
        for n in [self.id, self.utterance, self.base] {
            buf.extend_from_slice(&n.to_le_bytes());
        }
        buf.push(self.final_turn as u8);
        write_language(buf, self.language);
    }
    pub fn decode(&self, prompt: &str, pcm: &[i16]) -> Result<Vec<u8>> {
        ensure!(
            prompt.len() <= 800 && !pcm.is_empty() && pcm.len() <= murmurio_protocol::MAX_TURN,
            "invalid decode size"
        );
        Ok(frame(3, |buf| {
            self.write(buf);
            buf.extend_from_slice(&(prompt.len() as u16).to_le_bytes());
            buf.extend_from_slice(prompt.as_bytes());
            write_pcm(buf, pcm);
        }))
    }
    pub fn cancel(&self) -> Vec<u8> {
        frame(5, |buf| buf.extend_from_slice(&self.id.to_le_bytes()))
    }
}

struct Reader<'a>(Cursor<&'a [u8]>);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.0.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.bytes::<1>()?[0])
    }
    fn u16(&mut self) -> Result<usize> {
        Ok(u16::from_le_bytes(self.bytes()?) as usize)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    fn probability(&mut self) -> Result<f32> {
        let val = f32::from_le_bytes(self.bytes()?);
        ensure!((0.0..=1.0).contains(&val), "invalid probability");
        Ok(val)
    }
    fn string(&mut self, len: usize, max: usize) -> Result<String> {
        ensure!(len <= max * 4, "text too long");
        let mut bytes = vec![0u8; len];
        self.0.read_exact(&mut bytes)?;
        let text = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("invalid UTF-8"))?;
        ensure!(
            !text.contains('\0') && text.encode_utf16().count() <= max,
            "invalid text"
        );
        Ok(text)
    }
    fn small(&mut self) -> Result<String> {
        let n = self.byte()? as usize;
        self.string(n, 255)
    }
    fn text(&mut self, max: usize) -> Result<String> {
        let n = self.u16()?;
        self.string(n, max)
    }
    fn stream(&mut self) -> Result<Stream> {
        let slot = self.byte()?;
        let generation = self.u64()?;
        ensure!(
            (slot as usize) < MAX_STREAMS && generation > 0,
            "invalid stream"
        );
        Ok(Stream { slot, generation })
    }
    fn request(&mut self) -> Result<Request> {
        let stream = self.stream()?;
        let id = self.u64()?;
        let utterance = self.u64()?;
        let base = self.u64()?;
        let final_flag = self.byte()?;
        ensure!(id != 0 && final_flag <= 1, "invalid request");
        let language = match self.small()?.as_str() {
            "pt" => Language::Pt,
            "en" => Language::En,
            _ => bail!("invalid language"),
        };
        Ok(Request {
            stream,
            id,
            utterance,
            base,
            final_turn: final_flag != 0,
            language,
        })
    }
}

pub fn read(stream: &mut impl Read, expected_commit: &str) -> Result<Message> {
    let mut size = [0; 4];
    stream.read_exact(&mut size).context("sidecar closed")?;
    let n = u32::from_le_bytes(size) as usize;
    ensure!((1..=MAX_FRAME).contains(&n), "invalid frame length");
    let mut payload = vec![0; n];
    stream.read_exact(&mut payload)?;
    let mut r = Reader(Cursor::new(&payload));
    let message = match r.byte()? {
        0x81 => {
            ensure!(r.byte()? == 2, "sidecar protocol mismatch");
            let worker = r.u64()?;
            ensure!(r.byte()? as usize == MAX_STREAMS, "slot mismatch");
            let backend = match r.u32()? {
                1 => Backend::Cpu,
                13 => Backend::Cuda,
                21 => Backend::Vulkan,
                _ => bail!("invalid backend flags"),
            };
            let version = r.small()?;
            ensure!(
                !version.is_empty()
                    && r.small()? == expected_commit
                    && (expected_commit != NEMO || version == "nemo-speech-asr 0.3.1"),
                "unrecognized sidecar build"
            );
            let adapter = r.small()?;
            ensure!(
                !adapter.chars().any(char::is_control),
                "invalid device name"
            );
            Message::Ready {
                worker,
                backend,
                adapter,
                model_hash: r.small()?,
                vad_hash: r.small()?,
                exe_hash: r.small()?,
            }
        }
        0x82 => {
            let stream = r.stream()?;
            let sequence = r.u64()?;
            let processed = r.u64()?;
            let n = r.u16()?;
            ensure!(n <= 4096, "too many spans");
            let mut spans = Vec::with_capacity(n);
            let mut previous = 0;
            for _ in 0..n {
                let start = r.u64()?;
                let end = r.u64()?;
                ensure!(
                    start >= previous && end > start && end <= processed,
                    "invalid speech span"
                );
                spans.push((start, end));
                previous = end;
            }
            Message::Vad {
                stream,
                sequence,
                processed,
                spans,
            }
        }
        0x83 => {
            let request = r.request()?;
            let no_speech = r.probability()?;
            let text = r.text(MAX_TEXT)?;
            let n = r.u16()?;
            ensure!(n <= 2048, "too many words");
            let mut words = Vec::with_capacity(n);
            for _ in 0..n {
                let text = r.text(256)?;
                let start_ms = r.u32()? as u64;
                let end_ms = r.u32()? as u64;
                ensure!(
                    start_ms <= end_ms && end_ms <= 30_000,
                    "invalid word interval"
                );
                words.push(Word {
                    text,
                    start_ms,
                    end_ms,
                    probability: r.probability()?,
                });
            }
            Message::Result {
                request,
                no_speech,
                text,
                words,
            }
        }
        0x84 => Message::Cancelled(r.request()?),
        0x85 => {
            let _code = r.small()?;
            Message::Error { id: r.u64()? }
        }
        0x86 => Message::Pong,
        0x87 => Message::Opened(r.stream()?),
        0x88 => Message::Reset(r.stream()?),
        _ => bail!("unknown sidecar frame"),
    };
    ensure!(r.0.position() == n as u64, "trailing frame data");
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_reader_delivers_aligned_frames_beyond_u32() {
        let start = u32::MAX as u64 + 1;
        let mut bytes = frame(0x82, |buf| {
            Stream {
                slot: 8,
                generation: 1,
            }
            .write(buf);
            buf.extend(1u64.to_le_bytes());
            buf.extend((start + 512).to_le_bytes());
            buf.extend(1u16.to_le_bytes());
            buf.extend(start.to_le_bytes());
            buf.extend((start + 512).to_le_bytes());
        });
        bytes.extend(frame(0x86, |_| {}));
        let mut input = std::io::BufReader::with_capacity(1, bytes.as_slice());
        let Message::Vad { spans, .. } = read(&mut input, WHISPER).unwrap() else {
            panic!()
        };
        assert_eq!(spans, [(start, start + 512)]);
        assert!(matches!(read(&mut input, WHISPER).unwrap(), Message::Pong));
    }

    #[test]
    fn glossary_wire_extension_is_absent_by_default_and_language_order_is_fixed() {
        let mut phrases = Glossary {
            enabled: false,
            en: vec!["Rust".into()],
            pt: vec!["Olá".into()],
        };
        let frame = |terms: Option<&Glossary>| load(4, Language::Pt, Device::Cuda, terms);
        let baseline = frame(None);
        assert_eq!(frame(Some(&phrases)), baseline);
        phrases.enabled = true;
        let extended = frame(Some(&phrases));
        assert_eq!(&extended[4..baseline.len()], &baseline[4..]);
        assert_eq!(
            &extended[baseline.len()..],
            b"\x01\x01\0\x04\0Rust\x01\0\x04\0Ol\xc3\xa1"
        );
        assert_eq!(
            u32::from_le_bytes(extended[..4].try_into().unwrap()) as usize,
            extended.len() - 4
        );
    }

    #[test]
    fn a_decoder_cannot_report_another_runtime_as_its_own() {
        let ready = |version: &str, commit: &str| {
            frame(0x81, |b| {
                b.push(2);
                b.extend(1_u64.to_le_bytes());
                b.push(MAX_STREAMS as u8);
                b.extend(13_u32.to_le_bytes());
                for field in [version, commit, "CUDA0", "model", "", "worker"] {
                    b.push(field.len() as u8);
                    b.extend(field.as_bytes());
                }
            })
        };
        let current = ready("nemo-speech-asr 0.3.1", NEMO);
        assert!(read(&mut current.as_slice(), NEMO).is_ok());
        assert!(read(&mut current.as_slice(), WHISPER).is_err());
        assert!(read(&mut ready("unexpected", NEMO).as_slice(), NEMO).is_err());
        assert!(read(&mut ready("2.0.0", WHISPER).as_slice(), NEMO).is_err());
    }

    #[test]
    fn rejects_oversize_truncated_and_unexpected_bytes() {
        for bad in [
            vec![0; 4],
            vec![255; 4],
            vec![2, 0, 0, 0, 0x86],
            vec![2, 0, 0, 0, 0x86, 0],
        ] {
            assert!(read(&mut bad.as_slice(), WHISPER).is_err());
        }
        assert_eq!(load(7, Language::En, Device::Cuda, None).last(), Some(&1));
    }
}
