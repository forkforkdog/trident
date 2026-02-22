//! 3-phase Echidna-style shrinker (v2 — oracle-based)
//!
//! Phase 1: Remove reverts — replace in-context reverts with noop (FIX: uses trace, not solo)
//! Phase 2: Remove useless noops — compact the sequence
//! Phase 3: Shorten/simplify — randomly remove flows or reduce seed values
//!          (FIX: deterministic RNG, FIX: works on len=1 for seed simplification)
//!
//! The oracle callback replays a sequence and returns a `ReplayTrace` with per-step outcomes.

use super::{ReplayTrace, ShrinkConfig, ShrinkOutcome, ShrinkStats, ShrinkableFlowCall, StepOutcome};

/// Deterministic PRNG (PCG-style LCG with output mixing)
struct DetRng {
    state: u64,
}

impl DetRng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(1),
        }
    }
    fn next_u64(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.state >> 33
    }
    fn next_usize(&mut self, bound: usize) -> usize {
        if bound == 0 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }
}

/// Run the 3-phase shrinking algorithm with oracle-based replay.
///
/// The oracle replays a candidate sequence on fresh state and returns a
/// `ReplayTrace` with per-step outcomes. This enables correct in-context
/// revert detection (Phase 1) and deterministic shrinking (Phase 3).
pub fn shrink_with_oracle(
    sequence: Vec<ShrinkableFlowCall>,
    config: ShrinkConfig,
    oracle: impl Fn(&[ShrinkableFlowCall]) -> ReplayTrace,
) -> ShrinkOutcome {
    let mut stats = ShrinkStats {
        initial_len: sequence.len(),
        ..Default::default()
    };

    eprintln!(
        "\n[SHRINK] v2 starting: {} flows, limit={}, seed={}",
        sequence.len(),
        config.limit,
        config.seed
    );

    // Verify the original sequence still fails
    let initial_trace = oracle(&sequence);
    stats.total_replays += 1;
    if !initial_trace.still_fails() {
        eprintln!("[SHRINK] Original sequence no longer fails — skipping shrink (cross-iteration state?)");
        stats.final_len = sequence.len();
        return ShrinkOutcome {
            sequence,
            config,
            stats,
            reproduced: false,
        };
    }

    let mut seq = sequence;

    // Phase 1: Remove reverts (in-context)
    seq = phase1_remove_reverts_in_context(seq, &oracle, &mut stats);
    eprintln!(
        "[SHRINK] After phase 1 (remove reverts): {} flows ({} replaced)",
        seq.len(),
        stats.phase1_reverts_replaced
    );

    // Phase 2: Remove useless noops
    let before_noops = seq.iter().filter(|c| c.is_noop()).count();
    seq = phase2_remove_noops(seq, &oracle, &mut stats);
    stats.phase2_noops_removed = before_noops.saturating_sub(seq.iter().filter(|c| c.is_noop()).count());
    eprintln!(
        "[SHRINK] After phase 2 (remove noops): {} flows ({} removed)",
        seq.len(),
        stats.phase2_noops_removed
    );

    // Phase 3: Shorten/simplify
    seq = phase3_shrink_seq(seq, &config, &oracle, &mut stats);
    eprintln!(
        "[SHRINK] After phase 3 (shrink seq): {} flows ({} removals, {} simplifications)",
        seq.len(),
        stats.phase3_removals,
        stats.phase3_simplifications
    );

    stats.final_len = seq.len();
    ShrinkOutcome {
        sequence: seq,
        config,
        stats,
        reproduced: true,
    }
}

/// Backward-compatible wrapper: accepts a bool closure instead of an oracle.
/// Calls `shrink_with_oracle` internally with a synthetic trace.
pub fn shrink(
    sequence: Vec<ShrinkableFlowCall>,
    still_fails: impl Fn(&[ShrinkableFlowCall]) -> bool,
) -> Vec<ShrinkableFlowCall> {
    let config = ShrinkConfig::from_env_and_sequence(&sequence);
    // Wrap bool closure as synthetic oracle
    let oracle = |seq: &[ShrinkableFlowCall]| -> ReplayTrace {
        let fails = still_fails(seq);
        ReplayTrace {
            steps: vec![if fails {
                StepOutcome::InvariantViolation
            } else {
                StepOutcome::Ok
            }],
            failing_step: if fails { Some(0) } else { None },
        }
    };
    shrink_with_oracle(sequence, config, oracle).sequence
}

/// Phase 1: Replace in-context reverts with noop.
///
/// Key difference from v1: checks per-step outcome from the full-sequence trace
/// (not solo replay). A flow that reverts in-context can be safely replaced;
/// a flow that succeeds in-context may be causally necessary.
fn phase1_remove_reverts_in_context(
    mut seq: Vec<ShrinkableFlowCall>,
    oracle: &impl Fn(&[ShrinkableFlowCall]) -> ReplayTrace,
    stats: &mut ShrinkStats,
) -> Vec<ShrinkableFlowCall> {
    let mut trace = oracle(&seq);
    stats.total_replays += 1;

    for i in 0..seq.len() {
        if seq[i].is_noop() {
            continue;
        }
        // Only consider flows that reverted in-context
        if !trace.outcome_at(i).is_revert_like() {
            continue;
        }

        let original = seq[i].clone();
        seq[i] = ShrinkableFlowCall::noop();
        let candidate = oracle(&seq);
        stats.total_replays += 1;

        if candidate.still_fails() {
            trace = candidate; // Accept, update trace for remaining iterations
            stats.phase1_reverts_replaced += 1;
        } else {
            seq[i] = original; // Revert
        }
    }
    seq
}

