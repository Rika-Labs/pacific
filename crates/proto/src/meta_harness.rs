//! Shared wire types for Pacific's Meta-Harness capabilities: nested delegation
//! governance, isolation, discovery, typed inbox, tree board, versioned artifacts,
//! blind verification, continual memory, coordinator goals, and event-wake rules.

use std::collections::BTreeMap;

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

/// Classification of an item delivered to a thread's typed inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InboxClass {
    SubagentDone,
    SubagentFailed,
    SubagentAsk,
    PeerMessage,
    CommandDone,
    CiEvent,
    Timer,
    Heartbeat,
    SystemNotice,
    #[serde(other)]
    Unknown,
}

/// A message queued inside a thread's typed inbox.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxMessage {
    pub id: String,
    pub chat_id: String,
    pub class: InboxClass,
    pub arrived_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub urgent: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_reply: bool,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub meta: serde_json::Value,
}

/// Summary count of pending inbox messages for a thread.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InboxCount {
    pub total: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_arrived_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_class: BTreeMap<String, usize>,
}

/// Throttled, non-waking status note emitted by a child thread to its parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressNote {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_path: Option<String>,
    pub message: String,
    pub created_at: DateTime<Utc>,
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
    #[serde(default)]
    pub draft: bool,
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

/// Metadata for a versioned artifact stored in a thread tree's shared Drive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeArtifactMeta {
    pub path: String,
    pub revision: u64,
    pub sha256: String,
    pub bytes: u64,
    pub updated_at: DateTime<Utc>,
    pub updated_by_chat_id: String,
    pub content_type: String,
}

/// Versioned artifact metadata paired with its UTF-8 content body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeArtifact {
    pub meta: TreeArtifactMeta,
    pub content: String,
}

/// Entry posted to a tree-scoped, non-waking coordination board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardPost {
    pub seq: u64,
    pub topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub author_chat_id: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub metadata: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Atomic lease claim on a task or advisory write scope in a tree board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardClaim {
    pub key: String,
    pub owner_chat_id: String,
    #[serde(default)]
    pub note: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    pub revision: u64,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub completed: bool,
}

/// Aggregated tally for a board proposal vote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardVoteTally {
    pub proposal_id: String,
    #[serde(default)]
    pub counts: BTreeMap<String, usize>,
    #[serde(default)]
    pub total_votes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quorum: Option<usize>,
    #[serde(default)]
    pub quorum_met: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader: Option<String>,
    #[serde(default)]
    pub tied: bool,
}

/// Outcome verdict produced by an independent verifier run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerifyVerdictKind {
    Pass,
    Fail,
    NeedsRevision,
}

/// Result of a single command executed during verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCheckResult {
    pub command: String,
    pub exit_code: i32,
    pub passed: bool,
    pub duration_ms: u64,
    pub output_excerpt: String,
}

/// Actionable issue reported by a verifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyFinding {
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// Complete verification verdict for a target thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyVerdict {
    pub verdict: VerifyVerdictKind,
    pub target_chat_id: String,
    pub verifier_harness: HarnessId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_model: Option<String>,
    #[serde(default)]
    pub blind: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<VerifyCheckResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<VerifyFinding>,
    pub summary: String,
    pub created_at: DateTime<Utc>,
}

/// Kind of continual-harness asset stored in cross-harness memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryKind {
    Prompt,
    Memory,
    Skill,
    Subagent,
}

/// Visibility scope of a [`MemoryEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryScope {
    Global,
    Space,
    Project,
    Thread,
}

/// Versioned cross-harness memory, prompt note, skill, or subagent spec.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntry {
    pub id: String,
    pub kind: MemoryKind,
    pub scope: MemoryScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    pub path: String,
    pub title: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub metadata: serde_json::Value,
    pub source: String,
    pub version: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Audit record for an automated or manual continual-harness refinement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefinementEvent {
    pub id: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<String>,
    pub evidence: String,
    pub outcome: String,
    #[serde(default)]
    pub rolled_back: bool,
    pub created_at: DateTime<Utc>,
}

