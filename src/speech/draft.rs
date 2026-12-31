use super::tiny::text;
use tinyasr::Event;
use tinyasr::Word;

/// For the diagnostic two-pass Session, each hypothesis replaces the previous
/// suffix. Only the full-context file pass is persisted or delivered.
#[derive(Default)]
pub(super) struct Draft {
    pub committed: Vec<Word>,
    suffix: Vec<Word>,
}

impl Draft {
    pub fn apply(&mut self, event: Event) -> bool {
        match event {
            Event::Commit(words) => {
                self.committed.extend(words);
                self.suffix.clear();
            }
            Event::Replace(words) => {
                self.committed = words;
                self.suffix.clear();
            }
            Event::Partial { mut open, tail } => {
                open.extend(tail);
                self.suffix = open;
            }
            Event::Eou { .. } => return false,
        }
        true
    }

    pub fn current(&self) -> String {
        let mut result = text(&self.committed);
        if !result.is_empty() && self.suffix.first().is_some_and(|word| !word.join) {
            result.push(' ');
        }
        result.push_str(&text(&self.suffix));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn word(text: &str) -> Word {
        Word {
            text: text.into(),
            join: false,
            start: 0.0,
            end: 0.2,
        }
    }
    #[test]
    fn replace_is_local_to_this_decoder_and_discards_obsolete_tail() {
        let mut a = Draft::default();
        let mut b = Draft::default();
        a.apply(Event::Commit(vec![word("first")]));
        a.apply(Event::Partial {
            open: vec![word("second")],
            tail: vec![word("third")],
        });
        assert_eq!(a.current(), "first second third");
        b.apply(Event::Commit(vec![word("separate")]));
        a.apply(Event::Replace(vec![word("First.")]));
        assert_eq!(a.current(), "First.");
        assert_eq!(b.current(), "separate");
    }
}
