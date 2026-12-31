//! Transcript assembly from tinyasr events.

use tinyasr::{Event, Word};

#[derive(Clone, Debug, PartialEq)]
pub struct Fragment {
    pub text: String,
    pub join: bool,
    pub start: f32,
    pub end: f32,
}

impl From<Word> for Fragment {
    fn from(word: Word) -> Self {
        Self {
            text: word.text,
            join: word.join,
            start: word.start,
            end: word.end,
        }
    }
}

fn render(parts: &[Fragment]) -> String {
    let mut out = String::new();
    for (index, fragment) in parts.iter().enumerate() {
        if index > 0 && !fragment.join {
            out.push(' ');
        }
        out.push_str(&fragment.text);
    }
    out
}

/// Text ready for the overlay and for live insertion.
///
/// `partial` already includes its leading separator when one is needed, so the UI can
/// concatenate `committed` and `partial` without knowing about word joining.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub committed: String,
    pub partial: String,
}

impl Rendered {
    #[must_use]
    pub fn full(&self) -> String {
        let mut full = String::with_capacity(self.committed.len() + self.partial.len());
        full.push_str(&self.committed);
        full.push_str(&self.partial);
        full
    }
}

#[derive(Clone, Debug, Default)]
pub struct Transcript {
    committed: Vec<Fragment>,
    partial: Vec<Fragment>,
}

impl Transcript {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Commit(words) => {
                self.committed.extend(words.into_iter().map(Fragment::from));
            }
            Event::Partial { open, tail } => {
                self.partial = open.into_iter().chain(tail).map(Fragment::from).collect();
            }
            Event::Replace(words) => {
                self.committed = words.into_iter().map(Fragment::from).collect();
            }
            Event::Eou { .. } => {}
        }
    }

    #[must_use]
    pub fn render(&self) -> Rendered {
        let committed = render(&self.committed);
        let mut partial = String::new();
        if let Some(first) = self.partial.first() {
            if !self.committed.is_empty() && !first.join {
                partial.push(' ');
            }
            partial.push_str(&render(&self.partial));
        }
        Rendered { committed, partial }
    }

    /// The streaming pass is over: only final words remain.
    pub fn finish(&mut self) {
        self.partial.clear();
    }

    /// Words in spoken order: committed text followed by the current draft.
    pub fn fragments(&self) -> impl Iterator<Item = &Fragment> {
        self.committed.iter().chain(&self.partial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, join: bool) -> Word {
        Word {
            text: text.to_owned(),
            start: 0.0,
            end: 0.0,
            join,
        }
    }

    #[test]
    fn renders_committed_and_draft_text() {
        let mut transcript = Transcript::default();
        transcript.apply(Event::Commit(vec![
            word("Привет,", false),
            word("мир", false),
        ]));
        transcript.apply(Event::Partial {
            open: vec![word("как", false)],
            tail: vec![word("дела", false)],
        });

        let rendered = transcript.render();
        assert_eq!(rendered.committed, "Привет, мир");
        assert_eq!(rendered.partial, " как дела");
        assert_eq!(rendered.full(), "Привет, мир как дела");
    }

    #[test]
    fn partial_replaces_the_previous_draft() {
        let mut transcript = Transcript::default();
        transcript.apply(Event::Partial {
            open: Vec::new(),
            tail: vec![word("привет", false), word("как", false)],
        });
        transcript.apply(Event::Partial {
            open: Vec::new(),
            tail: vec![
                word("привет,", false),
                word("как", false),
                word("дела", false),
            ],
        });

        assert_eq!(transcript.render().full(), "привет, как дела");
    }

    #[test]
    fn committed_words_no_longer_depend_on_the_draft() {
        let mut transcript = Transcript::default();
        transcript.apply(Event::Partial {
            open: Vec::new(),
            tail: vec![word("привет", false)],
        });
        transcript.apply(Event::Commit(vec![word("Привет.", false)]));
        transcript.apply(Event::Partial {
            open: Vec::new(),
            tail: Vec::new(),
        });

        assert_eq!(transcript.render().full(), "Привет.");
    }

    #[test]
    fn join_flag_avoids_a_space() {
        let mut transcript = Transcript::default();
        transcript.apply(Event::Commit(vec![
            word("こんにちは", false),
            word("世界", true),
        ]));
        assert_eq!(transcript.render().committed, "こんにちは世界");
    }

    #[test]
    fn replace_resets_committed_words() {
        let mut transcript = Transcript::default();
        transcript.apply(Event::Commit(vec![word("старый", false)]));
        transcript.apply(Event::Replace(vec![
            word("новый", false),
            word("текст", false),
        ]));

        assert_eq!(transcript.render().committed, "новый текст");
    }

    #[test]
    fn finish_drops_uncommitted_words() {
        let mut transcript = Transcript::default();
        transcript.apply(Event::Commit(vec![word("Готово.", false)]));
        transcript.apply(Event::Partial {
            open: Vec::new(),
            tail: vec![word("черновик", false)],
        });
        transcript.finish();

        assert_eq!(transcript.render().full(), "Готово.");
    }
}
