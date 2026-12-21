//! One ordered PCM clock per capture generation. Only the native worker is replaceable.
use crate::sidecar::{Message, Request, Stream, Word};
use crate::speech::{Agreement, Boundary, Gate, MS, reject};
use anyhow::{Result, bail, ensure};
use murmurio_protocol::{Glossary, Language, MAX_STREAMS, Model, RATE, Report, TurnKey};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const RING: u64 = RATE as u64 * 30;
const CHUNK: usize = RATE / 10;

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub struct Output {
    pub report: Report,
    pub pcm: Vec<i16>,
}

impl From<Report> for Output {
    fn from(report: Report) -> Self {
        Self {
            report,
            pcm: Vec::new(),
        }
    }
}

#[derive(Default)]
struct Ring {
    samples: VecDeque<i16>,
    end: u64,
}

impl Ring {
    fn append(&mut self, input: &[i16]) {
        self.samples.extend(input);
        self.end += input.len() as u64;
        let drop = self.samples.len().saturating_sub(RING as usize);
        self.samples.drain(..drop);
    }

    fn first(&self) -> u64 {
        self.end - self.samples.len() as u64
    }

    fn slice(&self, from: u64, to: u64) -> Result<Vec<i16>> {
        ensure!(
            from >= self.first() && from <= to && to <= self.end,
            "audio no longer available"
        );
        let start = (from - self.first()) as usize;
        Ok(self
            .samples
            .range(start..start + (to - from) as usize)
            .copied()
            .collect())
    }
}

// A turn keeps one mapping through previews, audio commit and retries. The next
// turn can adopt a clock correction without changing measured recognition time.
#[derive(Clone, Copy, Default)]
struct Timeline {
    origin_ms: i64,
    utc_offset_ms: i64,
}

impl Timeline {
    fn wall(self, sample: u64) -> i64 {
        self.origin_ms + (sample / MS) as i64 + self.utc_offset_ms
    }
}

struct OpenTurn {
    key: TurnKey,
    timeline: Timeline,
    start: u64,
    base: u64,
    agreement: Agreement,
    last_preview: u64,
    first_ms: Option<i64>,
    previous: (String, usize),
    revision: i64,
}

struct Job {
    key: TurnKey,
    timeline: Timeline,
    start: u64,
    end: u64,
    base: u64,
    pcm: Vec<i16>,
    prompt: String,
    final_turn: bool,
    queued: Instant,
    revision: i64,
    first_ms: Option<i64>,
    retry: bool,
}

struct Pending {
    request: Request,
    job: Job,
    samples: usize,
    since: Instant,
    cancelled: bool,
}

struct Track {
    stream: Stream,
    streaming: bool,
    whisper_prompt: String,
    submitted: Option<(u64, usize)>,
    lang: Language,
    timeline: Timeline,
    buffer: Ring,
    gate: Gate,
    current: Option<OpenTurn>,
    utterances: u64,
    previous_end: u64,
    sent: u64,
    processed: u64,
    warmed_until: Option<u64>,
    sequence: u64,
    acknowledged: u64,
    waiting: VecDeque<(u64, Instant)>,
    closing: bool,
    eof_sent: bool,
    eof_seen: bool,
    opened: bool,
    opening: Instant,
    audio: bool,
    preview: Option<Job>,
}

impl Track {
    fn next_vad(&mut self) -> Result<Option<Vec<u8>>> {
        if !self.opened || self.eof_sent || self.waiting.len() >= 4 {
            return Ok(None);
        }
        let remaining = self.buffer.end - self.sent;
        if remaining < CHUNK as u64 && !self.closing {
            return Ok(None);
        }
        let end = self.buffer.end.min(self.sent + CHUNK as u64);
        let pcm = self.buffer.slice(self.sent, end)?;
        self.eof_sent = self.closing && end == self.buffer.end;
        let bytes = self
            .stream
            .vad(self.sequence, self.sent, self.eof_sent, &pcm);
        self.sent = end;
        self.sequence += 1;
        self.waiting.push_back((end, Instant::now()));
        Ok(Some(bytes))
    }

