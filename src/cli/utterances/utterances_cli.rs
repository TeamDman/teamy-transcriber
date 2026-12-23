use crate::cli::document::list::list_documents;
use crate::cli::document::resolve_transcript_directory;
use crate::cli::output::CliOutput;
use crate::paths::AppHome;
use arbitrary::Arbitrary;
use chrono::DateTime;
use chrono::SecondsFormat;
use chrono::TimeDelta;
use chrono::Utc;
use cloud_terrastodon_registry::ActionSubspaceSpec;
use cloud_terrastodon_registry::Effect;
use cloud_terrastodon_registry::ExecutionFuture;
use cloud_terrastodon_registry::ProviderOperation;
use cloud_terrastodon_registry::SingleActionSubspace;
use eyre::Context;
use eyre::Result;
use eyre::bail;
use eyre::ensure;
use facet::Facet;
use figue as args;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

/// One utterance entry with exact or anchor-bounded timing metadata.
#[derive(Clone, Debug, Eq, PartialEq, Facet)]
pub struct UtteranceEntry {
    pub sequence_index: u64,
    pub exact_time: Option<String>,
    pub not_before: Option<String>,
    pub not_after: Option<String>,
    pub time_display: String,
    pub text: String,
    pub document_path: Option<String>,
}

/// Query saved transcript utterances with inclusive `--after` or `--since` cutoffs.
#[derive(Facet, Arbitrary, Debug, PartialEq)]
#[facet(rename_all = "kebab-case")]
pub struct UtterancesArgs {
    /// Include utterances at or after this RFC 3339 timestamp.
    #[facet(args::named)]
    pub after: Option<String>,
    /// Include utterances from the last duration (for example `5m`, `30s`, `1h30m`).
    #[facet(args::named)]
    pub since: Option<String>,
    /// Include anchor-bounded utterances whose time range straddles the cutoff.
    #[facet(args::named, default)]
    #[arbitrary(default)]
    pub include_uncertain: bool,
    /// Optional transcript document path or filename to read instead of scanning all saved documents.
    #[facet(args::named)]
    pub document: Option<String>,
    /// Override the transcript directory when scanning saved documents.
    #[facet(args::named)]
    pub dir: Option<String>,
}

cloud_terrastodon_registry::register_thing!(UtterancesArgs);
cloud_terrastodon_registry::register_operation!(UtterancesArgs, provider);

impl ProviderOperation for UtterancesArgs {
    type Service = AppHome;
    type Output = Vec<UtteranceEntry>;
    type Error = eyre::Report;
    type Subspace = SingleActionSubspace;

    fn subspace(&self) -> Self::Subspace {
        Self::Subspace::Default
    }

    fn subspace_spec(_: Self::Subspace) -> ActionSubspaceSpec {
        ActionSubspaceSpec::leaf(&[Effect::Read])
    }

    fn invoke<'a>(
        self,
        service: &'a Self::Service,
        scope: &'a teamy_cancellation::CancellationScope,
    ) -> ExecutionFuture<'a, Self::Output> {
        Box::pin(async move {
            scope.bail_if_cancelled()?;
            self.query(service, Utc::now())
        })
    }
}

impl UtterancesArgs {
    /// # Errors
    ///
    /// Returns an error if arguments conflict, timestamps/durations are invalid,
    /// or transcript documents cannot be read.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "command invoke methods share the async CLI dispatch shape"
    )]
    pub async fn invoke(self, app_home: &AppHome) -> Result<CliOutput> {
        let rows = self.query(app_home, Utc::now())?;
        Ok(CliOutput::facet(rows, Some(Duration::from_secs(5))))
    }

    fn query(self, app_home: &AppHome, now: DateTime<Utc>) -> Result<Vec<UtteranceEntry>> {
        ensure!(
            self.after.is_none() || self.since.is_none(),
            "choose either --since or --after"
        );
        let cutoff = match (self.after.as_deref(), self.since.as_deref()) {
            (Some(raw), None) => Some(
                DateTime::parse_from_rfc3339(raw.trim())
                    .wrap_err_with(|| format!("invalid --after RFC 3339 timestamp {raw:?}"))?
                    .with_timezone(&Utc),
            ),
            (None, Some(raw)) => {
                let delta = parse_human_duration(raw)?;
                Some(now - delta)
            }
            (None, None) => None,
            (Some(_), Some(_)) => unreachable!("checked above"),
        };

        let files = if let Some(selector) = self.document.as_deref() {
            let trimmed = selector.trim();
            ensure!(!trimmed.is_empty(), "--document cannot be empty");
            let candidate = PathBuf::from(trimmed);
            let path = if candidate.is_absolute() || candidate.exists() {
                candidate
            } else {
                resolve_transcript_directory(app_home, self.dir.as_deref())?.join(trimmed)
            };
            vec![path]
        } else {
            list_documents(app_home, self.dir.as_deref())?
                .into_iter()
                .map(|summary| PathBuf::from(summary.path))
                .collect()
        };

        let mut records = Vec::new();
        for path in files {
            let content = fs::read_to_string(&path)
                .wrap_err_with(|| format!("reading transcript document {}", path.display()))?;
            let path_text = path.display().to_string();
            parse_document_utterances(&content, Some(&path_text), &mut records)?;
        }

        let mut filtered: Vec<_> = records
            .into_iter()
            .filter(|record| {
                cutoff.is_none_or(|cutoff| {
                    let (lo, hi) = record.bounds();
                    if self.include_uncertain {
                        hi.is_none_or(|upper| upper >= cutoff)
                    } else {
                        lo.is_some_and(|lower| lower >= cutoff)
                    }
                })
            })
            .collect();
        filtered.sort_by_key(|record| (record.bounds().0, record.sequence_index));
        Ok(filtered
            .into_iter()
            .map(ParsedUtterance::into_entry)
            .collect())
    }
}

