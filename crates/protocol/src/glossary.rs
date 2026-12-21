use crate::Language;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fmt};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Glossary {
    pub enabled: bool,
    pub en: Vec<String>,
    pub pt: Vec<String>,
}

impl fmt::Debug for Glossary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Glossary")
            .field("enabled", &self.enabled)
            .field("en_count", &self.en.len())
            .field("pt_count", &self.pt.len())
            .finish()
    }
}

impl Glossary {
    pub fn is_empty(&self) -> bool {
        self.en.is_empty() && self.pt.is_empty()
    }

    pub fn normalize(&mut self) -> Result<()> {
        for entries in [&mut self.en, &mut self.pt] {
            let mut unique = HashSet::new();
            let mut bytes = 0;
            for original in std::mem::take(entries) {
                let term: String = original.trim().nfc().collect();
                if term.is_empty() {
                    continue;
                }
                ensure!(
                    term.len() <= 200
                        && term.chars().count() <= 80
                        && term.chars().any(char::is_alphanumeric)
                        && !term.chars().any(|c| c.is_control() || matches!(c,
                            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                        )),
                    "invalid glossary phrase"
                );
                if unique.insert(term.to_lowercase()) {
                    bytes += term.len();
                    ensure!(entries.len() < 100 && bytes <= 8192, "glossary too large");
                    entries.push(term);
                }
            }
        }
        ensure!(
            !self.enabled || !self.is_empty(),
            "enabled glossary is empty"
        );
        Ok(())
    }

    pub fn terms(&self, language: Language) -> &[String] {
        match language {
            Language::En => &self.en,
            Language::Pt => &self.pt,
        }
    }

    // A whole-phrase prefix and a conservative UTF-8 bound keep the prompt within Whisper's token budget.
    pub fn whisper_terms(&self, language: Language) -> &[String] {
        let terms = self.terms(language);
        let mut bytes = 0;
        for (i, term) in terms.iter().enumerate() {
            bytes += term.len() + if i == 0 { 0 } else { 2 };
            if bytes > 200 {
                return &terms[..i];
            }
        }
        terms
    }

    pub fn active(&self, languages: impl IntoIterator<Item = Language>) -> Self {
        let mut selected = Self::default();
        if self.enabled {
            for language in languages {
                match language {
                    Language::En if selected.en.is_empty() => selected.en.clone_from(&self.en),
                    Language::Pt if selected.pt.is_empty() => selected.pt.clone_from(&self.pt),
                    _ => {}
                }
            }
            selected.enabled = !selected.is_empty();
        }
        selected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_language_scoped_deduplicated_and_never_in_debug_logs() -> Result<()> {
        let mut g = Glossary {
            en: vec!["  C++ ".into(), " .NET".into(), "c++".into(), "".into()],
            pt: vec!["São Paulo".into(), "SA\u{0303}O PAULO".into()],
            enabled: false,
        };
        g.normalize()?;
        assert_eq!(g.en, ["C++", ".NET"]);
        assert_eq!(g.pt, ["São Paulo"]);
        assert!(g.active([Language::Pt]).is_empty());
        g.enabled = true;
        let active = g.active([Language::Pt, Language::Pt]);
        assert!(active.enabled && active.en.is_empty());
        assert_eq!(active.pt, g.pt);
        assert!(!format!("{g:?}").contains("Paulo"));
        Ok(())
    }

    #[test]
    fn bounded_phrases_never_split_a_whisper_term() {
        let mut g = Glossary::default();
        for phrases in [
            vec!["oops\nhere".into()],
            vec!["a\u{202e}b".into()],
            vec!["...".into()],
            vec!["z".repeat(81)],
            vec!["語".repeat(67)],
            (0..101).map(|i| i.to_string()).collect(),
            (0..80).map(|i| format!("{i}{}", "á".repeat(70))).collect(),
        ] {
            g.en = phrases;
            assert!(g.normalize().is_err());
        }
        g.en = vec!["á".repeat(60), "b".repeat(78), "c".into()];
        g.normalize().unwrap();
        assert_eq!(g.whisper_terms(Language::En).len(), 2);
        assert_eq!(g.whisper_terms(Language::En).join(", ").len(), 200);
    }
}