    fn boundary(
        &mut self,
        boundary: Boundary,
        output: &mut VecDeque<Output>,
    ) -> Result<Option<Job>> {
        self.preview = None;
        match boundary {
            Boundary::Begin(start) => {
                self.utterances += 1;
                let key = TurnKey {
                    slot: self.stream.slot,
                    generation: self.stream.generation,
                    utterance: self.utterances,
                };
                self.current = Some(OpenTurn {
                    key,
                    timeline: self.timeline,
                    start,
                    // Keep one origin for all partials, the final, and retries after a worker restart.
                    base: start
                        .saturating_sub(200 * MS)
                        .max(self.buffer.first())
                        .max(self.previous_end),
                    agreement: Agreement::default(),
                    last_preview: start,
                    first_ms: None,
                    previous: Default::default(),
                    revision: 0,
                });
            }
            Boundary::Discard => {
                if let Some(turn) = self.current.take() {
                    output.push_back(Report::Discard { key: turn.key }.into());
                }
            }
            Boundary::End(span) => {
                let turn = self
                    .current
                    .take()
                    .ok_or_else(|| anyhow::anyhow!("missing turn"))?;
                ensure!(
                    turn.start == span.start && span.end <= self.buffer.end,
                    "wrong speech boundary"
                );
                if self.audio {
                    let report = Report::Clip {
                        key: turn.key,
                        start_ms: turn.timeline.wall(span.start),
                        end_ms: turn.timeline.wall(span.end),
                    };
                    output.push_back(Output {
                        report,
                        pcm: self.buffer.slice(span.start, span.end)?,
                    });
                }
                // A forced cut has no silence between turns. Material from a neighbouring
                // turn must not become a second searchable copy under another ID.
                let base = turn.base.max(self.buffer.first());
                let end = if span.end - span.start >= crate::speech::MAX_SPEECH {
                    span.end
                } else {
                    self.buffer.end.min(span.end + 200 * MS)
                };
                self.previous_end = span.end;
                return Ok(Some(Job {
                    key: turn.key,
                    timeline: turn.timeline,
                    start: span.start,
                    end: span.end,
                    base,
                    pcm: self.buffer.slice(base, end)?,
                    prompt: self.whisper_prompt.clone(),
                    final_turn: true,
                    queued: Instant::now(),
                    revision: turn.revision + 1,
                    first_ms: turn.first_ms,
                    retry: false,
                }));
            }
        }
        Ok(None)
    }

    fn prepare_preview(&mut self, cost_ms: f64, speaking: usize) -> Result<()> {
        let (Some(turn), Some(last)) = (&mut self.current, self.gate.last_speech()) else {
            return Ok(());
        };
        let (base, end, prompt) = if self.streaming {
            // A partial must be a prefix of the final including its 200 ms of post-roll.
            let end = self.processed.min(last + 200 * MS);
            if !self.gate.enough_voice() || end < turn.last_preview + 160 * MS {
                return Ok(());
            }
            (turn.base, end, String::new())
        } else {
            let gap = preview_gap(turn.last_preview == turn.start, cost_ms, speaking);
            if self.processed < turn.last_preview + gap * MS || self.processed >= last + 300 * MS {
                return Ok(());
            }
            // A worker can be catching up after a restart. Do not preview unclassified future turns.
            let earliest = self.processed.saturating_sub(6000 * MS);
            turn.agreement.slide(earliest / MS);
            let base = turn.agreement.window_start(turn.start).max(earliest);
            if self.processed < base + 300 * MS {
                turn.last_preview = self.processed;
                return Ok(());
            }
            (
                base,
                self.processed,
                preview_prompt(&self.whisper_prompt, turn.agreement.prompt()),
            )
        };
        turn.last_preview = end;
        self.preview = Some(Job {
            key: turn.key,
            timeline: turn.timeline,
            start: turn.start,
            end,
            base,
            pcm: self.buffer.slice(base, end)?,
            prompt,
            final_turn: false,
            queued: Instant::now(),
            revision: 0,
            first_ms: None,
            retry: false,
        });
        Ok(())
    }