struct ParsedUtterance {
    sequence_index: u64,
    exact: Option<DateTime<Utc>>,
    not_before: Option<DateTime<Utc>>,
    not_after: Option<DateTime<Utc>>,
    text: String,
    document_path: Option<String>,
}

impl ParsedUtterance {
    fn bounds(&self) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
        if let Some(exact) = self.exact {
            (Some(exact), Some(exact))
        } else {
            (self.not_before, self.not_after)
        }
    }

    fn into_entry(self) -> UtteranceEntry {
        let time_display = if let Some(exact) = self.exact {
            exact.to_rfc3339_opts(SecondsFormat::Secs, true)
        } else {
            match (self.not_before, self.not_after) {
                (Some(lo), Some(hi)) => format!(
                    "~{}–{} (chime-bounded)",
                    lo.format("%H:%M"),
                    hi.format("%H:%M")
                ),
                (Some(lo), None) => format!("≥{} (anchor-bounded)", lo.format("%H:%M")),
                (None, Some(hi)) => format!("≤{} (anchor-bounded)", hi.format("%H:%M")),
                (None, None) => "unknown".to_owned(),
            }
        };
        UtteranceEntry {
            sequence_index: self.sequence_index,
            exact_time: self
                .exact
                .map(|time| time.to_rfc3339_opts(SecondsFormat::Millis, true)),
            not_before: self
                .not_before
                .map(|time| time.to_rfc3339_opts(SecondsFormat::Millis, true)),
            not_after: self
                .not_after
                .map(|time| time.to_rfc3339_opts(SecondsFormat::Millis, true)),
            time_display,
            text: self.text,
            document_path: self.document_path,
        }
    }
}

fn parse_document_utterances(
    content: &str,
    document_path: Option<&str>,
    out: &mut Vec<ParsedUtterance>,
) -> Result<()> {
    let is_studio_journal = content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .is_some_and(|first| first.starts_with("4| "));
    if is_studio_journal {
        parse_studio_journal(content, document_path, out)
    } else {
        parse_markdown_document(content, document_path, out)
    }
}

fn parse_studio_journal(
    content: &str,
    document_path: Option<&str>,
    out: &mut Vec<ParsedUtterance>,
) -> Result<()> {
    let mut clock: Option<DateTime<Utc>> = None;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("4| ") {
            let token = rest.split_whitespace().next().unwrap_or_default();
            let anchor = DateTime::parse_from_rfc3339(token)
                .wrap_err_with(|| format!("invalid journal timestamp anchor {token:?}"))?
                .with_timezone(&Utc);
            clock = Some(anchor);
        } else if let Some(rest) = line.strip_prefix("3| ") {
            if let Some(delta_ms) = parse_journal_delta_ms(rest)
                && let Some(current) = clock
            {
                clock = current.checked_add_signed(TimeDelta::milliseconds(delta_ms));
            }
        } else if let Some(text) = line.strip_prefix("2| ") {
            let text = text.trim();
            if !text.is_empty() {
                let seq = u64::try_from(out.len()).unwrap_or(u64::MAX);
                out.push(ParsedUtterance {
                    sequence_index: seq,
                    exact: clock,
                    not_before: None,
                    not_after: None,
                    text: text.to_owned(),
                    document_path: document_path.map(str::to_owned),
                });
            }
        }
    }
    Ok(())
}

