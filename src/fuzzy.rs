//! Fuzzy search in threads and the like.

use nucleo_matcher::{
    Config, Matcher, Utf32String,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};

/// What a thread, or the like, is found by.
pub struct Text {
    /// Short texts, such as its name. The letters of a word can be spread out in them.
    names: Utf32String,
    /// Long ones have almost any letters in them, so words must be in there as typed.
    prompts: Utf32String,
}

impl Text {
    pub fn new(names: &str, prompts: &str) -> Self {
        Self {
            names: names.into(),
            prompts: prompts.into(),
        }
    }
}

/// The texts that have every word of `wanted`, by index. The best match comes first, and equally
/// good ones stay in order.
pub fn search(texts: &[Text], wanted: &str) -> Vec<usize> {
    let atom = |word, kind| {
        let (case, accents) = (CaseMatching::Ignore, Normalization::Smart);
        Atom::new(word, case, accents, kind, false)
    };
    let words: Vec<(Atom, Atom)> = wanted
        .split_whitespace()
        .map(|w| (atom(w, AtomKind::Fuzzy), atom(w, AtomKind::Substring)))
        .collect();
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut score = |text: &Text| -> Option<u32> {
        let scores = words.iter().map(|(fuzzy, exact)| {
            let name = fuzzy.score(text.names.slice(..), &mut matcher);
            let prompt = exact.score(text.prompts.slice(..), &mut matcher);
            // As good a match in a name is worth more.
            name.max(prompt.map(|s| s.saturating_sub(1))).map(u32::from)
        });
        scores.sum()
    };
    let scored = texts.iter().enumerate();
    let mut found: Vec<(usize, u32)> = scored.filter_map(|(i, t)| Some((i, score(t)?))).collect();
    found.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    found.into_iter().map(|(i, _)| i).collect()
}
