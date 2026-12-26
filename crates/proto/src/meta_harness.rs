//! Shared wire types for Pacific's Meta-Harness capabilities: nested delegation
//! governance, isolation, and finding and reading threads.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::HarnessId;

/// Working-tree placement mode for a spawned thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadIsolation {
    #[default]
    Shared,
    Worktree,
    Cloud,
}

impl ThreadIsolation {
    /// Returns the canonical wire slug for this isolation mode.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Worktree => "worktree",
            Self::Cloud => "cloud",
        }
    }

    /// Parses a wire slug into a [`ThreadIsolation`], returning `None` if unknown.
    pub fn from_str_opt(value: &str) -> Option<Self> {
        match value {
            "shared" => Some(Self::Shared),
            "worktree" => Some(Self::Worktree),
            "cloud" => Some(Self::Cloud),
            _ => None,
        }
    }
}

/// Lenient deserializer for optional [`ThreadIsolation`] values from newer peers.
pub fn lenient_thread_isolation<'de, D>(deserializer: D) -> Result<Option<ThreadIsolation>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .and_then(ThreadIsolation::from_str_opt))
}

/// Delivery semantics for messages sent to a running or waiting thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeliveryMode {
    #[default]
    Steer,
    Followup,
    Inject,
}

/// Read mode for `ReadThreadView` / `read_thread`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReadThreadMode {
    #[default]
    Compact,
    Slice,
    Search,
    Extract,
}

/// Tree-root governance limits for recursive subagent delegation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DelegationPolicy {
    pub max_depth: u8,
    pub max_concurrent_children: u16,
    pub max_total_tree_spawns: u32,
    pub max_hops_per_chain: u8,
    pub max_sends_per_hour: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tree_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_models: Option<Vec<String>>,
    pub allow_sibling_messaging: bool,
    pub auto_worktree_for_parallel_writers: bool,
    pub idle_evict_secs: u64,
    pub coalesce_window_ms: u64,
}

impl Default for DelegationPolicy {
    fn default() -> Self {
        Self {
            max_depth: 3,
            max_concurrent_children: 8,
            max_total_tree_spawns: 64,
            max_hops_per_chain: 6,
            max_sends_per_hour: 60,
            max_tree_usd: None,
            allowed_models: None,
            allow_sibling_messaging: false,
            auto_worktree_for_parallel_writers: true,
            idle_evict_secs: 1200,
            coalesce_window_ms: 1500,
        }
    }
}

impl DelegationPolicy {
    /// Returns a copy with all numeric bounds clamped to safe operating ranges.
    pub fn validated(mut self) -> Self {
        self.max_depth = self.max_depth.clamp(1, 8);
        self.max_concurrent_children = self.max_concurrent_children.max(1);
        self.max_total_tree_spawns = self.max_total_tree_spawns.max(1);
        self.max_hops_per_chain = self.max_hops_per_chain.clamp(1, 64);
        self.max_sends_per_hour = self.max_sends_per_hour.max(1);
        self.max_tree_usd = self.max_tree_usd.filter(|v| v.is_finite() && *v >= 0.0);
        self.idle_evict_secs = self.idle_evict_secs.clamp(1, i64::MAX as u64);
        self
    }
}

/// Enriched space/repository entry returned by space discovery queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceDiscoveryItem {
    pub id: String,
    pub name: String,
    pub path: String,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default)]
    pub git_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktrees: Vec<String>,
    #[serde(default)]
    pub active_thread_count: usize,
    #[serde(default)]
    pub waiting_thread_count: usize,
    #[serde(default)]
    pub total_thread_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_summary: Option<String>,
}

