//! Statistical evaluation primitives: deterministic RNG, paired bootstrap 95% CIs,
//! exact two-sided McNemar test, normalized gain, rerun flip-rate, and OpenCollab CACE.

use std::collections::BTreeMap;

use crate::types::{PairedStats, PairedTaskResult, Split};

pub const DEFAULT_BOOTSTRAP_ITERS: usize = 10_000;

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

/// Paired percentile bootstrap 95% confidence interval `(low, high)` for the mean of `deltas`.
pub fn paired_bootstrap_ci(deltas: &[f64], iterations: usize, seed: u64) -> (f64, f64) {
    if deltas.is_empty() {
        return (0.0, 0.0);
    }
    if deltas.len() == 1 {
        return (deltas[0], deltas[0]);
    }
    let iters = iterations.max(100);
    let n = deltas.len();
    let mut rng = SplitMix64::new(seed);
    let mut means = Vec::with_capacity(iters);
    let inv_n = 1.0 / (n as f64);
    for _ in 0..iters {
        let mut sum = 0.0;
        for _ in 0..n {
            sum += deltas[rng.next_usize(n)];
        }
        means.push(sum * inv_n);
    }
    means.sort_by(|a, b| a.total_cmp(b));
    let lo_idx = ((0.025 * (iters as f64)).floor() as usize).min(iters - 1);
    let hi_idx = ((0.975 * (iters as f64)).ceil() as usize).min(iters - 1);
    (means[lo_idx], means[hi_idx])
}

/// Exact two-sided McNemar test using overflow-safe log-factorials for `Binomial(b+c, 0.5)`.
pub fn mcnemar_exact_two_sided(b_upgraded_wins: usize, c_baseline_wins: usize) -> f64 {
    let n = b_upgraded_wins + c_baseline_wins;
    if n == 0 {
        return 1.0;
    }
    let k = b_upgraded_wins.min(c_baseline_wins);
    let mut log_fact = Vec::with_capacity(n + 1);
    log_fact.push(0.0_f64);
    for i in 1..=n {
        log_fact.push(log_fact[i - 1] + (i as f64).ln());
    }
    let n_ln2 = (n as f64) * std::f64::consts::LN_2;
    let mut lower_tail = 0.0_f64;
    for i in 0..=k {
        let log_prob = log_fact[n] - log_fact[i] - log_fact[n - i] - n_ln2;
        lower_tail += log_prob.exp();
    }
    (2.0 * lower_tail).min(1.0)
}

