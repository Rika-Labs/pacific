//! Deterministic RNG, suite pass rates, rerun flip rate, and OpenCollab CACE.

use std::collections::BTreeMap;

use crate::types::{Split, SuiteStats, TaskResult};

/// Deterministic 64-bit SplitMix64 PRNG (zero external crate dependency, bit-exact across platforms).
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        let bound_u64 = bound as u64;
        let zone = u64::MAX - (u64::MAX % bound_u64);
        loop {
            let r = self.next_u64();
            if r < zone {
                return (r % bound_u64) as usize;
            }
        }
    }

    pub fn next_f64(&mut self) -> f64 {
        // Uniform in [0, 1) using top 53 bits.
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.next_usize(i + 1);
            slice.swap(i, j);
        }
    }
}

/// Derive a deterministic per-run seed from base seed, suite salt, and run index.
pub fn derive_run_seed(base_seed: u64, suite_salt: u64, run_index: usize) -> u64 {
    let mut rng = SplitMix64::new(
        base_seed
            ^ suite_salt.rotate_left(13)
            ^ ((run_index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
    );
    rng.next_u64()
}

/// Complier Average Causal Effect (CACE): `P(pass | adherent) - P(pass | non-adherent)`.
pub fn compute_cace(
    adherent_passes: usize,
    adherent_total: usize,
    non_adherent_passes: usize,
    non_adherent_total: usize,
) -> f64 {
    let p_adh = if adherent_total == 0 {
        0.0
    } else {
        adherent_passes as f64 / adherent_total as f64
    };
    let p_non = if non_adherent_total == 0 {
        0.0
    } else {
        non_adherent_passes as f64 / non_adherent_total as f64
    };
    p_adh - p_non
}

/// Pass rates, flips and failure classes over all trials of a suite.
pub fn compute_stats(results: &[TaskResult]) -> SuiteStats {
    if results.is_empty() {
        return SuiteStats::default();
    }
    let mut by_task: BTreeMap<&str, Vec<bool>> = BTreeMap::new();
    let mut failures: BTreeMap<String, usize> = BTreeMap::new();
    for r in results {
        by_task.entry(&r.task_id).or_default().push(r.outcome.passed);
        if !r.outcome.passed {
            let class = r
                .outcome
                .failure_class
                .and_then(|fc| serde_json::to_value(fc).ok()?.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unclassified".to_owned());
            *failures.entry(class).or_default() += 1;
        }
    }
    let rate = |trials: &[&TaskResult]| match trials.len() {
        0 => 0.0,
        n => trials.iter().filter(|r| r.outcome.passed).count() as f64 / n as f64,
    };
    let flipped = by_task.values().filter(|runs| runs.contains(&true) && runs.contains(&false)).count();
    SuiteStats {
        task_count: by_task.len(),
        total_trials: results.len(),
        pass_rate: rate(&results.iter().collect::<Vec<_>>()),
        rerun_flip_rate: flipped as f64 / by_task.len() as f64,
        test_split_pass_rate: rate(&results.iter().filter(|r| r.split == Split::Test).collect::<Vec<_>>()),
        failures,
    }
}
