// SPDX-License-Identifier: AGPL-3.0-or-later
//! Port of the Tet-a-tet 1.5.4 speech host rules. Sample positions are absolute within a source.
use crate::sidecar::Word;
use murmurio_protocol::RATE;
use unicode_normalization::UnicodeNormalization;

pub const MS: u64 = RATE as u64 / 1_000;
pub const MAX_SPEECH: u64 = 15_000 * MS;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Boundary {
    Begin(u64),
    End(Span),
    Discard,
}

#[derive(Default)]
pub struct Gate {
    open: Option<Span>,
    voiced: u64,
}

impl Gate {
    pub fn enough_voice(&self) -> bool {
        self.voiced >= 200 * MS
    }

    pub fn last_speech(&self) -> Option<u64> {
        self.open.map(|s| s.end)
    }

    fn begin(&mut self, at: u64, events: &mut Vec<Boundary>) {
        self.open = Some(Span { start: at, end: at });
        self.voiced = 0;
        events.push(Boundary::Begin(at));
    }

    fn finish(&mut self, events: &mut Vec<Boundary>) {
        if let Some(turn) = self.open.take() {
            events.push(if self.enough_voice() {
                Boundary::End(turn)
            } else {
                Boundary::Discard
            });
        }
    }

    pub fn advance(&mut self, spans: &[(u64, u64)], processed: u64, eof: bool) -> Vec<Boundary> {
        let mut events = Vec::new();
        for &(start, end) in spans {
            if self.open.is_some_and(|s| start >= s.end + 300 * MS) {
                self.finish(&mut events);
            }
            if self.open.is_none() {
                self.begin(start, &mut events);
            }
            let turn = self.open.as_mut().unwrap();
            turn.end = end;
            self.voiced += end - start;
            if end - turn.start >= MAX_SPEECH {
                self.finish(&mut events);
                self.begin(end, &mut events);
            }
        }
        if eof || self.open.is_some_and(|s| processed >= s.end + 300 * MS) {
            self.finish(&mut events);
        }
        events
    }
}

fn normalize(word: &str) -> String {
    word.nfd()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

pub fn reject(text: &str, no_speech: f32) -> bool {
    if no_speech > 0.6 || text.trim().is_empty() {
        return true;
    }
    let words: Vec<_> = text
        .split_whitespace()
        .map(normalize)
        .filter(|v| !v.is_empty())
        .collect();
    if words.is_empty() {
        return true;
    }
    let normalized = words.concat();
    let phrases = [
        "legendaspelacomunidadeamaraorg",
        "obrigadoporassistir",
        "inscrevasenocanal",
    ];
    let mut tail = normalized.as_str();
    while let Some(next) = phrases.iter().find_map(|p| tail.strip_prefix(p)) {
        if next.is_empty() {
            return true;
        }
        tail = next;
    }
    for width in 1..=4 {
        let mut consecutive = 0;
        for i in width..words.len() {
            if words[i] == words[i - width] {
                consecutive += 1;
                if consecutive >= 7 * width {
                    return true;
                }
            } else {
                consecutive = 0;
            }
        }
    }
    false
}

#[derive(Default)]
pub struct Agreement {
    stable: Vec<Word>,
    tentative: Vec<Word>,
}

fn same(a: &Word, b: &Word) -> bool {
    normalize(&a.text) == normalize(&b.text)
}

impl Agreement {
    pub fn slide(&mut self, first_ms: u64) {
        let count = self
            .tentative
            .iter()
            .take_while(|w| w.end_ms <= first_ms)
            .count();
        self.stable.extend(self.tentative.drain(..count));
    }

    pub fn window_start(&self, start: u64) -> u64 {
        self.stable
            .last()
            .map_or(start, |w| start.max(w.end_ms * MS))
    }

    pub fn prompt(&self) -> String {
        let text = self
            .stable
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let mut units = 0;
        for (offset, c) in text.char_indices().rev() {
            units += c.len_utf16();
            if units > 200 {
                return text[offset + c.len_utf8()..].to_owned();
            }
        }
        text
    }

    pub fn update(&mut self, mut words: Vec<Word>) -> (String, usize) {
        if let Some(end) = self.stable.last().map(|w| w.end_ms) {
            words.retain(|word| word.start_ms + 120 >= end);
            for n in (1..=5.min(self.stable.len()).min(words.len())).rev() {
                if self.stable[self.stable.len() - n..]
                    .iter()
                    .zip(&words)
                    .all(|(a, b)| same(a, b))
                {
                    words.drain(..n);
                    break;
                }
            }
        }
        let agreed = self
            .tentative
            .iter()
            .zip(&words)
            .take_while(|(a, b)| same(a, b))
            .count();
        self.stable.extend(words.drain(..agreed));
        self.tentative = words;
        let text = self
            .stable
            .iter()
            .chain(&self.tentative)
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        (text, self.stable.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_threshold_short_replies_and_tail() {
        let mut gate = Gate::default();
        assert_eq!(
            gate.advance(&[(0, 3200)], 7999, false),
            [Boundary::Begin(0)]
        );
        assert_eq!(
            gate.advance(&[], 8000, false),
            [Boundary::End(Span {
                start: 0,
                end: 3200
            })]
        );
        assert_eq!(
            gate.advance(&[(9000, 12199)], 12199, true),
            [Boundary::Begin(9000), Boundary::Discard]
        );
        assert_eq!(
            gate.advance(&[(13_000, 17_000)], 17_000, true),
            [
                Boundary::Begin(13_000),
                Boundary::End(Span {
                    start: 13_000,
                    end: 17_000
                })
            ]
        );
    }

    #[test]
    fn continuous_speech_past_32_bit_rollover() {
        let mut gate = Gate::default();
        let start = 1u64 << 32;
        let end = start + 15_000 * MS;
        assert_eq!(
            gate.advance(&[(start, end)], end, false),
            [
                Boundary::Begin(start),
                Boundary::End(Span { start, end }),
                Boundary::Begin(end)
            ]
        );
        assert_eq!(
            gate.advance(&[(end, end + 9000)], end + 9000, true),
            [Boundary::End(Span {
                start: end,
                end: end + 9000
            })]
        );
    }

    #[test]
    fn suppress_only_known_filler_or_runaway_repetitions() {
        assert!(reject(
            "Legendas pela comunidade Amara.org. Obrigado por assistir!",
            0.0
        ));
        assert!(reject(&"one two three ".repeat(8), 0.0));
        assert!(!reject(&"one two three ".repeat(7), 0.0));
        assert!(!reject("Obrigado por assistir ao teste.", 0.6));
        assert!(reject("hi", 0.61));
    }

    #[test]
    fn a_confirmed_accented_word_survives_a_slide_and_overlap() {
        let word = |text: &str, at| Word {
            text: text.into(),
            start_ms: at,
            end_ms: at + 120,
            probability: 0.8,
        };
        let mut a = Agreement::default();
        assert_eq!(a.update(vec![word("voce", 0)]).1, 0);
        assert_eq!(
            a.update(vec![word("Você", 0), word("fala", 150)]),
            ("Você fala".into(), 1)
        );
        assert_eq!(
            a.update(vec![word("você!", 0), word("Fala", 150), word("bem", 300)]),
            ("Você Fala bem".into(), 2)
        );
        a.slide(420);
        assert_eq!(a.prompt(), "Você Fala bem");
    }
}