    fn result(
        &mut self,
        job: Job,
        text: String,
        mut words: Vec<Word>,
        no_speech: f32,
        now_ms: i64,
    ) -> Option<Report> {
        let key = job.key;
        let start_ms = job.timeline.wall(job.start);
        let end_ms = job.timeline.wall(job.end);
        let now_ms = now_ms + job.timeline.utc_offset_ms;
        let first = now_ms.checked_sub(start_ms).filter(|v| *v >= 0);
        if (!self.streaming && words.is_empty()) || reject(&text, no_speech) {
            return job.final_turn.then_some(Report::Discard { key });
        }
        if job.final_turn {
            let duration = (end_ms - start_ms) as u32;
            let pad = (job.start - job.base) / MS;
            let relative = |ms: u64| ms.saturating_sub(pad).min(u64::from(duration)) as u32;
            let words = words
                .into_iter()
                .map(|word| murmurio_protocol::Word {
                    text: word.text,
                    start_ms: relative(word.start_ms),
                    end_ms: relative(word.end_ms),
                    probability: word.probability,
                })
                .collect();
            return Some(Report::Final {
                key,
                start_ms,
                end_ms,
                text,
                revision: job.revision,
                first_text_ms: job.first_ms.or(first),
                first_final_ms: now_ms.checked_sub(end_ms).filter(|v| *v >= 0),
                words,
                tab: Default::default(),
            });
        }
        let turn = self.current.as_mut().filter(|t| t.key == key)?;
        let view = if self.streaming {
            // RNNT partials already describe the entire utterance and may revise earlier words.
            (text, 0)
        } else {
            for word in &mut words {
                word.start_ms += job.base / MS;
                word.end_ms += job.base / MS;
            }
            turn.agreement.update(words)
        };
        if view == turn.previous || view.0.trim().is_empty() {
            return None;
        }
        turn.previous = view;
        turn.first_ms = turn.first_ms.or(first);
        turn.revision += 1;
        Some(Report::Preview {
            key,
            start_ms,
            end_ms,
            text: turn.previous.0.clone(),
            revision: turn.revision,
        })
    }
}

fn preview_prompt(terms: &str, context: String) -> String {
    if terms.is_empty() {
        return context;
    }
    // Keep whole trailing words from the rolling context in the remaining byte budget.
    let mut suffix = "";
    for (i, _) in context.rmatch_indices(' ').chain(std::iter::once((0, ""))) {
        let candidate = context[i..].trim_start();
        if terms.len() + 1 + candidate.len() > 200 {
            break;
        }
        suffix = candidate;
    }
    if suffix.is_empty() {
        terms.to_owned()
    } else {
        format!("{terms} {suffix}")
    }
}

fn preview_gap(first: bool, cost_ms: f64, speaking: usize) -> u64 {
    if first {
        350
    } else {
        (2.0 * cost_ms * speaking as f64).max(350.) as u64
    }
}

#[derive(Default)]
pub struct Host {
    streaming: bool,
    glossary: Glossary,
    tracks: [Option<Track>; MAX_STREAMS],
    resetting: [Option<(Stream, Instant)>; MAX_STREAMS],
    finals: VecDeque<Job>,
    running: Option<Pending>,
    next_request: u64,
    rotation: usize,
    cost_ms: f64,
    pub output: VecDeque<Output>,
}

impl Host {
    pub fn for_model(model: Model, glossary: &Glossary) -> Self {
        Self {
            streaming: model == Model::Nemotron,
            glossary: if model != Model::Nemotron && glossary.enabled {
                glossary.clone()
            } else {
                Glossary::default()
            },
            ..Self::default()
        }
    }