/// Normalized gain `g = (upgraded - baseline) / (1.0 - baseline)` (1.0 if both are 1.0).
pub fn normalized_gain(baseline: f64, upgraded: f64) -> f64 {
    let denom = 1.0 - baseline;
    if denom.abs() < 1e-12 {
        if upgraded >= baseline { 1.0 } else { -1.0 }
    } else {
        (upgraded - baseline) / denom
    }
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

/// Aggregate paired task trials across `K` seeded runs into full statistical diagnostics.
pub fn compute_paired_stats(results: &[PairedTaskResult], bootstrap_seed: u64) -> PairedStats {
    if results.is_empty() {
        return PairedStats {
            task_count: 0,
            total_trials: 0,
            baseline_pass_rate: 0.0,
            upgraded_pass_rate: 0.0,
            baseline_mean_score: 0.0,
            upgraded_mean_score: 0.0,
            delta_pass_rate: 0.0,
            ci95_low: 0.0,
            ci95_high: 0.0,
            mcnemar_p_value: 1.0,
            discordant_upgraded_wins: 0,
            discordant_baseline_wins: 0,
            normalized_gain: 0.0,
            rerun_flip_rate: 0.0,
            test_split_pass_rate: 0.0,
            token_reduction: 0.0,
            turn_reduction: 0.0,
            upgraded_failures: BTreeMap::new(),
        };
    }

    let total_trials = results.len();
    let mut by_task: BTreeMap<&str, Vec<&PairedTaskResult>> = BTreeMap::new();
    let mut upgraded_failures: BTreeMap<String, usize> = BTreeMap::new();

    let mut base_pass = 0usize;
    let mut upg_pass = 0usize;
    let mut base_score_sum = 0.0;
    let mut upg_score_sum = 0.0;
    let mut test_pass = 0usize;
    let mut test_total = 0usize;
    let mut base_tokens_sum = 0u128;
    let mut upg_tokens_sum = 0u128;
    let mut base_turns_sum = 0.0;
    let mut upg_turns_sum = 0.0;

    for r in results {
        by_task.entry(&r.task_id).or_default().push(r);
        if r.baseline.passed {
            base_pass += 1;
        }
        if r.upgraded.passed {
            upg_pass += 1;
        } else if let Some(fc) = r.upgraded.failure_class {
            let key = serde_json::to_value(fc)
                .ok()
                .and_then(|v| v.as_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| format!("{fc:?}"));
            *upgraded_failures.entry(key).or_default() += 1;
        } else {
            *upgraded_failures
                .entry("unclassified".to_owned())
                .or_default() += 1;
        }
        base_score_sum += r.baseline.score;
        upg_score_sum += r.upgraded.score;
        if r.split == Split::Test {
            test_total += 1;
            if r.upgraded.passed {
                test_pass += 1;
            }
        }
        base_tokens_sum += r.baseline.estimated_tokens as u128;
        upg_tokens_sum += r.upgraded.estimated_tokens as u128;
        base_turns_sum += r.baseline.turns;
        upg_turns_sum += r.upgraded.turns;
    }

    // Per-task majority outcomes for paired McNemar & per-task mean deltas for cluster-safe bootstrap.
    let mut per_task_deltas = Vec::with_capacity(by_task.len());
    let mut discordant_upg = 0usize;
    let mut discordant_base = 0usize;
    let mut flipped_tasks = 0usize;

    for trials in by_task.values() {
        let k = trials.len() as f64;
        let b_rate = trials.iter().filter(|t| t.baseline.passed).count() as f64 / k;
        let u_rate = trials.iter().filter(|t| t.upgraded.passed).count() as f64 / k;
        per_task_deltas.push(u_rate - b_rate);

        // Use strict majority so exact 50/50 ties on even K are skipped.
        let b_maj = b_rate > 0.5;
        let u_maj = u_rate > 0.5;
        let b_min = b_rate < 0.5;
        let u_min = u_rate < 0.5;
        if u_maj && b_min {
            discordant_upg += 1;
        } else if b_maj && u_min {
            discordant_base += 1;
        }

        let first = trials[0].upgraded.passed;
        if trials.iter().any(|t| t.upgraded.passed != first) {
            flipped_tasks += 1;
        }
    }

    let n_f = total_trials as f64;
    let baseline_pass_rate = base_pass as f64 / n_f;
    let upgraded_pass_rate = upg_pass as f64 / n_f;
    let delta_pass_rate = upgraded_pass_rate - baseline_pass_rate;
    let (ci95_low, ci95_high) =
        paired_bootstrap_ci(&per_task_deltas, DEFAULT_BOOTSTRAP_ITERS, bootstrap_seed);
    let mcnemar_p_value = mcnemar_exact_two_sided(discordant_upg, discordant_base);
    let gain = normalized_gain(baseline_pass_rate, upgraded_pass_rate);
    let rerun_flip_rate = if by_task.is_empty() {
        0.0
    } else {
        flipped_tasks as f64 / by_task.len() as f64
    };
    let test_split_pass_rate = if test_total == 0 {
        0.0
    } else {
        test_pass as f64 / test_total as f64
    };
    let token_reduction = if base_tokens_sum == 0 {
        0.0
    } else {
        (base_tokens_sum as f64 - upg_tokens_sum as f64) / (base_tokens_sum as f64)
    };
    let turn_reduction = if base_turns_sum <= 0.0 {
        0.0
    } else {
        (base_turns_sum - upg_turns_sum) / base_turns_sum
    };

    PairedStats {
        task_count: by_task.len(),
        total_trials,
        baseline_pass_rate,
        upgraded_pass_rate,
        baseline_mean_score: base_score_sum / n_f,
        upgraded_mean_score: upg_score_sum / n_f,
        delta_pass_rate,
        ci95_low,
        ci95_high,
        mcnemar_p_value,
        discordant_upgraded_wins: discordant_upg,
        discordant_baseline_wins: discordant_base,
        normalized_gain: gain,
        rerun_flip_rate,
        test_split_pass_rate,
        token_reduction,
        turn_reduction,
        upgraded_failures,
    }
}
