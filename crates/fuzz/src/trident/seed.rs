use trident_fuzz_metrics::TridentFuzzingData;

use trident_fuzz_metrics::types::Seed;

use crate::trident::Trident;
use crate::trident_rng::TridentRng;

impl Trident {
    pub(crate) fn set_master_seed_for_debug(&mut self, seed: Seed) {
        self.rng.set_master_seed_for_debug(seed);
        self.fuzzing_data.add_master_seed(&hex::encode(seed));
    }

    /// Derive and set a deterministic per-iteration seed.
    /// Single entry point used by both single-threaded and parallel paths.
    pub(crate) fn set_derived_seed(
        &mut self,
        master_seed: Seed,
        thread_id: Option<usize>,
        iteration: u64,
    ) {
        let derived = TridentRng::derive_seed(master_seed, thread_id, iteration);
        self.rng.set_seed(derived);
        self.fuzzing_data.add_master_seed(&hex::encode(master_seed));
    }

    pub(crate) fn get_fuzzing_data(&self) -> TridentFuzzingData {
        self.fuzzing_data.clone()
    }

    pub(crate) fn get_current_seed(&self) -> Seed {
        self.rng.get_seed()
    }
}