    pub fn open(
        &mut self,
        stream: Stream,
        lang: Language,
        start_ms: i64,
        audio: bool,
    ) -> Result<Vec<u8>> {
        let index = stream.slot as usize;
        ensure!(self.free(index), "slot still active");
        self.tracks[index] = Some(Track {
            stream,
            streaming: self.streaming,
            whisper_prompt: self.glossary.whisper_terms(lang).join(", "),
            submitted: None,
            lang,
            timeline: Timeline {
                origin_ms: start_ms,
                utc_offset_ms: 0,
            },
            buffer: Ring::default(),
            gate: Gate::default(),
            current: None,
            utterances: 0,
            previous_end: 0,
            sent: 0,
            processed: 0,
            warmed_until: None,
            sequence: 0,
            acknowledged: 0,
            waiting: VecDeque::new(),
            closing: false,
            eof_sent: false,
            eof_seen: false,
            opened: false,
            opening: Instant::now(),
            audio,
            preview: None,
        });
        self.output.push_back(
            Report::Stream {
                slot: stream.slot,
                generation: stream.generation,
                available: true,
            }
            .into(),
        );
        Ok(stream.open(0))
    }

    pub fn free(&self, index: usize) -> bool {
        index < MAX_STREAMS && self.tracks[index].is_none() && self.resetting[index].is_none()
    }

    pub fn anchor(&mut self, stream: Stream, packet_ms: i64, utc_offset_ms: i64) -> Result<()> {
        let track = self.track(stream)?;
        track.timeline = Timeline {
            origin_ms: packet_ms - (track.buffer.end / MS) as i64,
            utc_offset_ms,
        };
        Ok(())
    }

    pub fn append(&mut self, stream: Stream, samples: &[i16], eof: bool) -> Result<()> {
        let track = self.track(stream)?;
        ensure!(!track.closing && samples.len() <= RATE, "bad input batch");
        track.buffer.append(samples);
        track.closing = eof;
        ensure!(
            track.buffer.first() <= track.processed
                && track
                    .current
                    .as_ref()
                    .is_none_or(|turn| (if track.streaming {
                        turn.base
                    } else {
                        turn.start
                    }) >= track.buffer.first()),
            "ring overrun"
        );
        Ok(())
    }

    fn track(&mut self, stream: Stream) -> Result<&mut Track> {
        self.tracks
            .get_mut(stream.slot as usize)
            .and_then(Option::as_mut)
            .filter(|track| track.stream == stream)
            .ok_or_else(|| anyhow::anyhow!("stale stream"))
    }

    pub fn remove(&mut self, stream: Stream) -> Vec<u8> {
        let index = stream.slot as usize;
        if let Some(t) = self.tracks[index].take() {
            if let Some(turn) = t.current {
                self.output
                    .push_back(Report::Discard { key: turn.key }.into());
            }
            self.finals.retain(|job| job.key.slot != stream.slot);
            if let Some(pending) = &mut self.running
                && pending.request.stream == stream
            {
                pending.cancelled = true;
            }
            self.output.push_back(
                Report::Stream {
                    slot: stream.slot,
                    generation: stream.generation,
                    available: false,
                }
                .into(),
            );
        }
        self.resetting[index] = Some((stream, Instant::now()));
        stream.reset()
    }

    pub fn ready_to_close(&self, stream: Stream) -> bool {
        self.tracks[stream.slot as usize]
            .as_ref()
            .is_some_and(|track| track.eof_seen)
            && !self.finals.iter().any(|job| job.key.slot == stream.slot)
            && self
                .running
                .as_ref()
                .is_none_or(|p| p.request.stream != stream)
    }

