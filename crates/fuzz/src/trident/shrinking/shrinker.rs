//! 3-phase Echidna-style shrinker
//!
//! Phase 1: Remove reverts — replace individually-failing flows with noop
//! Phase 2: Remove useless noops — compact the sequence
//! Phase 3: Shorten/simplify — randomly remove flows or reduce seed values
//!
//! The `still_fails` closure is provided by the harness — it replays a sequence
//! on a fresh instance and returns whether the property violation still triggers.

use super::ShrinkableFlowCall;

/// Run the 3-phase shrinking algorithm.
/// `still_fails` is a harness-provided closure that replays a sequence and
/// returns `true` if the property violation still triggers.
pub fn shrink(
    sequence: Vec<ShrinkableFlowCall>,
    still_fails: impl Fn(&[ShrinkableFlowCall]) -> bool,
) -> Vec<ShrinkableFlowCall> {
    let shrink_limit: usize = std::env::var("TRIDENT_SHRINK_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);

    eprintln!(
        "\n[SHRINK] Starting shrink with {} flows, limit={}",
        sequence.len(),
        shrink_limit
    );

    // Verify the original sequence still fails
    if !still_fails(&sequence) {
        eprintln!("[SHRINK] Original sequence no longer fails — skipping shrink");
        return sequence;
    }

    let mut seq = sequence;

    // Phase 1: Remove reverts
    seq = phase1_remove_reverts(seq, &still_fails);
    eprintln!(
        "[SHRINK] After phase 1 (remove reverts): {} flows",
        seq.len()
    );

    // Phase 2: Remove useless noops
    seq = phase2_remove_noops(seq, &still_fails);
    eprintln!(
        "[SHRINK] After phase 2 (remove noops): {} flows",
        seq.len()
    );

    // Phase 3: Shorten/simplify
    seq = phase3_shrink_seq(seq, shrink_limit, &still_fails);
    eprintln!(
        "[SHRINK] After phase 3 (shrink seq): {} flows",
        seq.len()
    );

    seq
}

/// Phase 1: Replay each flow individually on fresh state.
/// If it fails on its own, it's a revert — replace with noop.
fn phase1_remove_reverts(
    mut sequence: Vec<ShrinkableFlowCall>,
    still_fails: &impl Fn(&[ShrinkableFlowCall]) -> bool,
) -> Vec<ShrinkableFlowCall> {
    for i in 0..sequence.len() {
        if sequence[i].is_noop() {
            continue;
        }

        // Test this flow in isolation
        let solo = vec![sequence[i].clone()];
        let solo_fails = still_fails(&solo);

        // If the solo call itself triggers the violation, it's not a revert — keep it
        if solo_fails {
            continue;
        }

        // Try replacing with noop
        let original = sequence[i].clone();
        sequence[i] = ShrinkableFlowCall::noop();

        // Verify the sequence still fails without this flow
        if !still_fails(&sequence) {
            // Revert — this flow was needed
            sequence[i] = original;
        }
    }

    sequence
}

/// Phase 2: Remove all noop entries. If the shorter sequence still fails, keep it.
fn phase2_remove_noops(
    sequence: Vec<ShrinkableFlowCall>,
    still_fails: &impl Fn(&[ShrinkableFlowCall]) -> bool,
) -> Vec<ShrinkableFlowCall> {
    let compacted: Vec<ShrinkableFlowCall> = sequence
        .iter()
        .filter(|c| !c.is_noop())
        .cloned()
        .collect();

    if compacted.is_empty() {
        return sequence;
    }

    if still_fails(&compacted) {
        compacted
    } else {
        sequence
    }
}

/// Phase 3: Randomly shorten or simplify the sequence.
/// - Shorten (50%): Remove a random flow
/// - Simplify (50%): Reduce a random seed value toward 0
fn phase3_shrink_seq(
    mut sequence: Vec<ShrinkableFlowCall>,
    limit: usize,
    still_fails: &impl Fn(&[ShrinkableFlowCall]) -> bool,
) -> Vec<ShrinkableFlowCall> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    // Simple PRNG seeded from the sequence length + time
    let mut rng_state: u64 = {
        let mut h = DefaultHasher::new();
        sequence.len().hash(&mut h);
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .hash(&mut h);
        h.finish()
    };

    let mut no_progress = 0;
    let early_stop = limit / 5; // Stop early if no progress for 20% of limit

    for iteration in 0..limit {
        if sequence.len() <= 1 {
            break;
        }
        if no_progress >= early_stop {
            eprintln!(
                "[SHRINK] Phase 3: no progress for {} iterations, stopping early at iteration {}",
                early_stop, iteration
            );
            break;
        }

        // Advance PRNG
        rng_state = rng_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let coin = (rng_state >> 33) % 2;

        if coin == 0 {
            // Shorten: remove a random flow
            rng_state = rng_state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let idx = ((rng_state >> 33) as usize) % sequence.len();

            let mut candidate = sequence.clone();
            candidate.remove(idx);

            if still_fails(&candidate) {
                sequence = candidate;
                no_progress = 0;
                eprintln!(
                    "[SHRINK] Phase 3 iter {}: shortened to {} flows",
                    iteration,
                    sequence.len()
                );
            } else {
                no_progress += 1;
            }
        } else {
            // Simplify: pick a random flow, pick a random seed, reduce its value
            rng_state = rng_state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let flow_idx = ((rng_state >> 33) as usize) % sequence.len();

            if sequence[flow_idx].seeds.is_empty() || sequence[flow_idx].is_noop() {
                no_progress += 1;
                continue;
            }

            rng_state = rng_state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let seed_idx = ((rng_state >> 33) as usize) % sequence[flow_idx].seeds.len();

            let seed_name = sequence[flow_idx].seeds[seed_idx].0.clone();
            let current_val = sequence[flow_idx].seeds[seed_idx].1;
            if current_val == 0 {
                no_progress += 1;
                continue;
            }

            // Echidna's "lower": pick random in [0, current], then coin-flip with 0
            rng_state = rng_state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let lower = ((rng_state >> 33) % (current_val + 1)) as u64;
            rng_state = rng_state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let new_val = if (rng_state >> 33) % 2 == 0 {
                lower
            } else {
                0
            };

            if new_val == current_val {
                no_progress += 1;
                continue;
            }

            let mut candidate = sequence.clone();
            candidate[flow_idx] = candidate[flow_idx].with_seed(&seed_name, new_val);

            if still_fails(&candidate) {
                let flow_name = candidate[flow_idx].flow_name.clone();
                sequence = candidate;
                no_progress = 0;
                eprintln!(
                    "[SHRINK] Phase 3 iter {}: simplified seed {}={} -> {} in flow {}",
                    iteration, seed_name, current_val, new_val, flow_name
                );
            } else {
                no_progress += 1;
            }
        }
    }

    sequence
}
