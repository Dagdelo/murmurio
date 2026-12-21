use super::*;
use crate::speech::Span;
use serde_json::{Value, json};

fn reference() -> Value {
    serde_json::from_str(include_str!("../../../../reference/host/v1.json")).unwrap()
}

#[test]
fn replay_pinned_speech_host_vectors() -> Result<()> {
    let fixture = reference();
    assert_eq!(fixture["version"], 1);
    let mut gate = Gate::default();
    for case in fixture["gate"].as_array().unwrap() {
        let spans: Vec<(u64, u64)> = serde_json::from_value(case["spans"].clone())?;
        let events = gate.advance(
            &spans,
            case["processed"].as_u64().unwrap(),
            case["eof"].as_bool().unwrap(),
        );
        let events = events
            .into_iter()
            .map(|event| match event {
                Boundary::Begin(start) => json!(["begin", start]),
                Boundary::End(span) => json!(["end", span.start, span.end]),
                Boundary::Discard => json!(["discard"]),
            })
            .collect::<Vec<_>>();
        assert_eq!(json!(events), case["events"]);
        assert_eq!(json!(gate.last_speech()), case["last_speech"]);
    }
    let mut agreement = Agreement::default();
    for case in fixture["agreement"].as_array().unwrap() {
        if let Some(slide) = case["slide_ms"].as_u64() {
            agreement.slide(slide);
        }
        let words: Vec<(String, u64, u64)> = serde_json::from_value(case["words"].clone())?;
        let (text, stable) = agreement.update(
            words
                .into_iter()
                .map(|(text, start_ms, end_ms)| Word {
                    text,
                    start_ms,
                    end_ms,
                    probability: 0.8,
                })
                .collect(),
        );
        assert_eq!(text, case["text"]);
        assert_eq!(json!(stable), case["stable"]);
        assert_eq!(agreement.prompt(), case["prompt"]);
        assert_eq!(
            agreement.window_start(0),
            case["window_ms"].as_u64().unwrap() * MS
        );
    }
    for case in fixture["guard"].as_array().unwrap() {
        let rejected = !case["vad"].as_bool().unwrap()
            || reject(
                case["text"].as_str().unwrap(),
                case["no_speech"].as_f64().unwrap() as f32,
            );
        assert_eq!(rejected, case["verdict"] != "ok");
    }
    for case in fixture["timing"].as_array().unwrap() {
        let gap = preview_gap(
            case["first"].as_bool().unwrap(),
            case["cost_ms"].as_f64().unwrap(),
            case["speaking"].as_u64().unwrap() as usize,
        );
        assert_eq!(gap, case["gap_ms"]);
    }
    Ok(())
}

fn opened(host: &mut Host, slot: u8) -> Result<Stream> {
    let stream = Stream {
        slot,
        generation: 1,
    };
    host.open(stream, Language::En, 0, true)?;
    host.handle(Message::Opened(stream), 0)?;
    Ok(stream)
}

fn job(slot: u8, id: u64, final_turn: bool) -> Job {
    Job {
        timeline: Timeline::default(),
        key: TurnKey {
            slot,
            generation: 1,
            utterance: id,
        },
        start: 0,
        end: 3200,
        base: 0,
        pcm: vec![0; 3200],
        prompt: String::new(),
        final_turn,
        queued: Instant::now(),
        revision: 1,
        first_ms: None,
        retry: false,
    }
}