    pub fn tick(&mut self, send: &mut impl FnMut(Vec<u8>) -> Result<()>) -> Result<()> {
        ensure!(
            self.resetting
                .iter()
                .flatten()
                .all(|(_, time)| time.elapsed() < Duration::from_secs(2)),
            "reset stalled"
        );
        for track in self.tracks.iter_mut().flatten() {
            ensure!(
                track.opened || track.opening.elapsed() < Duration::from_secs(2),
                "stream open stalled"
            );
            ensure!(
                track
                    .waiting
                    .front()
                    .is_none_or(|(_, time)| time.elapsed() < Duration::from_secs(2)),
                "VAD stalled"
            );
            while let Some(data) = track.next_vad()? {
                send(data)?;
            }
        }
        if let Some(pending) = &self.running {
            ensure!(
                pending.since.elapsed() < Duration::from_secs(5),
                "decoder stalled"
            );
            return Ok(());
        }
        let Some(job) = self.next_job() else {
            return Ok(());
        };
        self.next_request += 1;
        let t = self.tracks[job.key.slot as usize].as_mut().unwrap();
        let request = Request {
            stream: t.stream,
            id: self.next_request,
            utterance: job.key.utterance,
            base: job.base,
            final_turn: job.final_turn,
            language: t.lang,
        };
        let frame = request.decode(&job.prompt, &job.pcm)?;
        // RNNT consumes only the suffix, including after a cancelled partial. A drain can add no samples.
        let mut samples = job.pcm.len();
        if t.streaming {
            let prior = t
                .submitted
                .take()
                .filter(|(id, _)| *id == request.utterance);
            t.submitted = (!job.final_turn).then_some((request.utterance, samples));
            if let Some((_, prefix)) = prior {
                ensure!(samples >= prefix, "streaming window moved backwards");
                samples -= prefix;
            }
        }
        self.running = Some(Pending {
            request,
            job,
            samples,
            since: Instant::now(),
            cancelled: false,
        });
        send(frame)
    }

    fn next_job(&mut self) -> Option<Job> {
        while let Some(job) = self.finals.pop_front() {
            if job.queued.elapsed() <= Duration::from_secs(30) {
                return Some(job);
            }
            self.lost(&job);
        }
        for _ in 0..MAX_STREAMS {
            let index = self.rotation;
            self.rotation = (index + 1) % MAX_STREAMS;
            if let Some(t) = self.tracks[index].as_mut()
                && let Some(job) = t.preview.take()
            {
                return Some(job);
            }
        }
        None
    }

    fn lost(&mut self, job: &Job) {
        self.output
            .push_back(Report::Discard { key: job.key }.into());
        self.output.push_back(
            Report::Gap {
                slot: job.key.slot,
                duration_ms: Some((job.end - job.start) / MS),
            }
            .into(),
        );
    }

    fn retry(&mut self, mut pending: Pending) {
        if pending.cancelled || !pending.job.final_turn {
            return;
        }
        if pending.job.retry {
            self.lost(&pending.job);
        } else {
            pending.job.retry = true;
            self.finals.push_front(pending.job);
        }
    }

    pub fn restart(&mut self) -> Vec<Vec<u8>> {
        if let Some(pending) = self.running.take() {
            self.retry(pending);
        }
        self.resetting.fill(None);
        self.output.push_back(Report::Restart.into());
        let mut opens = Vec::new();
        for t in self.tracks.iter_mut().flatten() {
            t.opened = false;
            t.opening = Instant::now();
            t.waiting.clear();
            // Rebuild Silero's rolling state on the same 512-sample grid. Finalized
            // boundaries up to the old watermark must never become new utterances.
            let base = t
                .processed
                .saturating_sub(64 * 512)
                .max(t.buffer.first().next_multiple_of(512));
            if !t.eof_seen && base < t.processed {
                t.warmed_until = Some(t.warmed_until.unwrap_or(t.processed));
                t.sent = base;
                t.processed = base;
            } else {
                t.sent = t.processed;
            }
            t.eof_sent = t.eof_seen;
            t.sequence = 0;
            t.acknowledged = 0;
            t.preview = None;
            t.submitted = None;
            opens.push(t.stream.open(t.sent));
        }
        opens
    }

