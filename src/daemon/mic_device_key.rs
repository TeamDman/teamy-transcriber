use facet::Facet;
use std::fmt;

/// Canonical identity of a microphone device leased by the daemon multiplexer.
///
/// `None` represents the system default microphone endpoint so independent
/// callers omitting `--device-id` share one master capture listener.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Facet)]
pub struct MicDeviceKey {
    endpoint_id: Option<String>,
}

impl MicDeviceKey {
    /// Construct a device key from an optional OS endpoint ID.
    #[must_use]
    pub fn new(endpoint_id: Option<String>) -> Self {
        let normalized = endpoint_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        Self {
            endpoint_id: normalized,
        }
    }

    /// Optional explicit OS endpoint ID (`None` selects the default microphone).
    #[must_use]
    pub fn endpoint_id(&self) -> Option<&str> {
        self.endpoint_id.as_deref()
    }

    /// Human-readable label for status reports and logs.
    #[must_use]
    pub fn display_label(&self) -> &str {
        self.endpoint_id.as_deref().unwrap_or("default")
    }
}

impl fmt::Display for MicDeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_label())
    }
}