/// Ranked thread hit returned by full-text and file-touch search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSearchHit {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_chat_id: Option<String>,
    #[serde(default)]
    pub depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_path: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_thread_isolation"
    )]
    pub isolation: Option<ThreadIsolation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub child_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_snippet: Option<String>,
    #[serde(default)]
    pub score: f64,
    /// Searched words this thread does not contain. Empty when it has them all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_words: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_isolation_round_trips_and_parses_leniently() {
        for (mode, slug) in [
            (ThreadIsolation::Shared, "shared"),
            (ThreadIsolation::Worktree, "worktree"),
            (ThreadIsolation::Cloud, "cloud"),
        ] {
            assert_eq!(mode.as_str(), slug);
            assert_eq!(ThreadIsolation::from_str_opt(slug), Some(mode));
            let json = serde_json::to_value(mode).unwrap();
            assert_eq!(json, serde_json::Value::String(slug.into()));
            assert_eq!(
                serde_json::from_value::<ThreadIsolation>(json).unwrap(),
                mode
            );
        }
        assert_eq!(ThreadIsolation::from_str_opt("orbit"), None);
        assert_eq!(ThreadIsolation::default(), ThreadIsolation::Shared);
    }

    #[test]
    fn delivery_and_read_thread_modes_default_and_serde() {
        assert_eq!(DeliveryMode::default(), DeliveryMode::Steer);
        assert_eq!(ReadThreadMode::default(), ReadThreadMode::Compact);
        assert_eq!(
            serde_json::to_value(DeliveryMode::Followup).unwrap(),
            "followup"
        );
        assert_eq!(
            serde_json::to_value(ReadThreadMode::Extract).unwrap(),
            "extract"
        );
    }

    #[test]
    fn delegation_policy_defaults_and_validation() {
        let policy = DelegationPolicy::default();
        assert_eq!(policy.max_depth, 3);
        assert_eq!(policy.max_concurrent_children, 8);
        assert_eq!(policy.max_total_tree_spawns, 64);
        assert_eq!(policy.max_hops_per_chain, 6);
        assert_eq!(policy.max_sends_per_hour, 60);
        assert_eq!(policy.max_tree_usd, None);
        assert_eq!(policy.allowed_models, None);
        assert!(!policy.allow_sibling_messaging);
        assert!(policy.auto_worktree_for_parallel_writers);
        assert_eq!(policy.idle_evict_secs, 1200);
        assert_eq!(policy.coalesce_window_ms, 1500);

        let clamped = DelegationPolicy {
            max_depth: 0,
            max_concurrent_children: 0,
            max_total_tree_spawns: 0,
            max_hops_per_chain: 0,
            max_sends_per_hour: 0,
            max_tree_usd: Some(-5.0),
            idle_evict_secs: 0,
            ..policy
        }
        .validated();
        assert_eq!(clamped.max_depth, 1);
        assert_eq!(clamped.max_concurrent_children, 1);
        assert_eq!(clamped.max_total_tree_spawns, 1);
        assert_eq!(clamped.max_hops_per_chain, 1);
        assert_eq!(clamped.max_sends_per_hour, 1);
        assert_eq!(clamped.max_tree_usd, None);
        assert_eq!(clamped.idle_evict_secs, 1);

        let huge_idle = DelegationPolicy {
            idle_evict_secs: u64::MAX,
            ..Default::default()
        }
        .validated();
        assert_eq!(huge_idle.idle_evict_secs, i64::MAX as u64);

        let over_depth = DelegationPolicy {
            max_depth: 99,
            max_hops_per_chain: 255,
            max_tree_usd: Some(25.5),
            ..Default::default()
        }
        .validated();
        assert_eq!(over_depth.max_depth, 8);
        assert_eq!(over_depth.max_hops_per_chain, 64);
        assert_eq!(over_depth.max_tree_usd, Some(25.5));

        let nan_budget = DelegationPolicy {
            max_tree_usd: Some(f64::NAN),
            ..Default::default()
        }
        .validated();
        assert_eq!(nan_budget.max_tree_usd, None);

        let round_trip: DelegationPolicy =
            serde_json::from_value(serde_json::to_value(&over_depth).unwrap()).unwrap();
        assert_eq!(round_trip, over_depth);
    }

    #[test]
    fn meta_harness_payloads_round_trip() {
        let now = DateTime::from_timestamp_millis(1_766_600_000_000).unwrap();

        let space = SpaceDiscoveryItem {
            id: "sp-1".into(),
            name: "pacific".into(),
            path: "/repo".into(),
            device_id: "dev-1".into(),
            device_name: Some("laptop".into()),
            git_detected: true,
            repository_id: Some("github.com/org/pacific".into()),
            github_repo: Some("org/pacific".into()),
            default_branch: Some("main".into()),
            worktrees: vec!["/repo-wt".into()],
            active_thread_count: 2,
            waiting_thread_count: 1,
            total_thread_count: 10,
            last_activity_at: Some(now),
            repo_summary: Some("Local-first meta-harness".into()),
        };
        assert_eq!(
            serde_json::from_value::<SpaceDiscoveryItem>(serde_json::to_value(&space).unwrap())
                .unwrap(),
            space
        );

        let hit = ThreadSearchHit {
            chat_id: "c1".into(),
            title: Some("Fix delegation".into()),
            device_id: "dev-1".into(),
            space_id: Some("sp-1".into()),
            project_name: Some("pacific".into()),
            status: "completed".into(),
            harness: Some(HarnessId::ClaudeCode),
            model: Some("claude-opus".into()),
            parent_chat_id: Some("root".into()),
            root_chat_id: Some("root".into()),
            depth: 1,
            tree_path: Some("1".into()),
            isolation: Some(ThreadIsolation::Worktree),
            labels: vec!["wave-1".into()],
            branch: Some("feat/meta".into()),
            child_count: 2,
            matched_files: vec!["crates/proto/src/lib.rs".into()],
            match_snippet: Some("nested delegation".into()),
            score: 4.5,
            missing_words: Vec::new(),
            last_activity_at: Some(now),
        };
        assert_eq!(
            serde_json::from_value::<ThreadSearchHit>(serde_json::to_value(&hit).unwrap()).unwrap(),
            hit
        );
    }
}
