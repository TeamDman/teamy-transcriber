//! Bounded, local-only buffering of finalized microphone text for a user-armed delivery session.
//! No network, persistence, credentials, or audio live here.

mod batcher;
mod delivery_options;
mod disarm_reason;
mod ipa_sharing_transition;
mod transcript_batch;

pub(crate) use batcher::ARM_GUARD;
pub use batcher::MAX_UNSENT_BATCHES;
pub use batcher::TranscriptBatcher;
pub use delivery_options::DeliveryOptions;
pub use disarm_reason::DisarmReason;
pub use ipa_sharing_transition::IpaSharingTransition;
pub use transcript_batch::TranscriptBatch;