#[test]
fn clock_corrections_do_not_split_a_clip_and_its_final() -> Result<()> {
    let mut host = Host::default();
    let stream = opened(&mut host, 0)?;
    host.anchor(stream, 500_000, 0)?;
    host.append(stream, &vec![0; 6400], false)?;
    let t = host.tracks[0].as_mut().unwrap();
    t.boundary(Boundary::Begin(0), &mut host.output)?;
    host.anchor(stream, 500_400, -120_000)?;
    let t = host.tracks[0].as_mut().unwrap();
    let turn = t
        .boundary(
            Boundary::End(Span {
                start: 0,
                end: 6400,
            }),
            &mut host.output,
        )?
        .unwrap();
    assert_eq!(turn.timeline.wall(6400), 500_400);
    t.boundary(Boundary::Begin(6400), &mut host.output)?;
    assert_eq!(t.current.as_ref().unwrap().timeline.wall(6400), 380_400);
    assert!(matches!(
        host.output.back().unwrap().report,
        Report::Clip {
            end_ms: 500_400,
            ..
        }
    ));
    Ok(())
}

fn answer(request: Request) -> Message {
    Message::Result {
        request,
        no_speech: 0.01,
        text: "example".into(),
        words: vec![Word {
            text: "example".into(),
            start_ms: 0,
            end_ms: 100,
            probability: 0.8,
        }],
    }
}

#[test]
fn streaming_uses_one_origin_and_a_single_final_even_when_the_last_push_has_no_suffix() -> Result<()>
{
    let mut host = Host::for_model(Model::Nemotron, &Glossary::default());
    let stream = opened(&mut host, 0)?;
    let start = 400 * MS;
    let end = start + 7800 * MS;
    let base = start - 200 * MS;
    let mut through = start;
    for (voiced, processed, text) in [
        (start + 100 * MS, start + 100 * MS, ""),
        (start + 400 * MS, start + 400 * MS, "Hoje"),
        (end, end + 250 * MS, "Hoje é segunda"),
    ] {
        let track = host.tracks[0].as_mut().unwrap();
        track
            .buffer
            .append(&vec![9; (processed - track.buffer.end) as usize]);
        track.sent = processed;
        track.processed = processed;
        for boundary in track.gate.advance(&[(through, voiced)], processed, false) {
            track.boundary(boundary, &mut host.output)?;
        }
        through = voiced;
        track.prepare_preview(0., 1)?;
        host.tick(&mut |_| Ok(()))?;
        if text.is_empty() {
            assert!(host.running.is_none());
            continue;
        }
        let p = host.running.as_ref().unwrap();
        assert_eq!(p.request.base, base);
        assert!(p.job.prompt.is_empty());
        assert_eq!(p.job.pcm.len() as u64, processed.min(end + 200 * MS) - base);
        assert_eq!(
            p.samples,
            if voiced == end {
                7600 * MS as usize
            } else {
                600 * MS as usize
            }
        );
        let request = p.request;
        host.handle(
            Message::Result {
                request,
                text: text.into(),
                words: vec![],
                no_speech: 0.0,
            },
            (processed / MS) as i64,
        )?;
        assert!(
            matches!(&host.output.back().unwrap().report, Report::Preview { text: value, .. } if value == text)
        );
    }
    let track = host.tracks[0].as_mut().unwrap();
    let terminal = track
        .boundary(Boundary::End(Span { start, end }), &mut host.output)?
        .unwrap();
    host.finals.push_back(terminal);
    host.tick(&mut |_| Ok(()))?;
    let p = host.running.as_ref().unwrap();
    assert_eq!(p.request.stream, stream);
    assert_eq!(p.request.base, base);
    assert!(p.request.final_turn);
    assert_eq!(p.samples, 0);
    let request = p.request;
    host.handle(
        Message::Result {
            request,
            text: "Hoje é segunda.".into(),
            words: vec![],
            no_speech: 0.0,
        },
        8600,
    )?;
    assert!(
        matches!(&host.output.back().unwrap().report, Report::Final{ words, text, first_text_ms:Some(400), first_final_ms:Some(400), .. } if words.is_empty() && text == "Hoje é segunda.")
    );
    assert!(host.running.is_none() && host.finals.is_empty());
    Ok(())
}