/// Phase 2: Remove all noop entries. If the shorter sequence still fails, keep it.
fn phase2_remove_noops(
    sequence: Vec<ShrinkableFlowCall>,
    oracle: &impl Fn(&[ShrinkableFlowCall]) -> ReplayTrace,
    stats: &mut ShrinkStats,
) -> Vec<ShrinkableFlowCall> {
    let compacted: Vec<ShrinkableFlowCall> = sequence
        .iter()
        .filter(|c| !c.is_noop())
        .cloned()
        .collect();

    if compacted.is_empty() {
        return sequence;
    }

    stats.total_replays += 1;
    if oracle(&compacted).still_fails() {
        compacted
    } else {
        sequence
    }
}

/// Phase 3: Randomly shorten or simplify the sequence.
///
/// Fixes from v1:
/// - Deterministic RNG seeded from config (not wall-clock)
/// - Works on len=1 sequences (can still simplify seeds)
/// - Echidna 50/50 remove vs simplify when both available
fn phase3_shrink_seq(
    mut seq: Vec<ShrinkableFlowCall>,
    config: &ShrinkConfig,
    oracle: &impl Fn(&[ShrinkableFlowCall]) -> ReplayTrace,
    stats: &mut ShrinkStats,
) -> Vec<ShrinkableFlowCall> {
    let mut rng = DetRng::new(config.seed);
    let early_stop = (config.limit / 5).max(10);
    let mut no_progress = 0;

    for iteration in 0..config.limit {
        if no_progress >= early_stop {
            eprintln!(
                "[SHRINK] Phase 3: no progress for {} iterations, stopping early at iteration {}",
                early_stop, iteration
            );
            break;
        }

        let can_remove = seq.len() > 1;
        let can_simplify = seq.iter().any(|c| !c.is_noop() && c.seeds.iter().any(|(_, v)| *v > 0));
        if !can_remove && !can_simplify {
            break;
        }

        // Echidna: 50/50 remove vs simplify when both available
        let do_remove = if can_remove && can_simplify {
            rng.next_u64() % 2 == 0
        } else {
            can_remove // if only one option, pick it
        };

        if do_remove {
            // Remove random flow
            let idx = rng.next_usize(seq.len());
            let mut candidate = seq.clone();
            candidate.remove(idx);
            stats.total_replays += 1;
            if oracle(&candidate).still_fails() {
                eprintln!(
                    "[SHRINK] Phase 3 iter {}: shortened to {} flows",
                    iteration,
                    candidate.len()
                );
                seq = candidate;
                no_progress = 0;
                stats.phase3_removals += 1;
            } else {
                no_progress += 1;
            }
        } else {
            // Simplify: pick random non-noop flow with non-zero seeds
            let non_zero: Vec<usize> = seq
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.is_noop() && c.seeds.iter().any(|(_, v)| *v > 0))
                .map(|(i, _)| i)
                .collect();

            if non_zero.is_empty() {
                no_progress += 1;
                continue;
            }

            let flow_idx = non_zero[rng.next_usize(non_zero.len())];

            // Pick a random non-zero seed within the selected flow
            let non_zero_seeds: Vec<usize> = seq[flow_idx]
                .seeds
                .iter()
                .enumerate()
                .filter(|(_, (_, v))| *v > 0)
                .map(|(i, _)| i)
                .collect();

            if non_zero_seeds.is_empty() {
                no_progress += 1;
                continue;
            }

            let seed_idx = non_zero_seeds[rng.next_usize(non_zero_seeds.len())];
            let seed_name = seq[flow_idx].seeds[seed_idx].0.clone();
            let current_val = seq[flow_idx].seeds[seed_idx].1;

            // Echidna's "lower": pick random in [0, current], then coin-flip with 0
            let lower = (rng.next_u64() % (current_val + 1)) as u64;
            let new_val = if rng.next_u64() % 2 == 0 {
                lower
            } else {
                0
            };

            if new_val == current_val {
                no_progress += 1;
                continue;
            }

            let mut candidate = seq.clone();
            candidate[flow_idx] = candidate[flow_idx].with_seed(&seed_name, new_val);

            stats.total_replays += 1;
            if oracle(&candidate).still_fails() {
                let flow_name = candidate[flow_idx].flow_name.clone();
                eprintln!(
                    "[SHRINK] Phase 3 iter {}: simplified seed {}={} -> {} in flow {}",
                    iteration, seed_name, current_val, new_val, flow_name
                );
                seq = candidate;
                no_progress = 0;
                stats.phase3_simplifications += 1;
            } else {
                no_progress += 1;
            }
        }
    }

    seq
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::ReplayResult;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // ========================================================================
    // Test helpers
    // ========================================================================

    fn flow(name: &str, seeds: &[(&str, u64)]) -> ShrinkableFlowCall {
        ShrinkableFlowCall::new(name, seeds.to_vec())
    }

    fn cfg(seed: u64) -> ShrinkConfig {
        ShrinkConfig {
            limit: 5000,
            seed,
        }
    }

    fn cfg_limit(seed: u64, limit: usize) -> ShrinkConfig {
        ShrinkConfig { limit, seed }
    }

    /// Balance-based mock program:
    ///
    /// - `deposit(amount)` : balance += amount → Ok
    /// - `withdraw(amount)`: amount > balance → AllowedError; else balance -= amount → Ok
    /// - `bad_solo`        : balance == 0 → Panic (solo-fails); else → AllowedError
    /// - `check_balance`   : balance > 500 → InvariantViolation; else → Ok
    fn balance_oracle(seq: &[ShrinkableFlowCall]) -> ReplayTrace {
        let mut balance: i64 = 0;
        let mut steps = Vec::new();
        let mut failing_step = None;

        for (i, call) in seq.iter().enumerate() {
            if call.is_noop() {
                steps.push(StepOutcome::SkippedNoop);
                continue;
            }
            match call.flow_name.as_str() {
                "deposit" => {
                    let amount = call.get_seed("amount").unwrap_or(0) as i64;
                    balance += amount;
                    steps.push(StepOutcome::Ok);
                }
                "withdraw" => {
                    let amount = call.get_seed("amount").unwrap_or(0) as i64;
                    if amount > balance {
                        steps.push(StepOutcome::AllowedError);
                    } else {
                        balance -= amount;
                        steps.push(StepOutcome::Ok);
                    }
                }
                "bad_solo" => {
                    if balance == 0 {
                        steps.push(StepOutcome::Panic);
                        failing_step = Some(i);
                        steps.extend(
                            std::iter::repeat(StepOutcome::Unreached)
                                .take(seq.len() - i - 1),
                        );
                        break;
                    } else {
                        steps.push(StepOutcome::AllowedError);
                    }
                }
                "check_balance" => {
                    if balance > 500 {
                        steps.push(StepOutcome::InvariantViolation);
                        failing_step = Some(i);
                        steps.extend(
                            std::iter::repeat(StepOutcome::Unreached)
                                .take(seq.len() - i - 1),
                        );
                        break;
                    } else {
                        steps.push(StepOutcome::Ok);
                    }
                }
                _ => {
                    steps.push(StepOutcome::Ok);
                }
            }
        }

        ReplayTrace {
            steps,
            failing_step,
        }
    }

    /// Threshold oracle: fails iff any flow has seed "amount" > threshold.
    fn threshold_oracle(
        threshold: u64,
    ) -> impl Fn(&[ShrinkableFlowCall]) -> ReplayTrace {
        move |seq: &[ShrinkableFlowCall]| {
            let mut steps = Vec::new();
            let mut failing_step = None;
            for (i, call) in seq.iter().enumerate() {
                if call.is_noop() {
                    steps.push(StepOutcome::SkippedNoop);
                    continue;
                }
                let amount = call.get_seed("amount").unwrap_or(0);
                if amount > threshold {
                    steps.push(StepOutcome::InvariantViolation);
                    failing_step = Some(i);
                    steps.extend(
                        std::iter::repeat(StepOutcome::Unreached)
                            .take(seq.len() - i - 1),
                    );
                    break;
                } else {
                    steps.push(StepOutcome::Ok);
                }
            }
            ReplayTrace {
                steps,
                failing_step,
            }
        }
    }

    // ========================================================================
    // DetRng unit tests
    // ========================================================================

    #[test]
    fn det_rng_reproducible() {
        let mut a = DetRng::new(42);
        let mut b = DetRng::new(42);
        for _ in 0..100 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn det_rng_different_seeds_differ() {
        let mut a = DetRng::new(42);
        let mut b = DetRng::new(99);
        let same = (0..20).filter(|_| a.next_u64() == b.next_u64()).count();
        assert!(same < 20, "Different seeds should produce different output");
    }

    // ========================================================================
    // Bug #1 — Phase 1 must use IN-CONTEXT outcome, not solo replay
    //
    // v1 tested each flow solo: `still_fails(&[flow_i])`.
    //   → A flow that panics on fresh state (solo-fails) was kept even if it
    //     only reverts in-context (AllowedError). Causally-unnecessary flows
    //     were never removed.
    //
    // v2 checks `trace.outcome_at(i).is_revert_like()` from the full-sequence
    //   trace. Only revert-like flows are candidates for removal.
    // ========================================================================

    #[test]
    fn bug1_removes_in_context_revert_that_solo_would_keep() {
        // Sequence: [deposit(1000), bad_solo, check_balance]
        //
        // bad_solo on fresh state (balance=0) → Panic  (solo-fails → v1 keeps it)
        // bad_solo in-context    (balance=1000) → AllowedError (v2 removes it)
        let seq = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("bad_solo", &[]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg(42), balance_oracle);
        let names: Vec<&str> = outcome
            .sequence
            .iter()
            .map(|c| c.flow_name.as_str())
            .collect();

        assert!(
            !names.contains(&"bad_solo"),
            "Phase 1 should remove in-context revert (bad_solo). Got: {:?}",
            names
        );
        assert!(
            names.contains(&"deposit"),
            "deposit (Ok in-context) must be preserved. Got: {:?}",
            names
        );
        assert!(
            names.contains(&"check_balance"),
            "check_balance (violation) must be preserved. Got: {:?}",
            names
        );
        assert!(
            outcome.stats.phase1_reverts_replaced >= 1,
            "At least 1 revert replaced in phase 1"
        );
    }

    #[test]
    fn bug1_phase1_skips_ok_flows_entirely() {
        // All flows succeed in-context → phase 1 should not attempt any replacements.
        let seq = vec![
            flow("deposit", &[("amount", 300)]),
            flow("deposit", &[("amount", 400)]),
            flow("check_balance", &[]),
        ];

        let call_count = AtomicUsize::new(0);
        let counting_oracle = |s: &[ShrinkableFlowCall]| -> ReplayTrace {
            call_count.fetch_add(1, Ordering::Relaxed);
            balance_oracle(s)
        };

        let outcome = shrink_with_oracle(seq, cfg(42), counting_oracle);

        assert_eq!(
            outcome.stats.phase1_reverts_replaced, 0,
            "No reverts to replace when all flows are Ok in-context"
        );
    }

    #[test]
    fn bug1_removes_multiple_reverts() {
        // Two reverting withdraws → both should be removed in phase 1.
        let seq = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("withdraw", &[("amount", 99999)]),
            flow("withdraw", &[("amount", 88888)]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg(42), balance_oracle);
        let names: Vec<&str> = outcome
            .sequence
            .iter()
            .map(|c| c.flow_name.as_str())
            .collect();

        assert!(
            !names.contains(&"withdraw"),
            "Both reverting withdraws should be removed. Got: {:?}",
            names
        );
        assert_eq!(outcome.stats.phase1_reverts_replaced, 2);
    }

    #[test]
    fn bug1_preserves_causal_ok_flow_after_revert_removal() {
        // deposit is Ok in-context and causally necessary.
        // Removing it makes check_balance pass (0 <= 500).
        // Phase 1 never even considers removing it because it's Ok, not revert-like.
        let seq = vec![
            flow("deposit", &[("amount", 600)]),
            flow("withdraw", &[("amount", 99999)]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg(42), balance_oracle);
        let names: Vec<&str> = outcome
            .sequence
            .iter()
            .map(|c| c.flow_name.as_str())
            .collect();

        assert!(
            names.contains(&"deposit"),
            "deposit must be preserved — Ok in-context, causally necessary. Got: {:?}",
            names
        );
        assert!(
            names.contains(&"check_balance"),
            "check_balance must be preserved. Got: {:?}",
            names
        );
    }

    // ========================================================================
    // Bug #2 — Phase 3 must use deterministic RNG, not wall-clock
    //
    // v1 seeded from `SystemTime::now()` → non-reproducible shrinking.
    // v2 seeds from `ShrinkConfig.seed` (deterministic hash or env var).
    // ========================================================================

    #[test]
    fn bug2_same_seed_identical_output() {
        let seq = vec![
            flow("deposit", &[("amount", 100)]),
            flow("deposit", &[("amount", 200)]),
            flow("deposit", &[("amount", 300)]),
            flow("deposit", &[("amount", 400)]),
            flow("deposit", &[("amount", 500)]),
            flow("check_balance", &[]),
        ];

        let o1 = shrink_with_oracle(seq.clone(), cfg(42), balance_oracle);
        let o2 = shrink_with_oracle(seq, cfg(42), balance_oracle);

        assert_eq!(o1.sequence.len(), o2.sequence.len(), "Same length");
        for (a, b) in o1.sequence.iter().zip(o2.sequence.iter()) {
            assert_eq!(a.flow_name, b.flow_name, "Same flow names");
            assert_eq!(a.seeds, b.seeds, "Same seed values");
        }
        assert_eq!(
            o1.stats.total_replays, o2.stats.total_replays,
            "Same replay count"
        );
        assert_eq!(
            o1.stats.phase3_removals, o2.stats.phase3_removals,
            "Same phase3 removals"
        );
        assert_eq!(
            o1.stats.phase3_simplifications, o2.stats.phase3_simplifications,
            "Same phase3 simplifications"
        );
    }

    #[test]
    fn bug2_deterministic_across_wall_clock() {
        // Explicit proof that sleeping between runs doesn't change output.
        // v1 used SystemTime::now() in the RNG seed → this test would fail.
        let seq = vec![
            flow("deposit", &[("amount", 100)]),
            flow("deposit", &[("amount", 200)]),
            flow("deposit", &[("amount", 300)]),
            flow("deposit", &[("amount", 400)]),
            flow("check_balance", &[]),
        ];

        let o1 = shrink_with_oracle(seq.clone(), cfg(42), balance_oracle);

        // Advance wall-clock
        std::thread::sleep(std::time::Duration::from_millis(50));

        let o2 = shrink_with_oracle(seq.clone(), cfg(42), balance_oracle);

        assert_eq!(o1.sequence.len(), o2.sequence.len(), "Length must match after sleep");
        for (a, b) in o1.sequence.iter().zip(o2.sequence.iter()) {
            assert_eq!(a.flow_name, b.flow_name, "Flow name must match after sleep");
            assert_eq!(a.seeds, b.seeds, "Seeds must match after sleep");
        }

        // Third run after another sleep
        std::thread::sleep(std::time::Duration::from_millis(50));
        let o3 = shrink_with_oracle(seq, cfg(42), balance_oracle);

        assert_eq!(o1.sequence.len(), o3.sequence.len(), "Length must match after 2nd sleep");
        for (a, b) in o1.sequence.iter().zip(o3.sequence.iter()) {
            assert_eq!(a.flow_name, b.flow_name, "Flow name must match after 2nd sleep");
            assert_eq!(a.seeds, b.seeds, "Seeds must match after 2nd sleep");
        }
    }

    #[test]
    fn bug2_different_seeds_produce_valid_results() {
        // Different RNG seeds may yield different minimal sets,
        // but both must still trigger the violation.
        let seq = vec![
            flow("deposit", &[("amount", 100)]),
            flow("deposit", &[("amount", 200)]),
            flow("deposit", &[("amount", 300)]),
            flow("deposit", &[("amount", 50)]),
            flow("deposit", &[("amount", 60)]),
            flow("check_balance", &[]),
        ];

        let oa = shrink_with_oracle(seq.clone(), cfg(42), balance_oracle);
        let ob = shrink_with_oracle(seq, cfg(9999), balance_oracle);

        let ta = balance_oracle(&oa.sequence);
        let tb = balance_oracle(&ob.sequence);
        assert!(ta.still_fails(), "seed=42 result must still fail");
        assert!(tb.still_fails(), "seed=9999 result must still fail");
    }

    // ========================================================================
    // Bug #3 — Phase 3 must not bail on len=1; must simplify seeds
    //
    // v1: `if sequence.len() <= 1 { break; }` — single-flow sequences were
    //     never simplified. `trigger(amount=10^30)` stayed at 10^30.
    //
    // v2: `can_remove` is false for len=1, but `can_simplify` is true if any
    //     seed > 0. The loop runs and reduces seeds toward 0.
    // ========================================================================

    #[test]
    fn bug3_single_flow_seed_gets_simplified() {
        // v1 would exit immediately (len <= 1). v2 simplifies amount toward 501.
        let seq = vec![flow("trigger", &[("amount", 10_000)])];
        let oracle = threshold_oracle(500);

        let outcome = shrink_with_oracle(seq, cfg(42), &oracle);

        let final_amount = outcome.sequence[0].get_seed("amount").unwrap();
        assert!(
            final_amount < 10_000,
            "Seed must be simplified from 10000. Got: {}",
            final_amount
        );
        assert!(
            final_amount > 500,
            "Seed must still exceed threshold (500). Got: {}",
            final_amount
        );
        assert!(
            outcome.stats.phase3_simplifications > 0,
            "Phase 3 must record at least 1 simplification"
        );
        assert_eq!(outcome.sequence.len(), 1, "Still exactly 1 flow");
    }

    #[test]
    fn bug3_single_flow_converges_near_boundary() {
        // With limit=5000 the shrinker should converge very close to 501.
        let seq = vec![flow("trigger", &[("amount", 10_000)])];
        let oracle = threshold_oracle(500);

        let outcome = shrink_with_oracle(seq, cfg_limit(42, 5000), &oracle);

        let final_amount = outcome.sequence[0].get_seed("amount").unwrap();
        assert!(
            final_amount <= 600,
            "Should converge near boundary (501). Got: {}",
            final_amount
        );
        assert!(
            final_amount > 500,
            "Must still exceed threshold. Got: {}",
            final_amount
        );
    }

    #[test]
    fn bug3_multi_seed_simplification() {
        // Multiple seeds on a single flow — all non-zero seeds should be reduced.
        let seq = vec![flow("multi", &[("a", 5000), ("b", 8000)])];

        // Fails if a > 100 AND b > 100
        let oracle = |seq: &[ShrinkableFlowCall]| -> ReplayTrace {
            let mut steps = Vec::new();
            let mut failing_step = None;
            for (i, call) in seq.iter().enumerate() {
                if call.is_noop() {
                    steps.push(StepOutcome::SkippedNoop);
                    continue;
                }
                let a = call.get_seed("a").unwrap_or(0);
                let b = call.get_seed("b").unwrap_or(0);
                if a > 100 && b > 100 {
                    steps.push(StepOutcome::InvariantViolation);
                    failing_step = Some(i);
                    break;
                } else {
                    steps.push(StepOutcome::Ok);
                }
            }
            ReplayTrace {
                steps,
                failing_step,
            }
        };

        let outcome = shrink_with_oracle(seq, cfg(42), oracle);

        let a = outcome.sequence[0].get_seed("a").unwrap();
        let b = outcome.sequence[0].get_seed("b").unwrap();
        assert!(a < 5000, "Seed 'a' simplified from 5000. Got: {}", a);
        assert!(b < 8000, "Seed 'b' simplified from 8000. Got: {}", b);
        assert!(
            a > 100 && b > 100,
            "Both seeds must still exceed threshold. a={}, b={}",
            a,
            b
        );
    }

    #[test]
    fn bug3_zero_threshold_converges_to_one() {
        // Threshold=0 → fails for any amount > 0.
        // Shrinker should find amount=1 (the minimal value > 0).
        let seq = vec![flow("trigger", &[("amount", 9999)])];
        let oracle = threshold_oracle(0);

        let outcome = shrink_with_oracle(seq, cfg_limit(42, 5000), &oracle);

        let final_amount = outcome.sequence[0].get_seed("amount").unwrap();
        assert!(
            final_amount <= 5,
            "Should converge to 1 (min value > 0). Got: {}",
            final_amount
        );
        assert!(
            final_amount > 0,
            "Must still exceed threshold 0. Got: {}",
            final_amount
        );
    }

    // ========================================================================
    // Edge cases
    // ========================================================================

    #[test]
    fn empty_sequence_returns_unchanged() {
        let outcome = shrink_with_oracle(
            vec![],
            cfg(42),
            |_| ReplayTrace {
                steps: vec![],
                failing_step: None,
            },
        );
        assert!(outcome.sequence.is_empty());
    }

    #[test]
    fn non_failing_sequence_returns_unchanged() {
        // 100 <= 500 → no violation → returned as-is
        let seq = vec![
            flow("deposit", &[("amount", 100)]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg(42), balance_oracle);

        assert_eq!(outcome.sequence.len(), 2);
        assert_eq!(outcome.sequence[0].flow_name, "deposit");
        assert_eq!(outcome.sequence[1].flow_name, "check_balance");
    }

    #[test]
    fn backward_compat_shrink_wrapper() {
        let seq = vec![
            flow("a", &[("x", 100)]),
            flow("b", &[("x", 200)]),
            flow("c", &[("x", 300)]),
        ];

        // Bool oracle: fails if any flow has x > 250
        let result = shrink(seq, |s| s.iter().any(|c| c.get_seed("x").unwrap_or(0) > 250));

        assert!(!result.is_empty());
        assert!(
            result.iter().any(|c| c.get_seed("x").unwrap_or(0) > 250),
            "Result must still contain a flow that triggers"
        );
    }

    // ========================================================================
    // Stats tracking
    // ========================================================================

    #[test]
    fn stats_are_populated_correctly() {
        let seq = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("withdraw", &[("amount", 99999)]),
            flow("deposit", &[("amount", 200)]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg(42), balance_oracle);

        assert_eq!(outcome.stats.initial_len, 4);
        assert!(outcome.stats.total_replays > 0);
        assert!(outcome.stats.final_len <= 4);
        assert!(outcome.stats.final_len > 0);
    }

    // ========================================================================
    // Full pipeline integration
    // ========================================================================

    #[test]
    fn full_pipeline_all_phases() {
        // Phase 1: remove reverting withdraws
        // Phase 2: compact noops
        // Phase 3: remove unnecessary deposits + simplify seeds
        let seq = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("withdraw", &[("amount", 99999)]),
            flow("withdraw", &[("amount", 88888)]),
            flow("deposit", &[("amount", 50)]),
            flow("deposit", &[("amount", 30)]),
            flow("check_balance", &[]),
        ];
        // Total deposits: 1000+50+30 = 1080 > 500

        let outcome = shrink_with_oracle(seq, cfg(42), balance_oracle);

        // Must still trigger violation
        let trace = balance_oracle(&outcome.sequence);
        assert!(trace.still_fails(), "Shrunk sequence must still fail");

        // Reverting withdraws removed
        let names: Vec<&str> = outcome
            .sequence
            .iter()
            .map(|c| c.flow_name.as_str())
            .collect();
        assert!(
            !names.contains(&"withdraw"),
            "Reverting withdraws removed. Got: {:?}",
            names
        );

        // Shorter than original
        assert!(
            outcome.sequence.len() < 6,
            "Should be shorter than 6. Got: {}",
            outcome.sequence.len()
        );
    }

    // ========================================================================
    // Gap #1 — ShrinkConfig::from_env_and_sequence determinism/override
    //
    // Verify that the hash-based seed is deterministic across calls,
    // differs for different sequences, and that the limit default works.
    // (Env var override is tested indirectly via the warning-on-bad-seed path.)
    // ========================================================================

    #[test]
    fn config_hash_is_deterministic() {
        let seq = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("check_balance", &[]),
        ];

        // Two calls with the same sequence → same config
        let c1 = ShrinkConfig::from_env_and_sequence(&seq);
        let c2 = ShrinkConfig::from_env_and_sequence(&seq);

        assert_eq!(c1.seed, c2.seed, "Same sequence must produce same seed");
        assert_eq!(c1.limit, c2.limit, "Same default limit");
        assert_eq!(c1.limit, 5000, "Default limit is 5000");
    }

    #[test]
    fn config_hash_differs_for_different_sequences() {
        let seq_a = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("check_balance", &[]),
        ];
        let seq_b = vec![
            flow("deposit", &[("amount", 999)]),
            flow("check_balance", &[]),
        ];
        let seq_c = vec![
            flow("withdraw", &[("amount", 1000)]),
            flow("check_balance", &[]),
        ];

        let ca = ShrinkConfig::from_env_and_sequence(&seq_a);
        let cb = ShrinkConfig::from_env_and_sequence(&seq_b);
        let cc = ShrinkConfig::from_env_and_sequence(&seq_c);

        assert_ne!(ca.seed, cb.seed, "Different seed values → different hash");
        assert_ne!(ca.seed, cc.seed, "Different flow names → different hash");
        assert_ne!(cb.seed, cc.seed, "All three should differ");
    }

    #[test]
    fn config_empty_sequence_is_deterministic() {
        let c1 = ShrinkConfig::from_env_and_sequence(&[]);
        let c2 = ShrinkConfig::from_env_and_sequence(&[]);
        assert_eq!(c1.seed, c2.seed);
    }

    // ========================================================================
    // Gap #2 — Phase 1 isolation (limit=0 disables phase 3)
    //
    // With limit=0, phase 3 never runs. This verifies that phase 1 behavior
    // is not masked by phase 3 cleanup.
    // ========================================================================

    #[test]
    fn phase1_isolation_revert_removed_without_phase3() {
        // Phase 3 disabled (limit=0). Only phases 1+2 run.
        let seq = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("withdraw", &[("amount", 99999)]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg_limit(42, 0), balance_oracle);
        let names: Vec<&str> = outcome
            .sequence
            .iter()
            .map(|c| c.flow_name.as_str())
            .collect();

        // Phase 1 removes the reverting withdraw
        assert!(
            !names.contains(&"withdraw"),
            "Phase 1 alone should remove revert. Got: {:?}",
            names
        );
        // Phase 2 compacts the noop
        assert_eq!(names, vec!["deposit", "check_balance"]);

        // Phase 3 stats should be zero
        assert_eq!(outcome.stats.phase3_removals, 0, "Phase 3 did not run");
        assert_eq!(outcome.stats.phase3_simplifications, 0, "Phase 3 did not run");
        assert_eq!(outcome.stats.phase1_reverts_replaced, 1);
    }

    #[test]
    fn phase1_isolation_ok_flow_preserved_without_phase3() {
        // All flows Ok in-context → phase 1 touches nothing, phase 3 disabled.
        let seq = vec![
            flow("deposit", &[("amount", 300)]),
            flow("deposit", &[("amount", 400)]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg_limit(42, 0), balance_oracle);

        // No changes from phases 1+2 (no reverts, no noops)
        assert_eq!(outcome.sequence.len(), 3, "All 3 flows preserved");
        assert_eq!(outcome.stats.phase1_reverts_replaced, 0);
        assert_eq!(outcome.stats.phase2_noops_removed, 0);
        assert_eq!(outcome.stats.phase3_removals, 0);
        assert_eq!(outcome.stats.phase3_simplifications, 0);
    }

    #[test]
    fn phase1_isolation_bad_solo_removed_without_phase3() {
        // The core Bug #1 scenario, verified with phase 3 off
        // so only phase 1 behavior is visible.
        let seq = vec![
            flow("deposit", &[("amount", 1000)]),
            flow("bad_solo", &[]),
            flow("check_balance", &[]),
        ];

        let outcome = shrink_with_oracle(seq, cfg_limit(42, 0), balance_oracle);
        let names: Vec<&str> = outcome
            .sequence
            .iter()
            .map(|c| c.flow_name.as_str())
            .collect();

        assert!(
            !names.contains(&"bad_solo"),
            "Phase 1 alone removes in-context revert. Got: {:?}",
            names
        );
        assert_eq!(names, vec!["deposit", "check_balance"]);
        assert_eq!(outcome.stats.phase1_reverts_replaced, 1);
        assert_eq!(outcome.stats.phase3_removals, 0, "Phase 3 did not run");
    }

    // ========================================================================
    // Gap #3 — build_replay_trace: ReplayResult → StepOutcome mapping
    //
    // Tests the extracted function that FlowExecutor::run_shrink_pipeline
    // delegates to. Verifies every ReplayResult variant maps correctly,
    // early-stop on violation/panic, and noop handling.
    // ========================================================================

    #[test]
    fn trace_maps_ok_correctly() {
        let seq = vec![flow("a", &[]), flow("b", &[])];
        let trace = super::super::build_replay_trace(&seq, |_| ReplayResult::Ok);

        assert_eq!(trace.steps.len(), 2);
        assert_eq!(trace.steps[0], StepOutcome::Ok);
        assert_eq!(trace.steps[1], StepOutcome::Ok);
        assert_eq!(trace.failing_step, None);
        assert!(!trace.still_fails());
    }

    #[test]
    fn trace_maps_allowed_error() {
        let seq = vec![flow("a", &[])];
        let trace = super::super::build_replay_trace(&seq, |_| {
            ReplayResult::AllowedError("expected".into())
        });

        assert_eq!(trace.steps[0], StepOutcome::AllowedError);
        assert_eq!(trace.failing_step, None);
        assert!(!trace.still_fails());
    }

    #[test]
    fn trace_maps_unexpected_error() {
        let seq = vec![flow("a", &[])];
        let trace = super::super::build_replay_trace(&seq, |_| {
            ReplayResult::UnexpectedError("oops".into())
        });

        assert_eq!(trace.steps[0], StepOutcome::UnexpectedError);
        assert_eq!(trace.failing_step, None);
        // UnexpectedError is NOT a violation in our policy
        assert!(!trace.still_fails());
    }

    #[test]
    fn trace_maps_invariant_violation_and_stops() {
        let seq = vec![flow("a", &[]), flow("b", &[]), flow("c", &[])];
        let mut call_count = 0;
        let trace = super::super::build_replay_trace(&seq, |_| {
            call_count += 1;
            if call_count == 2 {
                ReplayResult::InvariantViolation("balance > 500".into())
            } else {
                ReplayResult::Ok
            }
        });

        assert_eq!(trace.steps.len(), 3);
        assert_eq!(trace.steps[0], StepOutcome::Ok);
        assert_eq!(trace.steps[1], StepOutcome::InvariantViolation);
        assert_eq!(trace.steps[2], StepOutcome::Unreached);
        assert_eq!(trace.failing_step, Some(1));
        assert!(trace.still_fails());
        assert_eq!(call_count, 2, "Should not call replay_fn for step after violation");
    }

    #[test]
    fn trace_catches_panic_and_stops() {
        let seq = vec![flow("a", &[]), flow("b", &[]), flow("c", &[])];
        let mut call_count = 0;
        let trace = super::super::build_replay_trace(&seq, |_| {
            call_count += 1;
            if call_count == 2 {
                panic!("simulated panic in replay");
            }
            ReplayResult::Ok
        });

        assert_eq!(trace.steps.len(), 3);
        assert_eq!(trace.steps[0], StepOutcome::Ok);
        assert_eq!(trace.steps[1], StepOutcome::Panic);
        assert_eq!(trace.steps[2], StepOutcome::Unreached);
        assert_eq!(trace.failing_step, Some(1));
        assert!(trace.still_fails());
        assert_eq!(call_count, 2, "Should not call replay_fn after panic");
    }

    #[test]
    fn trace_skips_noops() {
        let seq = vec![
            flow("a", &[]),
            ShrinkableFlowCall::noop(),
            flow("b", &[]),
        ];
        let mut call_count = 0;
        let trace = super::super::build_replay_trace(&seq, |_| {
            call_count += 1;
            ReplayResult::Ok
        });

        assert_eq!(trace.steps.len(), 3);
        assert_eq!(trace.steps[0], StepOutcome::Ok);
        assert_eq!(trace.steps[1], StepOutcome::SkippedNoop);
        assert_eq!(trace.steps[2], StepOutcome::Ok);
        assert_eq!(call_count, 2, "Noop should not invoke replay_fn");
        assert_eq!(trace.failing_step, None);
    }

    #[test]
    fn trace_empty_sequence() {
        let trace = super::super::build_replay_trace(&[], |_| ReplayResult::Ok);
        assert!(trace.steps.is_empty());
        assert_eq!(trace.failing_step, None);
        assert!(!trace.still_fails());
    }

    #[test]
    fn trace_violation_at_first_step() {
        let seq = vec![flow("a", &[]), flow("b", &[])];
        let trace = super::super::build_replay_trace(&seq, |_| {
            ReplayResult::InvariantViolation("immediate".into())
        });

        assert_eq!(trace.steps.len(), 2);
        assert_eq!(trace.steps[0], StepOutcome::InvariantViolation);
        assert_eq!(trace.steps[1], StepOutcome::Unreached);
        assert_eq!(trace.failing_step, Some(0));
    }

    #[test]
    fn trace_violation_at_last_step() {
        let seq = vec![flow("a", &[]), flow("b", &[])];
        let mut call_count = 0;
        let trace = super::super::build_replay_trace(&seq, |_| {
            call_count += 1;
            if call_count == 2 {
                ReplayResult::InvariantViolation("last step".into())
            } else {
                ReplayResult::Ok
            }
        });

        assert_eq!(trace.steps.len(), 2);
        assert_eq!(trace.steps[0], StepOutcome::Ok);
        assert_eq!(trace.steps[1], StepOutcome::InvariantViolation);
        assert_eq!(trace.failing_step, Some(1));
        // No Unreached — violation at last step means no remaining steps
    }
}