fn parse_journal_delta_ms(rest: &str) -> Option<i64> {
    let token = rest.rsplit_once(' ').map_or(rest, |(_, tail)| tail);
    let secs = token.strip_prefix('+')?.strip_suffix('s')?;
    let (whole, frac) = secs.split_once('.').unwrap_or((secs, "0"));
    let whole_secs: i64 = whole.parse().ok()?;
    let millis: i64 = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 100,
        2 => frac.parse::<i64>().ok()? * 10,
        _ => frac[..3].parse::<i64>().ok()?,
    };
    whole_secs.checked_mul(1_000)?.checked_add(millis)
}

fn parse_markdown_document(
    content: &str,
    document_path: Option<&str>,
    out: &mut Vec<ParsedUtterance>,
) -> Result<()> {
    let mut lower: Option<DateTime<Utc>> = None;
    let mut segment_start = out.len();
    for line in content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some(anchor) = line
            .strip_prefix("# Document start: ")
            .or_else(|| line.strip_prefix("## Chime: "))
        {
            let upper = DateTime::parse_from_rfc3339(anchor.trim())
                .wrap_err_with(|| format!("invalid transcript anchor {anchor:?}"))?
                .with_timezone(&Utc);
            ensure!(
                lower.is_none_or(|prev| prev <= upper),
                "out-of-order transcript anchor"
            );
            for record in &mut out[segment_start..] {
                record.not_before = lower;
                record.not_after = Some(upper);
            }
            lower = Some(upper);
            segment_start = out.len();
        } else if !line.starts_with('#') {
            let seq = u64::try_from(out.len()).unwrap_or(u64::MAX);
            out.push(ParsedUtterance {
                sequence_index: seq,
                exact: None,
                not_before: lower,
                not_after: None,
                text: line.trim_start_matches("- ").to_owned(),
                document_path: document_path.map(str::to_owned),
            });
        }
    }
    Ok(())
}

fn parse_human_duration(input: &str) -> Result<TimeDelta> {
    let trimmed = input.trim();
    ensure!(!trimmed.is_empty(), "--since duration cannot be empty");
    let mut total_ms: i64 = 0;
    let bytes = trimmed.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }
        let num_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        ensure!(idx > num_start, "invalid duration {input:?}");
        let amount: i64 = trimmed[num_start..idx]
            .parse()
            .wrap_err_with(|| format!("invalid duration number in {input:?}"))?;
        let unit_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_alphabetic() {
            idx += 1;
        }
        let unit = &trimmed[unit_start..idx];
        let multiplier: i64 = match unit {
            "ms" => 1,
            "s" | "sec" | "secs" => 1_000,
            "m" | "min" | "mins" => 60_000,
            "h" | "hr" | "hrs" => 3_600_000,
            "d" | "day" | "days" => 86_400_000,
            _ => {
                bail!("unsupported duration unit {unit:?} in {input:?}");
            }
        };
        let piece = amount
            .checked_mul(multiplier)
            .ok_or_else(|| eyre::eyre!("duration overflow in {input:?}"))?;
        total_ms = total_ms
            .checked_add(piece)
            .ok_or_else(|| eyre::eyre!("duration overflow in {input:?}"))?;
    }
    Ok(TimeDelta::milliseconds(total_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_chime_bounds_and_studio_journal_timestamps_filter_deterministically() -> Result<()>
    {
        let dir =
            std::env::temp_dir().join(format!("transcriber-utterances-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        let markdown = dir.join("chime.md");
        fs::write(
            &markdown,
            "# Document start: 2026-01-01T14:00:00Z\na\nb\n## Chime: 2026-01-01T15:00:00Z\nc\n",
        )?;
        let journal = dir.join("studio.txt");
        fs::write(
            &journal,
            "4| 2026-01-01T14:30:00.000Z elapsed=0s\n2| live\n3| +1.000s\n",
        )?;
        let home = AppHome(dir.clone());
        let now = DateTime::parse_from_rfc3339("2026-01-01T15:00:00Z")?.with_timezone(&Utc);

        let strict = UtterancesArgs {
            after: None,
            since: Some("30m".into()),
            include_uncertain: false,
            document: None,
            dir: Some(dir.display().to_string()),
        }
        .query(&home, now)?;
        assert_eq!(
            strict
                .iter()
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>(),
            vec!["live", "c"]
        );

        let uncertain = UtterancesArgs {
            after: Some("2026-01-01T14:30:00Z".into()),
            since: None,
            include_uncertain: true,
            document: None,
            dir: Some(dir.display().to_string()),
        }
        .query(&home, now)?;
        assert_eq!(
            uncertain
                .iter()
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "live", "c"]
        );
        assert_eq!(uncertain[0].time_display, "~14:00–15:00 (chime-bounded)");

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
