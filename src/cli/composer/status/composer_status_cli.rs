use crate::composition::ComposerCommand;
use arbitrary::Arbitrary;
use facet::Facet;
use figue as args;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ComposerStatusArgs {
    /// Optional window handle from window list.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
}

impl ComposerStatusArgs {
    pub(crate) fn request(self) -> (Option<isize>, ComposerCommand) {
        (self.hwnd, ComposerCommand::Status)
    }
}
