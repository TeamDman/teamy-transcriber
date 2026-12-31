/// Only transition to Released after all selected effects have completed.
/// A partial cleanup resumes removing known temporary artifacts, never
/// re-creating files already retired.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SavePhase {
    #[default]
    Writing,
    Releasing,
    Released,
}