/// Goal evaluation mode for a coordinator-managed objective.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum GoalKind {
    #[serde(rename_all = "camelCase")]
    Metric {
        metric_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        baseline: f64,
        current: f64,
        target: f64,
        higher_is_better: bool,
    },
    #[serde(rename_all = "camelCase")]
    Outcome {
        criteria: String,
        progress_summary: String,
    },
}

/// Coordination topology shape for a coordinator-managed swarm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SwarmShape {
    MetricHillclimb,
    BatchSweep,
    MultiPartBuild,
}

/// Human approval state for a proposed coordinator goal or swarm plan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalStatus {
    #[default]
    Proposed,
    Approved,
    Rejected,
}

/// Persistent objective tracked by a coordinator thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorGoal {
    pub id: String,
    pub coordinator_chat_id: String,
    pub title: String,
    pub kind: GoalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_shape: Option<SwarmShape>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub approval: ApprovalStatus,
    #[serde(default)]
    pub completed: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// External or scheduled event kind governed by wake policy rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WakeEventKind {
    CiFailed,
    CiPassed,
    PrReview,
    MergeConflict,
    Timer,
    Webhook,
}

/// Action taken when a matching [`WakeEventKind`] arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WakeAction {
    React,
    KeepAsContext,
    Ignore,
}

