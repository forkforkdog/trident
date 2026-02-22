//! Property registry — Echidna-style per-property lifecycle tracking.
//!
//! Each property progresses: first failure → Large (unshrunk) → Solved (shrunk).
//! The registry gates shrink decisions based on `ReshrinkPolicy` and tracks
//! the best-known reproducer cost per property.
//!
//! On initialization, scans `.fuzz-artifacts/shrunk/` for existing `{property_key}.json`
//! files and seeds the registry with their cost. This gives cross-restart awareness.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::env;
use std::fs;

use super::ShrinkableFlowCall;

/// Reproducer cost — (len, seed_sum) with lexicographic comparison.
/// Shorter sequences win; at equal length, simpler (lower seed_sum) wins.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReproducerCost {
    pub len: usize,
    pub seed_sum: u64,
}

impl ReproducerCost {
    /// Compute cost from a sequence. Uses saturating_add for seed_sum.
    pub fn from_sequence(seq: &[ShrinkableFlowCall]) -> Self {
        let len = seq.iter().filter(|c| !c.is_noop()).count();
        let seed_sum = seq
            .iter()
            .filter(|c| !c.is_noop())
            .flat_map(|c| c.seeds.iter().map(|(_, v)| *v))
            .fold(0u64, |acc, v| acc.saturating_add(v));
        Self { len, seed_sum }
    }
}

/// Per-property lifecycle state.
#[derive(Debug, Clone)]
enum PropertyState {
    /// First failure recorded, not yet shrunk.
    Large {
        best_cost: ReproducerCost,
        in_progress: bool,
    },
    /// Shrunk reproducer exists.
    Solved {
        best_cost: ReproducerCost,
        in_progress: bool,
    },
}

impl PropertyState {
    fn best_cost(&self) -> &ReproducerCost {
        match self {
            PropertyState::Large { best_cost, .. } => best_cost,
            PropertyState::Solved { best_cost, .. } => best_cost,
        }
    }

    fn in_progress(&self) -> bool {
        match self {
            PropertyState::Large { in_progress, .. } => *in_progress,
            PropertyState::Solved { in_progress, .. } => *in_progress,
        }
    }

    fn set_in_progress(&mut self, val: bool) {
        match self {
            PropertyState::Large { in_progress, .. } => *in_progress = val,
            PropertyState::Solved { in_progress, .. } => *in_progress = val,
        }
    }
}

/// What to do when a property violation is detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShrinkDecision {
    /// Already have equal/better reproducer — do nothing.
    Skip,
    /// First failure or better unshrunk — save unshrunk artifact + run shrink.
    SaveUnshrunkAndShrink,
    /// Re-shrink without overwriting unshrunk (policy=always, same/worse unshrunk).
    ShrinkOnly,
}

/// Policy controlling when to re-shrink a property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReshrinkPolicy {
    /// Shrink only on first failure per property (default).
    First,
    /// Re-shrink if new unshrunk is strictly shorter/simpler.
    Shorter,
    /// Re-shrink every time (old behavior).
    Always,
}

impl ReshrinkPolicy {
    fn from_env() -> Self {
        match env::var("TRIDENT_RESHRINK_POLICY").as_deref() {
            Ok("first") => Self::First,
            Ok("always") => Self::Always,
            _ => Self::Shorter,
        }
    }
}

/// RAII guard that releases the in_progress flag on drop.
/// Returned by `on_failure()` when the decision involves shrinking.
pub struct ShrinkLease {
    registry: &'static PropertyRegistry,
    key: String,
}

impl Drop for ShrinkLease {
    fn drop(&mut self) {
        self.registry.release(&self.key);
    }
}

/// Per-property lifecycle registry with disk-seeded initialization.
pub struct PropertyRegistry {
    state: Mutex<HashMap<String, PropertyState>>,
    policy: ReshrinkPolicy,
}

impl PropertyRegistry {
    /// Create registry, seeded from existing shrunk artifacts on disk.
    pub fn new_seeded(shrunk_dir: &str) -> Self {
        Self::new_seeded_with_policy(shrunk_dir, ReshrinkPolicy::from_env())
    }

