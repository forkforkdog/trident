//! Shrinking module - Echidna-style sequence minimization for Trident
//!
//! Provides 3-phase shrinking (removeReverts, removeUselessNoOps, shrinkSeq)
//! to produce minimal reproducers from failing fuzz sequences.
//!
//! Shrinking is triggered at the Trident framework level via `shrink_on_panic()`,
//! which is called after `catch_unwind` catches a property violation panic.

pub mod flow_call;
pub mod shrinker;
pub mod reproducer;

pub use flow_call::ShrinkableFlowCall;
pub use shrinker::shrink;
pub use reproducer::save_reproducer;
pub use reproducer::save_shrunk_reproducer;
