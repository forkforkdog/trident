use rand::distributions::uniform::SampleRange;
use rand::distributions::uniform::SampleUniform;
use rand::distributions::Alphanumeric;
use rand::distributions::Distribution;

use rand::rngs::SmallRng;
use rand::Rng;
use rand::RngCore;
use rand::SeedableRng;
use sha2::Digest;
use sha2::Sha256;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::Keypair;
use solana_sdk::signer::Signer;

pub struct TridentRng {
    seed: [u8; 32],
    rng: SmallRng,
}

impl Default for TridentRng {
    fn default() -> Self {
        Self {
            seed: [0; 32],
            rng: SmallRng::from_seed([0; 32]),
        }
    }
}

impl TridentRng {
    pub(crate) fn set_master_seed_for_debug(&mut self, seed: [u8; 32]) {
        self.seed = seed;
        self.rng = SmallRng::from_seed(self.seed);
    }

    pub(crate) fn get_seed(&self) -> [u8; 32] {
        self.seed
    }

    pub(crate) fn gen_range<T, R>(&mut self, range: R) -> T
    where
        T: SampleUniform,
        R: SampleRange<T>,
    {
        self.rng.gen_range(range)
    }

    pub(crate) fn gen_string(&mut self, length: usize) -> String {
        Alphanumeric
            .sample_iter(&mut self.rng)
            .take(length)
            .map(char::from)
            .collect()
    }

    pub(crate) fn gen_pubkey(&mut self) -> Pubkey {
        let mut bytes = [0; 32];
        self.rng.fill_bytes(&mut bytes);
        solana_sdk::signer::keypair::Keypair::new_from_array(bytes).pubkey()
    }

    pub(crate) fn gen_keypair(&mut self) -> Keypair {
        let mut bytes = [0; 32];
        self.rng.fill_bytes(&mut bytes);
        solana_sdk::signer::keypair::Keypair::new_from_array(bytes)
    }

    pub(crate) fn fill_bytes(&mut self, bytes: &mut [u8]) {
        self.rng.fill_bytes(bytes);
    }

    pub(crate) fn gen_bool(&mut self) -> bool {
        self.rng.gen_bool(0.5)
    }

    pub(crate) fn set_seed(&mut self, seed: [u8; 32]) {
        self.seed = seed;
        self.rng = SmallRng::from_seed(seed);
    }

    /// Derive deterministic per-iteration seed from master seed, optional thread id, and iteration.
    /// Single-threaded: thread_id = None. Parallel: thread_id = Some(t).
    pub(crate) fn derive_seed(
        master: [u8; 32],
        thread_id: Option<usize>,
        iteration: u64,
    ) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(master);
        if let Some(tid) = thread_id {
            hasher.update(tid.to_le_bytes());
        }
        hasher.update(iteration.to_le_bytes());
        hasher.finalize().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_inputs_same_seed() {
        let master = [42u8; 32];
        assert_eq!(
            TridentRng::derive_seed(master, None, 5),
            TridentRng::derive_seed(master, None, 5),
        );
    }

    #[test]
    fn different_iteration_different_seed() {
        let master = [42u8; 32];
        assert_ne!(
            TridentRng::derive_seed(master, None, 0),
            TridentRng::derive_seed(master, None, 1),
        );
    }

    #[test]
    fn different_thread_different_seed() {
        let master = [42u8; 32];
        assert_ne!(
            TridentRng::derive_seed(master, Some(0), 5),
            TridentRng::derive_seed(master, Some(1), 5),
        );
    }

    #[test]
    fn single_thread_none_differs_from_thread_zero() {
        let master = [42u8; 32];
        assert_ne!(
            TridentRng::derive_seed(master, None, 5),
            TridentRng::derive_seed(master, Some(0), 5),
        );
    }

    #[test]
    fn different_master_different_seed() {
        assert_ne!(
            TridentRng::derive_seed([1u8; 32], None, 0),
            TridentRng::derive_seed([2u8; 32], None, 0),
        );
    }
}
