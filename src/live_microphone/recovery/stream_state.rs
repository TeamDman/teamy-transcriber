use facet::Facet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(rename_all = "snake_case")]
#[repr(u8)]
pub enum StreamState {
    Off,
    Waiting,
    Ready,
    Failed,
}