    pub fn handle(&mut self, message: Message, now_ms: i64) -> Result<Option<Vec<u8>>> {
        match message {
            Message::Opened(stream) => {
                if self.resetting[stream.slot as usize].is_none() {
                    self.track(stream)?.opened = true;
                }
            }
            Message::Reset(stream) => {
                let reset = &mut self.resetting[stream.slot as usize];
                ensure!(reset.is_some_and(|(s, _)| s == stream), "unexpected reset");
                *reset = None;
            }
            Message::Vad {
                stream,
                sequence,
                processed,
                mut spans,
            } => {
                let index = stream.slot as usize;
                if self.resetting[index].is_some_and(|(s, _)| s == stream) {
                    return Ok(None);
                }
                let speaking = self
                    .tracks
                    .iter()
                    .flatten()
                    .filter(|t| t.current.is_some())
                    .count()
                    .max(1);
                let Some(t) = self.tracks[index].as_mut() else {
                    bail!("orphan VAD")
                };
                let (through, _) = t
                    .waiting
                    .pop_front()
                    .ok_or_else(|| anyhow::anyhow!("orphan sequence"))?;
                ensure!(
                    t.stream == stream
                        && t.acknowledged == sequence
                        && processed >= t.processed
                        && processed <= through
                        && through - processed < 512
                        && spans.first().is_none_or(|s| s.0 >= t.processed),
                    "invalid VAD timeline"
                );
                t.acknowledged += 1;
                t.processed = processed;
                t.eof_seen = t.eof_sent && t.waiting.is_empty();
                ensure!(!t.eof_seen || through == processed, "missing VAD tail");
                if let Some(watermark) = t.warmed_until {
                    if processed < watermark {
                        return Ok(None);
                    }
                    spans.retain(|&(_, end)| end > watermark);
                    if let Some(first) = spans.first_mut() {
                        first.0 = first.0.max(watermark);
                    }
                    t.warmed_until = None;
                }
                let mut cancel = None;
                for event in t.gate.advance(&spans, processed, t.eof_seen) {
                    if !matches!(event, Boundary::Begin(_))
                        && let Some(p) = &mut self.running
                        && p.request.stream == stream
                        && !p.job.final_turn
                        && !p.cancelled
                    {
                        p.cancelled = true;
                        cancel = Some(p.request.cancel());
                    }
                    if let Some(job) = t.boundary(event, &mut self.output)? {
                        if self
                            .finals
                            .iter()
                            .filter(|j| j.key.slot == stream.slot)
                            .count()
                            >= 2
                        {
                            self.output.push_back(
                                Report::Gap {
                                    slot: stream.slot,
                                    duration_ms: Some((job.end - job.start) / MS),
                                }
                                .into(),
                            );
                            self.output
                                .push_back(Report::Discard { key: job.key }.into());
                        } else {
                            self.finals.push_back(job);
                        }
                    }
                }
                if self.finals.len() < 3 && t.buffer.end.saturating_sub(t.processed) < RATE as u64 {
                    t.prepare_preview(self.cost_ms, speaking)?;
                }
                return Ok(cancel);
            }
            Message::Result {
                request,
                no_speech,
                text,
                words,
            } => {
                ensure!(
                    self.running.as_ref().is_some_and(|p| p.request == request),
                    "request mismatch"
                );
                let pending = self.running.take().unwrap();
                if pending.cancelled {
                    return Ok(None);
                }
                let elapsed = pending.since.elapsed().as_secs_f64() * 1000.;
                let delay = pending.since.duration_since(pending.job.queued);
                if !pending.job.final_turn {
                    self.cost_ms = if self.cost_ms == 0. {
                        elapsed
                    } else {
                        0.7 * self.cost_ms + 0.3 * elapsed
                    };
                }
                self.output.push_back(
                    Report::Timing {
                        slot: request.stream.slot,
                        queue_ms: delay.as_millis() as u32,
                        decode_ms: elapsed.round() as u32,
                        samples: pending.samples,
                        depth: self.finals.len(),
                    }
                    .into(),
                );
                if let Some(report) =
                    self.track(request.stream)?
                        .result(pending.job, text, words, no_speech, now_ms)
                {
                    self.output.push_back(report.into());
                }
            }
            Message::Cancelled(request) => {
                ensure!(
                    self.running
                        .as_ref()
                        .is_some_and(|p| p.request == request && p.cancelled),
                    "unexpected cancellation"
                );
                self.running = None;
            }
            Message::Error { id } => {
                ensure!(
                    self.running.as_ref().is_some_and(|p| p.request.id == id),
                    "native worker error"
                );
                let p = self.running.take().unwrap();
                self.retry(p);
            }
            Message::Pong => {}
            Message::Ready { .. } => bail!("unexpected worker reload"),
        }
        Ok(None)
    }
}