/// Policy rule mapping an event kind to its wake behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventWakeRule {
    pub event: WakeEventKind,
    pub action: WakeAction,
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
        assert_eq!(
            serde_json::from_value::<InboxClass>(serde_json::json!("future-class")).unwrap(),
            InboxClass::Unknown
        );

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

        let inbox = InboxMessage {
            id: "msg-1".into(),
            chat_id: "chat-1".into(),
            class: InboxClass::SubagentFailed,
            arrived_at: now,
            sender_chat_id: Some("child-1".into()),
            sender_label: Some("Subagent 1".into()),
            key: Some("k1".into()),
            text: "build failed".into(),
            urgent: true,
            no_reply: true,
            meta: serde_json::json!({ "exitCode": 1 }),
        };
        assert_eq!(serde_json::to_value(inbox.class).unwrap(), "subagent-failed");
        assert_eq!(
            serde_json::from_value::<InboxMessage>(serde_json::to_value(&inbox).unwrap()).unwrap(),
            inbox
        );

        let count = InboxCount {
            total: 2,
            oldest_arrived_at: Some(now),
            by_class: BTreeMap::from([("subagent-failed".into(), 2)]),
        };
        assert_eq!(
            serde_json::from_value::<InboxCount>(serde_json::to_value(&count).unwrap()).unwrap(),
            count
        );

        let note = ProgressNote {
            chat_id: "child-1".into(),
            tree_path: Some("1.2".into()),
            message: "running tests".into(),
            created_at: now,
        };
        assert_eq!(
            serde_json::from_value::<ProgressNote>(serde_json::to_value(&note).unwrap()).unwrap(),
            note
        );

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
            draft: false,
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

        let artifact = TreeArtifact {
            meta: TreeArtifactMeta {
                path: "reports/summary.md".into(),
                revision: 3,
                sha256: "deadbeef".into(),
                bytes: 5,
                updated_at: now,
                updated_by_chat_id: "c1".into(),
                content_type: "text/markdown".into(),
            },
            content: "hello".into(),
        };
        assert_eq!(
            serde_json::from_value::<TreeArtifact>(serde_json::to_value(&artifact).unwrap())
                .unwrap(),
            artifact
        );

        let post = BoardPost {
            seq: 1,
            topic: "status".into(),
            key: Some("wave-1".into()),
            author_chat_id: "c1".into(),
            body: "ready".into(),
            metadata: serde_json::json!({}),
            created_at: now,
            updated_at: now,
        };
        assert_eq!(
            serde_json::from_value::<BoardPost>(serde_json::to_value(&post).unwrap()).unwrap(),
            post
        );

        let claim = BoardClaim {
            key: "task-1".into(),
            owner_chat_id: "c1".into(),
            note: "editing proto".into(),
            write_scopes: vec!["crates/proto".into()],
            blocked_by: vec![],
            revision: 1,
            expires_at: now,
            completed: false,
        };
        assert_eq!(
            serde_json::from_value::<BoardClaim>(serde_json::to_value(&claim).unwrap()).unwrap(),
            claim
        );

        let tally = BoardVoteTally {
            proposal_id: "p1".into(),
            counts: BTreeMap::from([("yes".into(), 2)]),
            total_votes: 2,
            quorum: Some(2),
            quorum_met: true,
            leader: Some("yes".into()),
            tied: false,
        };
        assert_eq!(
            serde_json::from_value::<BoardVoteTally>(serde_json::to_value(&tally).unwrap())
                .unwrap(),
            tally
        );

        let verdict = VerifyVerdict {
            verdict: VerifyVerdictKind::NeedsRevision,
            target_chat_id: "c1".into(),
            verifier_harness: HarnessId::Codex,
            verifier_model: Some("gpt-5".into()),
            blind: true,
            checks: vec![VerifyCheckResult {
                command: "cargo test".into(),
                exit_code: 0,
                passed: true,
                duration_ms: 120,
                output_excerpt: "ok".into(),
            }],
            findings: vec![VerifyFinding {
                severity: "warning".into(),
                file: Some("src/lib.rs".into()),
                line: Some(12),
                summary: "missing edge case".into(),
                suggestion: Some("add test".into()),
            }],
            summary: "almost ready".into(),
            created_at: now,
        };
        assert_eq!(
            serde_json::from_value::<VerifyVerdict>(serde_json::to_value(&verdict).unwrap())
                .unwrap(),
            verdict
        );

        let mem = MemoryEntry {
            id: "m1".into(),
            kind: MemoryKind::Skill,
            scope: MemoryScope::Project,
            scope_id: Some("sp-1".into()),
            path: "skills/test.md".into(),
            title: "Test".into(),
            content: "body".into(),
            metadata: serde_json::json!({ "tags": ["rust"] }),
            source: "refine".into(),
            version: 1,
            created_at: now,
            updated_at: now,
        };
        assert_eq!(
            serde_json::from_value::<MemoryEntry>(serde_json::to_value(&mem).unwrap()).unwrap(),
            mem
        );

        let refine = RefinementEvent {
            id: "r1".into(),
            trigger: "failure-pattern".into(),
            changes: vec!["updated prompt".into()],
            evidence: "3 retries".into(),
            outcome: "accepted".into(),
            rolled_back: false,
            created_at: now,
        };
        assert_eq!(
            serde_json::from_value::<RefinementEvent>(serde_json::to_value(&refine).unwrap())
                .unwrap(),
            refine
        );

        let goal = CoordinatorGoal {
            id: "g1".into(),
            coordinator_chat_id: "root".into(),
            title: "Cut token usage".into(),
            kind: GoalKind::Metric {
                metric_name: "tokens_per_solve".into(),
                unit: Some("tokens".into()),
                baseline: 1000.0,
                current: 750.0,
                target: 500.0,
                higher_is_better: false,
            },
            swarm_shape: Some(SwarmShape::MetricHillclimb),
            budget_usd: Some(15.0),
            max_concurrent: Some(4),
            allowed_models: vec!["claude-sonnet".into()],
            approval: ApprovalStatus::Approved,
            completed: false,
            created_at: now,
            updated_at: now,
        };
        assert_eq!(
            serde_json::from_value::<CoordinatorGoal>(serde_json::to_value(&goal).unwrap())
                .unwrap(),
            goal
        );

        let outcome_goal = CoordinatorGoal {
            kind: GoalKind::Outcome {
                criteria: "all tests green".into(),
                progress_summary: "2/3 passing".into(),
            },
            swarm_shape: Some(SwarmShape::MultiPartBuild),
            approval: ApprovalStatus::Proposed,
            ..goal
        };
        assert_eq!(
            serde_json::from_value::<CoordinatorGoal>(
                serde_json::to_value(&outcome_goal).unwrap()
            )
            .unwrap(),
            outcome_goal
        );

        let rule = EventWakeRule {
            event: WakeEventKind::MergeConflict,
            action: WakeAction::React,
        };
        let rule_json = serde_json::to_value(rule).unwrap();
        assert_eq!(rule_json["event"], "merge-conflict");
        assert_eq!(rule_json["action"], "react");
        assert_eq!(serde_json::from_value::<EventWakeRule>(rule_json).unwrap(), rule);
    }
}
