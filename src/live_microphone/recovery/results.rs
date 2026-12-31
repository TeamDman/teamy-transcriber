use super::StreamState;
use crate::phone_runtime::PhoneChunk;
use crate::workflow::WindowWords;
use eyre::Result;
use eyre::ensure;
use std::sync::Arc;

/// Per-stream ownership, independent of files and of each other's failure.
/// Error strings stay in-process. IPC status contains fixed descriptions.
#[derive(Clone, Default)]
pub(crate) struct Results {
    pub(crate) words: Option<Arc<WindowWords>>,
    pub(crate) phones: Option<Arc<Vec<PhoneChunk>>>,
    pub(crate) word_error: Option<String>,
    pub(crate) phone_error: Option<String>,
}

impl Results {
    pub(crate) fn set_words(&mut self, result: Result<WindowWords>, samples: usize) {
        match result.and_then(|w| {
            w.validate(samples)?;
            Ok(w)
        }) {
            Ok(words) => {
                self.words = Some(Arc::new(words));
                self.word_error = None;
            }
            Err(error) => {
                self.word_error = Some(crate::diagnostic::bounded(&format!("{error:#}"), 512));
            }
        }
    }

    pub(crate) fn set_phones(&mut self, result: Result<Vec<PhoneChunk>>) {
        match result.and_then(|phones| {
            ensure!(
                phones.len() <= 128 && facet_json::to_string(&phones)?.len() <= 128 * 1024,
                "phone result exceeds the live window budget"
            );
            Ok(phones)
        }) {
            Ok(phones) => {
                self.phones = Some(Arc::new(phones));
                self.phone_error = None;
            }
            Err(error) => {
                self.phone_error = Some(crate::diagnostic::bounded(&format!("{error:#}"), 512));
            }
        }
    }

    pub(crate) fn word_lines(&self) -> Vec<(chrono::TimeDelta, String)> {
        self.words
            .iter()
            .flat_map(|w| w.clips.iter())
            .filter(|c| !c.text.trim().is_empty())
            .map(|c| {
                (
                    chrono::TimeDelta::microseconds(
                        i64::try_from(c.range.start_us).unwrap_or_default(),
                    ),
                    c.text.trim().to_owned(),
                )
            })
            .collect()
    }

    pub(crate) fn phone_lines(&self) -> Vec<(chrono::TimeDelta, String)> {
        self.phones
            .iter()
            .flat_map(|chunks| chunks.iter())
            .filter(|c| !c.ipa.trim().is_empty())
            .map(|c| {
                (
                    chrono::TimeDelta::milliseconds(
                        i64::try_from(c.start_ms.min(30_000)).unwrap_or_default(),
                    ),
                    c.ipa.clone(),
                )
            })
            .collect()
    }

    pub(crate) fn text(&self) -> (String, String) {
        let join = |v: Vec<(chrono::TimeDelta, String)>| {
            v.into_iter()
                .map(|(_, text)| text)
                .collect::<Vec<_>>()
                .join(" ")
        };
        (join(self.word_lines()), join(self.phone_lines()))
    }

    pub(crate) fn state(&self, words: bool, wanted: bool) -> StreamState {
        if !wanted {
            return StreamState::Off;
        }
        if if words {
            self.words.is_some()
        } else {
            self.phones.is_some()
        } {
            return StreamState::Ready;
        }
        if if words {
            self.word_error.is_some()
        } else {
            self.phone_error.is_some()
        } {
            StreamState::Failed
        } else {
            StreamState::Waiting
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.word_error.is_some() || self.phone_error.is_some()
    }
}