#[test]
fn only_whisper_uses_initial_prompts_and_only_in_the_selected_language() -> Result<()> {
    let glossary = Glossary {
        enabled: true,
        en: vec!["MurmurIO".into(), "C++".into()],
        pt: vec!["São Paulo".into()],
    };
    for model in [Model::Turbo, Model::Small, Model::Nemotron] {
        let mut host = Host::for_model(model, &glossary);
        opened(&mut host, 0)?;
        host.open(
            Stream {
                slot: 1,
                generation: 1,
            },
            Language::Pt,
            0,
            false,
        )?;
        for (index, expected) in ["MurmurIO, C++", "São Paulo"].into_iter().enumerate() {
            let t = host.tracks[index].as_mut().unwrap();
            t.buffer.append(&[0; 8000]);
            t.boundary(Boundary::Begin(0), &mut host.output)?;
            let job = t
                .boundary(
                    Boundary::End(Span {
                        start: 0,
                        end: 8000,
                    }),
                    &mut host.output,
                )?
                .unwrap();
            assert_eq!(
                job.prompt,
                if model == Model::Nemotron {
                    ""
                } else {
                    expected
                }
            );
        }
    }
    assert_eq!(preview_prompt("", "last words".into()), "last words");
    assert_eq!(
        preview_prompt("C++", "algum código".into()),
        "C++ algum código"
    );
    let terms = "á".repeat(98);
    assert_eq!(
        preview_prompt(&terms, "longer abc".into()),
        format!("{terms} abc")
    );
    assert_eq!(preview_prompt(&terms, "éé".into()), terms);
    Ok(())
}

#[test]
fn restarting_a_streaming_worker_replays_the_whole_unfinished_prefix() -> Result<()> {
    let mut host = Host::for_model(Model::Nemotron, &Glossary::default());
    let stream = opened(&mut host, 0)?;
    host.tracks[0].as_mut().unwrap().preview = Some(job(0, 1, false));
    host.tick(&mut |_| Ok(()))?;
    let old = host.running.as_ref().unwrap().request;
    host.restart();
    host.handle(Message::Opened(stream), 0)?;
    host.finals.push_back(job(0, 1, true));
    host.tick(&mut |_| Ok(()))?;
    assert_eq!(host.running.as_ref().unwrap().samples, 3200);
    assert!(host.handle(answer(old), 1000).is_err());
    Ok(())
}

#[test]
fn adjacent_forced_turns_do_not_decode_each_others_samples() -> Result<()> {
    let mut host = Host::default();
    opened(&mut host, 0)?;
    let track = host.tracks[0].as_mut().unwrap();
    let cut = crate::speech::MAX_SPEECH;
    track.buffer.append(&vec![1; cut as usize]);
    track.buffer.append(&[2; 8000]);
    track.boundary(Boundary::Begin(0), &mut host.output)?;
    let first = track
        .boundary(Boundary::End(Span { start: 0, end: cut }), &mut host.output)?
        .unwrap();
    track.boundary(Boundary::Begin(cut), &mut host.output)?;
    let second = track
        .boundary(
            Boundary::End(Span {
                start: cut,
                end: cut + 8000,
            }),
            &mut host.output,
        )?
        .unwrap();
    assert_eq!(first.pcm.len(), cut as usize);
    assert!(first.pcm.iter().all(|s| *s == 1));
    assert_eq!(second.base, cut);
    assert!(second.pcm.iter().all(|s| *s == 2));
    Ok(())
}