    /// Create registry with explicit policy (for testing).
    pub fn new_seeded_with_policy(shrunk_dir: &str, policy: ReshrinkPolicy) -> Self {
        let mut map = HashMap::new();

        if let Ok(entries) = fs::read_dir(shrunk_dir) {
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                if path.extension().map_or(true, |ext| ext != "json") {
                    continue;
                }
                let key = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                if key.is_empty() {
                    continue;
                }

                let cost = Self::parse_cost_from_file(&path);
                map.insert(
                    key,
                    PropertyState::Solved {
                        best_cost: cost,
                        in_progress: false,
                    },
                );
            }
        }

        Self {
            state: Mutex::new(map),
            policy,
        }
    }

    /// Parse reproducer cost from a JSON file.
    /// Falls back to conservative cost if parsing fails.
    fn parse_cost_from_file(path: &std::path::Path) -> ReproducerCost {
        let content = match fs::read_to_string(path) {
            Ok(c) => c,
            Err(_) => {
                return ReproducerCost {
                    len: usize::MAX,
                    seed_sum: u64::MAX,
                }
            }
        };

        // Try to parse the sequence from the JSON
        #[derive(serde::Deserialize)]
        struct ReproFile {
            #[serde(default)]
            flow_count: usize,
            #[serde(default)]
            sequence: Vec<ShrinkableFlowCall>,
        }

        match serde_json::from_str::<ReproFile>(&content) {
            Ok(repro) if !repro.sequence.is_empty() => {
                ReproducerCost::from_sequence(&repro.sequence)
            }
            Ok(repro) if repro.flow_count > 0 => ReproducerCost {
                len: repro.flow_count,
                seed_sum: u64::MAX,
            },
            _ => ReproducerCost {
                len: usize::MAX,
                seed_sum: u64::MAX,
            },
        }
    }

    /// Called on property violation. Returns (decision, optional lease).
    /// Lease is RAII guard — auto-releases in_progress on drop (panic-safe).
    pub fn on_failure(
        &'static self,
        key: &str,
        cost: &ReproducerCost,
    ) -> (ShrinkDecision, Option<ShrinkLease>) {
        let mut map = self.state.lock().unwrap();

        if let Some(state) = map.get_mut(key) {
            // Concurrent guard: skip if another thread is already shrinking this property
            if state.in_progress() {
                return (ShrinkDecision::Skip, None);
            }

            let best = state.best_cost().clone();
            let decision = match self.policy {
                ReshrinkPolicy::First => ShrinkDecision::Skip,
                ReshrinkPolicy::Shorter => {
                    if cost < &best {
                        ShrinkDecision::SaveUnshrunkAndShrink
                    } else {
                        ShrinkDecision::Skip
                    }
                }
                ReshrinkPolicy::Always => {
                    if cost < &best {
                        ShrinkDecision::SaveUnshrunkAndShrink
                    } else {
                        ShrinkDecision::ShrinkOnly
                    }
                }
            };

            if decision != ShrinkDecision::Skip {
                state.set_in_progress(true);
                let lease = ShrinkLease {
                    registry: self,
                    key: key.to_string(),
                };
                (decision, Some(lease))
            } else {
                (ShrinkDecision::Skip, None)
            }
        } else {
            // First failure for this property
            map.insert(
                key.to_string(),
                PropertyState::Large {
                    best_cost: cost.clone(),
                    in_progress: true,
                },
            );
            let lease = ShrinkLease {
                registry: self,
                key: key.to_string(),
            };
            (ShrinkDecision::SaveUnshrunkAndShrink, Some(lease))
        }
    }

    /// Called after shrinking completes. Returns true if result should be saved.
    /// Transitions Large → Solved on first successful save.
    /// Updates best_cost monotonically (only if new cost is strictly better).
    pub fn on_shrink_complete(&self, key: &str, cost: &ReproducerCost) -> bool {
        let mut map = self.state.lock().unwrap();

        if let Some(state) = map.get_mut(key) {
            let should_save = cost < state.best_cost();
            if should_save {
                *state = PropertyState::Solved {
                    best_cost: cost.clone(),
                    in_progress: state.in_progress(),
                };
            } else {
                // Transition Large → Solved even if cost isn't better (shrinking was attempted)
                match state {
                    PropertyState::Large {
                        best_cost,
                        in_progress,
                    } => {
                        *state = PropertyState::Solved {
                            best_cost: best_cost.clone(),
                            in_progress: *in_progress,
                        };
                    }
                    _ => {}
                }
            }
            should_save
        } else {
            false
        }
    }

    /// Release the in_progress flag for a property (called by ShrinkLease::drop).
    fn release(&self, key: &str) {
        let mut map = self.state.lock().unwrap();
        if let Some(state) = map.get_mut(key) {
            state.set_in_progress(false);
        }
    }
}

