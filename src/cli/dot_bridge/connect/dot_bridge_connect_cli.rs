use crate::cli::output::CliOutput;
use crate::dot_bridge;
use arbitrary::Arbitrary;
use eyre::eyre;
use facet::Facet;
use teamy_cancellation::CancellationScope;

#[derive(Facet, Arbitrary, Debug, PartialEq)]
pub struct DotBridgeConnectArgs;

impl DotBridgeConnectArgs {
    pub(crate) async fn invoke(self, scope: &CancellationScope) -> eyre::Result<CliOutput> {
        let paired = dot_bridge::connect(Some(scope))
            .await
            .map_err(|error| eyre!("{}", dot_bridge::describe_connect_error(&error)))?;
        Ok(CliOutput::facet(paired.status, None))
    }
}
