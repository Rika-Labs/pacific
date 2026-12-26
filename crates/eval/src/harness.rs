//! Common evaluation helpers: payload sizes and metric aggregators.

use serde::Serialize;

use crate::types::TaskResult;

/// Measure serialized JSON payload byte length for token/payload accounting.
pub fn estimate_json_bytes<T: Serialize>(val: &T) -> u64 {
    serde_json::to_vec(val)
        .map(|v| v.len() as u64)
        .unwrap_or(0)
}

/// Mean value of a named metric across trials that reported it.
pub fn mean_metric(results: &[TaskResult], key: &str) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for r in results {
        if let Some(&v) = r.outcome.metrics.get(key) {
            sum += v;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

/// Sum of a named metric across trials.
pub fn sum_metric(results: &[TaskResult], key: &str) -> f64 {
    results
        .iter()
        .filter_map(|r| {
            r.outcome.metrics.get(key).copied()
        })
        .sum()
}

/// Pass rate filtered to a specific task category (empty returns 0.0).
pub fn category_pass_rate(results: &[TaskResult], category: &str) -> f64 {
    let mut passed = 0usize;
    let mut total = 0usize;
    for r in results {
        if r.category == category {
            total += 1;
            if r.outcome.passed {
                passed += 1;
            }
        }
    }
    if total == 0 {
        0.0
    } else {
        passed as f64 / total as f64
    }
}

/// Mean turns across trials.
pub fn mean_turns(results: &[TaskResult]) -> f64 {
    if results.is_empty() {
        return 0.0;
    }
    let sum: f64 = results
        .iter()
        .map(|r| r.outcome.turns)
        .sum();
    sum / results.len() as f64
}