/// Lazily-initialized global registry, seeded from disk artifacts.
pub fn global_registry() -> &'static PropertyRegistry {
    static REGISTRY: OnceLock<PropertyRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| PropertyRegistry::new_seeded(".fuzz-artifacts/shrunk"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    // Helper to create a registry with explicit policy (no disk seeding)
    fn empty_registry(policy: ReshrinkPolicy) -> &'static PropertyRegistry {
        let reg = PropertyRegistry {
            state: Mutex::new(HashMap::new()),
            policy,
        };
        Box::leak(Box::new(reg))
    }

    fn cost(len: usize, seed_sum: u64) -> ReproducerCost {
        ReproducerCost { len, seed_sum }
    }

    // ========================================================================
    // ReproducerCost
    // ========================================================================

    #[test]
    fn cost_comparison_len_wins() {
        assert!(cost(3, 100) < cost(4, 50), "(3, 100) < (4, 50) — shorter wins");
    }

    #[test]
    fn cost_comparison_seed_sum_tiebreaker() {
        assert!(cost(3, 50) < cost(3, 100), "(3, 50) < (3, 100) — simpler wins");
    }

    #[test]
    fn cost_comparison_equal() {
        assert_eq!(cost(3, 50), cost(3, 50));
    }

    #[test]
    fn cost_from_sequence_basic() {
        let seq = vec![
            ShrinkableFlowCall::new("a", vec![("x", 10), ("y", 20)]),
            ShrinkableFlowCall::new("b", vec![("z", 30)]),
        ];
        let c = ReproducerCost::from_sequence(&seq);
        assert_eq!(c.len, 2);
        assert_eq!(c.seed_sum, 60);
    }

    #[test]
    fn cost_from_sequence_skips_noops() {
        let seq = vec![
            ShrinkableFlowCall::new("a", vec![("x", 10)]),
            ShrinkableFlowCall::noop(),
            ShrinkableFlowCall::new("b", vec![("y", 20)]),
        ];
        let c = ReproducerCost::from_sequence(&seq);
        assert_eq!(c.len, 2);
        assert_eq!(c.seed_sum, 30);
    }

    #[test]
    fn cost_seed_sum_saturating() {
        let seq = vec![
            ShrinkableFlowCall::new("a", vec![("x", u64::MAX)]),
            ShrinkableFlowCall::new("b", vec![("y", 1)]),
        ];
        let c = ReproducerCost::from_sequence(&seq);
        assert_eq!(c.seed_sum, u64::MAX, "Should saturate, not overflow");
    }

    // ========================================================================
    // ShrinkDecision — new key
    // ========================================================================

    #[test]
    fn new_key_returns_save_and_shrink() {
        let reg = empty_registry(ReshrinkPolicy::First);
        let (decision, lease) = reg.on_failure("prop_a", &cost(5, 100));
        assert_eq!(decision, ShrinkDecision::SaveUnshrunkAndShrink);
        assert!(lease.is_some());
    }

    // ========================================================================
    // ShrinkDecision — policy: First
    // ========================================================================

    #[test]
    fn policy_first_skips_after_first() {
        let reg = empty_registry(ReshrinkPolicy::First);
        let (d1, lease1) = reg.on_failure("prop_a", &cost(5, 100));
        assert_eq!(d1, ShrinkDecision::SaveUnshrunkAndShrink);
        drop(lease1); // Release in_progress

        let (d2, lease2) = reg.on_failure("prop_a", &cost(3, 50));
        assert_eq!(d2, ShrinkDecision::Skip, "First policy should skip after first");
        assert!(lease2.is_none());
    }

    #[test]
    fn policy_first_skips_even_with_better_cost() {
        let reg = empty_registry(ReshrinkPolicy::First);
        let (_d1, lease1) = reg.on_failure("prop_a", &cost(10, 1000));
        drop(lease1);

        let (d2, _) = reg.on_failure("prop_a", &cost(1, 1));
        assert_eq!(d2, ShrinkDecision::Skip);
    }

    // ========================================================================
    // ShrinkDecision — policy: Shorter
    // ========================================================================

    #[test]
    fn policy_shorter_reshrinks_if_better() {
        let reg = empty_registry(ReshrinkPolicy::Shorter);
        let (_, lease1) = reg.on_failure("prop_a", &cost(10, 1000));
        drop(lease1);

        let (d2, lease2) = reg.on_failure("prop_a", &cost(5, 500));
        assert_eq!(d2, ShrinkDecision::SaveUnshrunkAndShrink);
        assert!(lease2.is_some());
    }

    #[test]
    fn policy_shorter_skips_if_worse() {
        let reg = empty_registry(ReshrinkPolicy::Shorter);
        let (_, lease1) = reg.on_failure("prop_a", &cost(5, 100));
        drop(lease1);

        let (d2, _) = reg.on_failure("prop_a", &cost(10, 200));
        assert_eq!(d2, ShrinkDecision::Skip);
    }

    #[test]
    fn policy_shorter_skips_if_equal() {
        let reg = empty_registry(ReshrinkPolicy::Shorter);
        let (_, lease1) = reg.on_failure("prop_a", &cost(5, 100));
        drop(lease1);

        let (d2, _) = reg.on_failure("prop_a", &cost(5, 100));
        assert_eq!(d2, ShrinkDecision::Skip);
    }

    // ========================================================================
    // ShrinkDecision — policy: Always
    // ========================================================================

    #[test]
    fn policy_always_reshrinks_with_better() {
        let reg = empty_registry(ReshrinkPolicy::Always);
        let (_, lease1) = reg.on_failure("prop_a", &cost(10, 1000));
        drop(lease1);

        let (d2, lease2) = reg.on_failure("prop_a", &cost(5, 500));
        assert_eq!(d2, ShrinkDecision::SaveUnshrunkAndShrink);
        assert!(lease2.is_some());
    }

    #[test]
    fn policy_always_shrink_only_with_same_cost() {
        let reg = empty_registry(ReshrinkPolicy::Always);
        let (_, lease1) = reg.on_failure("prop_a", &cost(5, 100));
        drop(lease1);

        let (d2, lease2) = reg.on_failure("prop_a", &cost(5, 100));
        assert_eq!(d2, ShrinkDecision::ShrinkOnly);
        assert!(lease2.is_some());
    }

    #[test]
    fn policy_always_shrink_only_with_worse_cost() {
        let reg = empty_registry(ReshrinkPolicy::Always);
        let (_, lease1) = reg.on_failure("prop_a", &cost(5, 100));
        drop(lease1);

        let (d2, lease2) = reg.on_failure("prop_a", &cost(10, 200));
        assert_eq!(d2, ShrinkDecision::ShrinkOnly);
        assert!(lease2.is_some());
    }

    // ========================================================================
    // Concurrent guard
    // ========================================================================

    #[test]
    fn concurrent_guard_skips_when_in_progress() {
        let reg = empty_registry(ReshrinkPolicy::Always);
        let (d1, lease1) = reg.on_failure("prop_a", &cost(5, 100));
        assert_eq!(d1, ShrinkDecision::SaveUnshrunkAndShrink);

        // Don't drop lease1 — simulate another thread hitting same property
        let (d2, lease2) = reg.on_failure("prop_a", &cost(3, 50));
        assert_eq!(d2, ShrinkDecision::Skip, "Should skip when in_progress");
        assert!(lease2.is_none());

        drop(lease1); // Release

        // Now it should work
        let (d3, _lease3) = reg.on_failure("prop_a", &cost(3, 50));
        assert_eq!(d3, ShrinkDecision::SaveUnshrunkAndShrink, "Should work after release");
    }

    #[test]
    fn lease_drop_releases_in_progress() {
        let reg = empty_registry(ReshrinkPolicy::Always);
        {
            let (_, _lease) = reg.on_failure("prop_a", &cost(5, 100));
            // _lease drops here
        }
        // After drop, should be available
        let (d, _) = reg.on_failure("prop_a", &cost(5, 100));
        assert_ne!(d, ShrinkDecision::Skip, "Should be available after lease drop");
    }

    // ========================================================================
    // on_shrink_complete
    // ========================================================================

    #[test]
    fn on_shrink_complete_saves_if_better() {
        let reg = empty_registry(ReshrinkPolicy::First);
        let (_, lease) = reg.on_failure("prop_a", &cost(10, 1000));
        let should_save = reg.on_shrink_complete("prop_a", &cost(3, 50));
        assert!(should_save, "Should save if shrunk is better than unshrunk");
        drop(lease);
    }

    #[test]
    fn on_shrink_complete_rejects_if_worse() {
        let reg = empty_registry(ReshrinkPolicy::First);
        let (_, lease) = reg.on_failure("prop_a", &cost(3, 50));
        let should_save = reg.on_shrink_complete("prop_a", &cost(10, 1000));
        assert!(!should_save, "Should not save if shrunk is worse");
        drop(lease);
    }

    #[test]
    fn on_shrink_complete_transitions_large_to_solved() {
        let reg = empty_registry(ReshrinkPolicy::Shorter);
        let (_, lease) = reg.on_failure("prop_a", &cost(10, 1000));
        reg.on_shrink_complete("prop_a", &cost(5, 500));
        drop(lease);

        // After completion with policy=shorter, a better cost should still trigger
        let (d, _) = reg.on_failure("prop_a", &cost(3, 100));
        assert_eq!(d, ShrinkDecision::SaveUnshrunkAndShrink, "Should re-shrink with better cost");
    }

    // ========================================================================
    // Disk seeding
    // ========================================================================

    #[test]
    fn disk_seeding_parses_existing_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_str().unwrap();

        // Write a valid reproducer JSON
        let json = r#"{
            "error": "test",
            "flow_count": 2,
            "sequence": [
                {"flow_name": "deposit", "seeds": [["amount", 100]]},
                {"flow_name": "check", "seeds": []}
            ]
        }"#;
        let path = dir.path().join("balance_0_limit.json");
        let mut f = fs::File::create(&path).unwrap();
        f.write_all(json.as_bytes()).unwrap();

        let reg = Box::leak(Box::new(PropertyRegistry::new_seeded_with_policy(
            dir_path,
            ReshrinkPolicy::First,
        )));

        // Should skip since it's already Solved from disk
        let (d, _) = reg.on_failure("balance_0_limit", &cost(5, 500));
        assert_eq!(d, ShrinkDecision::Skip, "Disk-seeded property should be Solved");
    }

    #[test]
    fn disk_seeding_fallback_on_malformed_json() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_str().unwrap();

        // Write malformed JSON
        let path = dir.path().join("bad_prop.json");
        let mut f = fs::File::create(&path).unwrap();
        f.write_all(b"not json at all").unwrap();

        let reg = Box::leak(Box::new(PropertyRegistry::new_seeded_with_policy(
            dir_path,
            ReshrinkPolicy::Shorter,
        )));

        // Should use conservative cost (1, u64::MAX) — any real cost is better
        let (d, _) = reg.on_failure("bad_prop", &cost(5, 500));
        assert_eq!(d, ShrinkDecision::SaveUnshrunkAndShrink, "Real cost should beat conservative fallback");
    }

    #[test]
    fn disk_seeding_ignores_non_json_files() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_str().unwrap();

        let path = dir.path().join("readme.txt");
        fs::write(&path, "not a reproducer").unwrap();

        let reg = Box::leak(Box::new(PropertyRegistry::new_seeded_with_policy(
            dir_path,
            ReshrinkPolicy::First,
        )));

        // "readme" should not be in the registry
        let (d, _) = reg.on_failure("readme", &cost(5, 100));
        assert_eq!(d, ShrinkDecision::SaveUnshrunkAndShrink, "Non-JSON files should be ignored");
    }

    // ========================================================================
    // Multiple properties are independent
    // ========================================================================

    #[test]
    fn different_properties_independent() {
        let reg = empty_registry(ReshrinkPolicy::First);
        let (d1, lease1) = reg.on_failure("prop_a", &cost(5, 100));
        assert_eq!(d1, ShrinkDecision::SaveUnshrunkAndShrink);
        drop(lease1);

        let (d2, lease2) = reg.on_failure("prop_b", &cost(10, 200));
        assert_eq!(d2, ShrinkDecision::SaveUnshrunkAndShrink, "Different property should be independent");
        drop(lease2);

        // prop_a should still be Skip (first policy)
        let (d3, _) = reg.on_failure("prop_a", &cost(3, 50));
        assert_eq!(d3, ShrinkDecision::Skip);
    }
}
