//! Shrinking module - Echidna-style sequence minimization for Trident
//!
//! Provides 3-phase shrinking (removeReverts, removeUselessNoOps, shrinkSeq)
//! to produce minimal reproducers from failing fuzz sequences.
//!
//! v2: Oracle-based API with per-step `ReplayTrace` for correct in-context
//! revert detection, deterministic RNG, and single-call seed simplification.
//!
//! The framework owns the shrink pipeline via `FlowExecutor::run_shrink_pipeline()`.
//! Harnesses provide replay capability via `replay_call()` and sequence ownership
//! via `take_recorded_sequence()`.

pub mod flow_call;
pub mod shrinker;
pub mod reproducer;
pub mod property_key;
pub mod property_registry;

pub use flow_call::ShrinkableFlowCall;
pub use shrinker::shrink;
pub use shrinker::shrink_with_oracle;
pub use reproducer::save_reproducer;
pub use reproducer::save_shrunk_reproducer;
pub use reproducer::save_shrunk_reproducer_with_meta;
pub use property_key::extract_property_key;
pub use property_registry::{PropertyRegistry, ReproducerCost, ShrinkDecision, ReshrinkPolicy};

use serde::{Serialize, Deserialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::env;

/// Result of replaying a flow call during shrinking.
/// Framework-owned type — eliminates coupling to harness-specific PostconditionResult.
#[derive(Debug, Clone)]
pub enum ReplayResult {
    /// Flow executed successfully (no violation)
    Ok,
    /// An invariant violation was detected
    InvariantViolation(String),
    /// An unexpected error occurred
    UnexpectedError(String),
    /// The flow was allowed to fail (expected error)
    AllowedError(String),
}

impl ReplayResult {
    /// Returns true if this result represents a property violation
    /// (invariant violation or unexpected error).
    pub fn is_violation(&self) -> bool {
        matches!(
            self,
            ReplayResult::InvariantViolation(_) | ReplayResult::UnexpectedError(_)
        )
    }
}

/// Per-step outcome from replaying a sequence (maps 1:1 with sequence indices)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepOutcome {
    /// Flow succeeded
    Ok,
    /// Expected revert (revert-like)
    AllowedError,
    /// Unexpected revert (revert-like)
    UnexpectedError,
    /// Property violation — stop here
    InvariantViolation,
    /// Panic during replay — stop here
    Panic,
    /// Noop entry (skipped)
    SkippedNoop,
    /// Steps after the failing step
    Unreached,
}

impl StepOutcome {
    pub fn is_revert_like(&self) -> bool {
        matches!(self, Self::AllowedError | Self::UnexpectedError)
    }
    pub fn is_violation(&self) -> bool {
        matches!(self, Self::InvariantViolation | Self::Panic)
    }
}

/// Full trace from replaying a sequence — one StepOutcome per sequence entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayTrace {
    pub steps: Vec<StepOutcome>,
    pub failing_step: Option<usize>,
}

impl ReplayTrace {
    pub fn still_fails(&self) -> bool {
        self.failing_step.map_or(false, |i| {
            self.steps.get(i).map_or(false, |s| s.is_violation())
        })
    }
    pub fn outcome_at(&self, idx: usize) -> StepOutcome {
        self.steps.get(idx).copied().unwrap_or(StepOutcome::Unreached)
    }
}

/// Configuration for the shrink engine
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShrinkConfig {
    pub limit: usize,
    pub seed: u64,
}

impl ShrinkConfig {
    /// Build from env vars + deterministic sequence hash
    pub fn from_env_and_sequence(sequence: &[ShrinkableFlowCall]) -> Self {
        let limit = env::var("TRIDENT_SHRINK_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5000);
        let seed = if let Ok(s) = env::var("TRIDENT_SHRINK_SEED") {
            match s.parse::<u64>() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!(
                        "[SHRINK] WARNING: TRIDENT_SHRINK_SEED='{}' is not a valid u64 ({}), \
                         falling back to sequence hash",
                        s, e
                    );
                    stable_hash_sequence(sequence)
                }
            }
        } else {
            // Deterministic: hash sequence content
            stable_hash_sequence(sequence)
        };
        Self { limit, seed }
    }
}

/// Stats from a shrink run (included in reproducer metadata)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShrinkStats {
    pub initial_len: usize,
    pub final_len: usize,
    pub phase1_reverts_replaced: usize,
    pub phase2_noops_removed: usize,
    pub phase3_removals: usize,
    pub phase3_simplifications: usize,
    pub total_replays: usize,
}

/// Complete shrink result with sequence + metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShrinkOutcome {
    pub sequence: Vec<ShrinkableFlowCall>,
    pub config: ShrinkConfig,
    pub stats: ShrinkStats,
    /// Whether the oracle's baseline replay reproduced the failure.
    /// When false, the sequence depends on cross-iteration state and
    /// cannot be meaningfully shrunk — the saved sequence is unreliable.
    pub reproduced: bool,
}

/// Build a `ReplayTrace` by replaying each call in a sequence.
///
/// Extracted from `FlowExecutor::run_shrink_pipeline` so the
/// `ReplayResult` → `StepOutcome` mapping can be tested without
/// constructing a full `FlowExecutor`.
///
/// - Noops → `SkippedNoop`
/// - Panics from `replay_fn` → `Panic` (caught via `catch_unwind`)
/// - `InvariantViolation` / `Panic` → early-stop, remaining steps = `Unreached`
pub fn build_replay_trace(
    seq: &[ShrinkableFlowCall],
    mut replay_fn: impl FnMut(&ShrinkableFlowCall) -> ReplayResult,
) -> ReplayTrace {
    let mut steps = Vec::with_capacity(seq.len());
    let mut failing_step = None;

    for (i, call) in seq.iter().enumerate() {
        if call.is_noop() {
            steps.push(StepOutcome::SkippedNoop);
            continue;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| replay_fn(call)));
        match result {
            Ok(ReplayResult::Ok) => steps.push(StepOutcome::Ok),
            Ok(ReplayResult::AllowedError(_)) => steps.push(StepOutcome::AllowedError),
            Ok(ReplayResult::UnexpectedError(_)) => steps.push(StepOutcome::UnexpectedError),
            Ok(ReplayResult::InvariantViolation(_)) => {
                steps.push(StepOutcome::InvariantViolation);
                failing_step = Some(i);
                steps.extend(
                    std::iter::repeat(StepOutcome::Unreached).take(seq.len() - i - 1),
                );
                break;
            }
            Err(_) => {
                steps.push(StepOutcome::Panic);
                failing_step = Some(i);
                steps.extend(
                    std::iter::repeat(StepOutcome::Unreached).take(seq.len() - i - 1),
                );
                break;
            }
        }
    }

    ReplayTrace {
        steps,
        failing_step,
    }
}

/// Deterministic hash of a sequence (uses DefaultHasher over flow names + seed values)
fn stable_hash_sequence(seq: &[ShrinkableFlowCall]) -> u64 {
    let mut h = DefaultHasher::new();
    for call in seq {
        call.flow_name.hash(&mut h);
        for (k, v) in &call.seeds {
            k.hash(&mut h);
            v.hash(&mut h);
        }
    }
    h.finish()
}
