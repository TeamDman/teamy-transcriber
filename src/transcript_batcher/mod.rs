//! Bounded, local-only buffering of finalized microphone text for a user-armed delivery session.
//! No network, persistence, credentials, or audio live here.

#[cfg(feature = "dot")]
mod batcher;
#[cfg(feature = "dot")]
mod capture_outcome;
mod delivery_options;
mod delivery_options_wire;
#[cfg(feature = "dot")]
mod disarm_reason;
#[cfg(feature = "dot")]
mod ipa_sharing_transition;
#[cfg(feature = "dot")]
mod replay_utterance;
#[cfg(feature = "dot")]
mod transcript_batch;

#[cfg(feature = "dot")]
pub(crate) use batcher::ARM_GUARD;
#[cfg(feature = "dot")]
pub use batcher::MAX_UNSENT_BATCHES;
#[cfg(feature = "dot")]
pub use batcher::TranscriptBatcher;
#[cfg(feature = "dot")]
pub use capture_outcome::CaptureOutcome;
pub use delivery_options::DeliveryOptions;
#[cfg(feature = "dot")]
pub use disarm_reason::DisarmReason;
#[cfg(feature = "dot")]
pub use ipa_sharing_transition::IpaSharingTransition;
#[cfg(feature = "dot")]
pub use replay_utterance::ReplayUtterance;
#[cfg(feature = "dot")]
pub use transcript_batch::TranscriptBatch;
