use arbitrary::Arbitrary;
use arbitrary::Unstructured;
use facet::Facet;
use std::fmt;
use uuid::Uuid;

/// Unique identifier for one live capture session hosted by the daemon.
#[derive(Clone, Copy, Debug, Eq, Facet, Hash, Ord, PartialEq, PartialOrd)]
#[facet(transparent)]
#[repr(transparent)]
pub struct SessionId(Uuid);

impl SessionId {
    /// Allocate a fresh random session identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Parse a canonical session UUID string.
    ///
    /// # Errors
    ///
    /// Returns an error when `value` is not a valid UUID.
    pub fn parse(value: &str) -> Result<Self, uuid::Error> {
        Uuid::parse_str(value.trim()).map(Self)
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Uuid> for SessionId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<'a> Arbitrary<'a> for SessionId {
    fn arbitrary(u: &mut Unstructured<'a>) -> arbitrary::Result<Self> {
        Ok(Self(Uuid::from_bytes(<[u8; 16]>::arbitrary(u)?)))
    }
}
