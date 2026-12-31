use eyre::Result;
use eyre::ensure;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) enum PruneRequest {
    Preview {
        below_ms: u32,
        include_untranscribed: bool,
    },
    Quarantine {
        below_ms: u32,
        include_untranscribed: bool,
        preview: String,
    },
    Restore(Uuid),
}

impl PruneRequest {
    pub(crate) fn from_options(
        below_ms: Option<u32>,
        include_untranscribed: bool,
        dry_run: bool,
        quarantine: Option<String>,
        restore: Option<&str>,
    ) -> Result<Self> {
        if let Some(batch) = restore {
            ensure!(
                !dry_run && !include_untranscribed && below_ms.is_none() && quarantine.is_none(),
                "restore takes only a batch ID and the original library scope"
            );
            return Ok(Self::Restore(Uuid::parse_str(batch)?));
        }
        let below_ms = below_ms.unwrap_or_default();
        ensure!(
            (1..=60_000).contains(&below_ms),
            "choose --below-ms between 1 and 60000"
        );
        match quarantine {
            Some(preview) => {
                ensure!(
                    !dry_run
                        && preview.len() == 64
                        && preview.bytes().all(|byte| byte.is_ascii_hexdigit()),
                    "use --quarantine with the preview ID, without --dry-run"
                );
                Ok(Self::Quarantine {
                    below_ms,
                    include_untranscribed,
                    preview,
                })
            }
            None => Ok(Self::Preview {
                below_ms,
                include_untranscribed,
            }),
        }
    }
}
