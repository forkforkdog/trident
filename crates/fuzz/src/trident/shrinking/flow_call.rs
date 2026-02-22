//! ShrinkableFlowCall - Generic flow call recording for shrinking
//!
//! Records the flow name and all random seeds used during a flow call,
//! enabling deterministic replay and Echidna-style sequence shrinking.

use serde::{Serialize, Deserialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShrinkableFlowCall {
    pub flow_name: String,
    pub seeds: Vec<(String, u64)>,
}

impl ShrinkableFlowCall {
    pub fn new(name: &str, seeds: Vec<(&str, u64)>) -> Self {
        Self {
            flow_name: name.to_string(),
            seeds: seeds.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        }
    }

    pub fn noop() -> Self {
        Self {
            flow_name: "noop".to_string(),
            seeds: vec![],
        }
    }

    pub fn is_noop(&self) -> bool {
        self.flow_name == "noop"
    }

    pub fn get_seed(&self, name: &str) -> Option<u64> {
        self.seeds.iter().find(|(k, _)| k == name).map(|(_, v)| *v)
    }

    /// Create a copy with one seed value changed
    pub fn with_seed(&self, name: &str, value: u64) -> Self {
        let seeds = self.seeds.iter().map(|(k, v)| {
            if k == name {
                (k.clone(), value)
            } else {
                (k.clone(), *v)
            }
        }).collect();
        Self {
            flow_name: self.flow_name.clone(),
            seeds,
        }
    }
}
