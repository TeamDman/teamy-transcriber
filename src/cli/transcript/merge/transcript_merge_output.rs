use crate::cli::output::CliOutputValue;
use crate::cli::output::OutputFormat;
use crate::cli::output::write_facet;
use crate::transcript::MergedTranscriptEntry;
use arboard::Clipboard;
use chrono::SecondsFormat;
use eyre::Context;
use eyre::Result;
use std::io;
use std::io::Write;

pub(super) struct TranscriptMergeOutput {
    pub(super) entries: Vec<MergedTranscriptEntry>,
    pub(super) copy: bool,
}

impl TranscriptMergeOutput {
    fn write_text(&self, writer: &mut dyn Write) -> io::Result<()> {
        for entry in &self.entries {
            let timestamp = entry
                .started_at
                .to_rfc3339_opts(SecondsFormat::AutoSi, true);
            let speaker = entry.speaker.label();
            for line in entry.text.split('\n') {
                writeln!(writer, "[{timestamp}] {speaker}: {line}")?;
            }
        }
        Ok(())
    }
}

impl CliOutputValue for TranscriptMergeOutput {
    fn default_format(&self) -> Option<OutputFormat> {
        Some(OutputFormat::Text)
    }

    fn write_to(
        &self,
        format: OutputFormat,
        stdout_is_terminal: bool,
        writer: &mut dyn Write,
    ) -> Result<()> {
        match format {
            OutputFormat::Text => self
                .write_text(writer)
                .wrap_err("could not write merged transcript"),
            OutputFormat::Json => write_facet(&self.entries, format, stdout_is_terminal, writer),
            OutputFormat::Csv => Err(eyre::eyre!("transcript merge output supports text or JSON")),
        }
    }

    fn after_emit(&self) -> Result<()> {
        if self.copy && !self.entries.is_empty() {
            let mut text = Vec::new();
            self.write_text(&mut text)?;
            let text = String::from_utf8(text)?;
            Clipboard::new()
                .and_then(|mut clipboard| clipboard.set_text(text))
                .wrap_err("could not copy merged transcript to the clipboard")?;
        }
        Ok(())
    }
}
