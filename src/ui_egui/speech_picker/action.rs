#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
    Refresh,
    Browse,
    Check,
    Save,
}