#[test]
fn replay_pinned_scheduler_order_and_cancellation() -> Result<()> {
    let mut host = Host::default();
    let streams = [opened(&mut host, 0)?, opened(&mut host, 1)?];
    for case in reference()["scheduler"].as_array().unwrap() {
        let slot = usize::from(case["source"] == "app");
        let id = case["id"].as_u64();
        let mut removed = Vec::new();
        let result = match case["op"].as_str().unwrap() {
            "enqueue" => {
                let job = job(slot as u8, id.unwrap(), case["kind"] == "final");
                if job.final_turn {
                    host.finals.push_back(job);
                    None
                } else {
                    host.tracks[slot]
                        .as_mut()
                        .unwrap()
                        .preview
                        .replace(job)
                        .map(|j| j.key.utterance)
                }
            }
            "next" => {
                let prior = host.running.is_some();
                host.tick(&mut |_| Ok(()))?;
                host.running
                    .as_ref()
                    .filter(|_| !prior)
                    .map(|p| p.job.key.utterance)
            }
            "complete" => {
                if let Some(p) = &host.running
                    && Some(p.job.key.utterance) == id
                {
                    let message = if p.cancelled {
                        Message::Cancelled(p.request)
                    } else {
                        answer(p.request)
                    };
                    host.handle(message, 1)?;
                    id
                } else {
                    None
                }
            }
            "cancel" => {
                removed.extend(
                    host.finals
                        .iter()
                        .filter(|j| j.key.slot as usize == slot)
                        .map(|j| j.key.utterance),
                );
                host.remove(streams[slot]);
                host.running
                    .as_ref()
                    .filter(|p| p.cancelled)
                    .map(|p| p.job.key.utterance)
            }
            _ => panic!("unknown fixture action"),
        };
        let depth = host.finals.len()
            + host
                .tracks
                .iter()
                .flatten()
                .filter(|t| t.preview.is_some())
                .count()
            + usize::from(host.running.is_some());
        assert_eq!(json!(removed), case["queued"]);
        assert_eq!(json!(result), case["result"]);
        assert_eq!(json!(depth), case["depth"]);
        assert_eq!(
            json!(host.running.as_ref().map(|p| p.job.key.utterance)),
            case["running"]
        );
    }
    Ok(())
}

#[test]
fn losing_a_shared_decoder_preserves_only_the_authorized_turn() -> Result<()> {
    let mut host = Host::default();
    let mic = opened(&mut host, 0)?;
    let app = opened(&mut host, 1)?;
    host.finals.push_back(job(1, 23, true));
    host.finals.push_back(job(0, 24, true));
    host.tick(&mut |_| Ok(()))?;
    let old = host.running.as_ref().unwrap().request;
    host.remove(mic);
    let reopen = host.restart();
    assert_eq!(reopen, vec![app.open(0)]);
    host.handle(Message::Opened(app), 0)?;
    host.tick(&mut |_| Ok(()))?;
    let retry = host.running.as_ref().unwrap().request;
    assert_ne!(old.id, retry.id);
    assert_eq!((old.utterance, old.stream), (retry.utterance, retry.stream));
    assert!(host.handle(answer(old), 450).is_err());
    host.handle(answer(retry), 500)?;
    assert!(host.finals.is_empty());
    let settled: Vec<_> = host
        .output
        .iter()
        .filter_map(|o| {
            if let Report::Final { key, .. } = o.report {
                Some(key)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        settled,
        [TurnKey {
            slot: 1,
            generation: 1,
            utterance: 23
        }]
    );
    Ok(())
}

#[test]
fn eof_drains_vad_before_flushing_and_start_has_a_deadline() -> Result<()> {
    let mut host = Host::default();
    let s = opened(&mut host, 0)?;
    host.append(s, &vec![0; 3201], true)?;
    host.tick(&mut |_| Ok(()))?;
    assert!(!host.ready_to_close(s));
    for (sequence, processed) in [(0, 1536), (1, 3072), (2, 3201)] {
        let start = if sequence == 2 { 3072 } else { sequence * 1536 };
        host.handle(
            Message::Vad {
                stream: s,
                sequence,
                processed,
                spans: vec![(start, processed)],
            },
            200,
        )?;
    }
    assert_eq!(host.finals.len(), 1);
    assert_eq!(host.output.back().unwrap().pcm.len(), 3201);
    let mut waiting = Host::default();
    waiting.open(s, Language::Pt, 0, false)?;
    waiting.tracks[0].as_mut().unwrap().opening -= Duration::from_secs(3);
    assert!(waiting.tick(&mut |_| Ok(())).is_err());
    Ok(())
}
