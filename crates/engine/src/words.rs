//! Joins whisper tokens into words. Tokens split words, and even UTF-8 characters, so bytes are joined first.

pub struct Token<'a> {
    pub bytes: &'a [u8],
    pub p: f32,
    /// Centiseconds from the start of the audio.
    pub start: i64,
    pub end: i64,
}

#[derive(Debug, PartialEq)]
pub struct Word {
    pub text: String,
    /// Mean probability of the word's tokens, leaving out punctuation.
    pub p: f32,
    pub start: i64,
    pub end: i64,
}

/// A longer "word" is a token loop, not speech.
const MAX_CHARS: usize = 64;

/// A token that starts with a space starts a new word.
pub fn join<'a>(tokens: impl IntoIterator<Item = Token<'a>>) -> Vec<Word> {
    let mut words: Vec<Vec<Token>> = Vec::new();
    for t in tokens {
        match words.last_mut() {
            Some(w) if !t.bytes.starts_with(b" ") => w.push(t),
            _ => words.push(vec![t]),
        }
    }
    words.iter().filter_map(|w| word(w)).collect()
}

fn word(tokens: &[Token]) -> Option<Word> {
    let bytes: Vec<u8> = tokens.iter().flat_map(|t| t.bytes).copied().collect();
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_CHARS {
        return None;
    }
    // A piece of a split character isn't valid UTF-8 and counts as part of the word.
    let punctuation = |t: &&Token| std::str::from_utf8(t.bytes).is_ok_and(|s| !s.chars().any(char::is_alphanumeric));
    let mut ps: Vec<f32> = tokens.iter().filter(|t| !punctuation(t)).map(|t| t.p).collect();
    if ps.is_empty() {
        ps = tokens.iter().map(|t| t.p).collect();
    }
    let start = tokens[0].start;
    Some(Word {
        text,
        p: ps.iter().sum::<f32>() / ps.len() as f32,
        start,
        // whisper.cpp can report an end before the start.
        end: tokens[tokens.len() - 1].end.max(start),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(bytes: &[u8], p: f32, start: i64, end: i64) -> Token<'_> {
        Token { bytes, p, start, end }
    }

    #[test]
    fn joins_pieces_and_ignores_punctuation_confidence() {
        let w = join([t(b" trans", 0.8, 0, 10), t(b"cribe", 0.6, 10, 20), t(b",", 0.1, 20, 21), t(b" me", 0.9, 21, 30)]);
        assert_eq!(w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["transcribe,", "me"]);
        assert!((w[0].p - 0.7).abs() < 1e-6);
        assert_eq!((w[0].start, w[0].end), (0, 21));
    }

    #[test]
    fn joins_a_character_split_across_tokens() {
        let w = join([t(b" n\xc3", 0.9, 0, 5), t(b"\xa3o", 0.7, 5, 9), t("…".as_bytes(), 0.1, 9, 9)]);
        assert_eq!(w[0].text, "não…");
        assert!((w[0].p - 0.8).abs() < 1e-6);
    }

    #[test]
    fn end_is_never_before_start() {
        assert_eq!(join([t(b" hi", 0.9, 50, 40)])[0].end, 50);
    }

    #[test]
    fn drops_token_loops_and_blanks() {
        let long = [b'a'; MAX_CHARS + 1];
        assert!(join([t(&long, 0.9, 0, 1)]).is_empty());
        assert!(join([t(b" ", 0.9, 0, 1)]).is_empty());
    }
}
