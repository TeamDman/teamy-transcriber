use facet::Facet;

/// Persists only preferences. A live permission to send is never saved.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(deny_unknown_fields)]
pub struct DeliveryOptions {
    pub paste_on_close: bool,
    pub continuous: bool,
    pub quiet_secs: u32,
    pub maximum_secs: u32,
    pub minimum_gap_secs: u32,
}

impl Default for DeliveryOptions {
    fn default() -> Self {
        Self {
            paste_on_close: true,
            continuous: false,
            quiet_secs: 5,
            maximum_secs: 20,
            minimum_gap_secs: 3,
        }
    }
}

impl DeliveryOptions {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.quiet_secs = self.quiet_secs.clamp(1, 120);
        self.maximum_secs = self.maximum_secs.clamp(self.quiet_secs, 300);
        self.minimum_gap_secs = self.minimum_gap_secs.clamp(1, 120);
        self
    }
}
