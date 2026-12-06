use chrono::DateTime;
use chrono::ParseError;
use chrono::SecondsFormat;
use chrono::Utc;
use facet::Facet;

// The default Facet implementation for chrono timestamps omits fractional seconds.
#[derive(Facet)]
#[facet(transparent)]
pub(super) struct TranscriptTimestampProxy(String);

impl From<&DateTime<Utc>> for TranscriptTimestampProxy {
    fn from(timestamp: &DateTime<Utc>) -> Self {
        Self(timestamp.to_rfc3339_opts(SecondsFormat::AutoSi, true))
    }
}

impl TryFrom<TranscriptTimestampProxy> for DateTime<Utc> {
    type Error = ParseError;

    fn try_from(timestamp: TranscriptTimestampProxy) -> Result<Self, Self::Error> {
        Ok(DateTime::parse_from_rfc3339(&timestamp.0)?.to_utc())
    }
}
