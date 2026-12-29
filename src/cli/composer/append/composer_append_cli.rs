use crate::composition::ComposerCommand;
use arbitrary::Arbitrary;
use facet::Facet;
use figue as args;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct ComposerAppendArgs {
    /// Optional window handle from window list.
    #[facet(args::named)]
    pub hwnd: Option<isize>,
    /// Live document UUID from composer status.
    #[facet(args::named)]
    pub document: String,
    /// Expected typed revision from composer status.
    #[facet(args::named)]
    pub revision: u64,
}

impl ComposerAppendArgs {
    pub(crate) fn request(self) -> eyre::Result<(Option<isize>, ComposerCommand)> {
        Ok((
            self.hwnd,
            ComposerCommand::Append {
                document: self.document.parse()?,
                revision: self.revision,
                text: super::super::composer_cli::read_text()?,
            },
        ))
    }
}
