//! Structured run telemetry, failure classification, and OpenCollab adherence reporting.

use std::ops::AddAssign;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::HarnessId;

/// Token accounting split by input, prompt-cache hit/write, and output tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TokenUsageBreakdown {
    pub input_tokens: u64,
    pub cached_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
}

impl TokenUsageBreakdown {
    /// Total input-side tokens, including cached reads and cache writes.
    pub fn total_input(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cached_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// Total tokens across both input and output sides.
    pub fn total(&self) -> u64 {
        self.total_input().saturating_add(self.output_tokens)
    }

    /// Fraction of input tokens served from prompt cache (`0.0` when there are no input tokens).
    pub fn cache_hit_rate(&self) -> f64 {
        let total_input = self.total_input();
        if total_input == 0 {
            0.0
        } else {
            self.cached_read_tokens as f64 / total_input.max(1) as f64
        }
    }

    /// Adds another breakdown into `self` using saturating arithmetic.
    pub fn accumulate(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.cached_read_tokens = self
            .cached_read_tokens
            .saturating_add(other.cached_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
    }
}

impl AddAssign for TokenUsageBreakdown {
    fn add_assign(&mut self, rhs: Self) {
        self.accumulate(&rhs);
    }
}

impl AddAssign<&Self> for TokenUsageBreakdown {
    fn add_assign(&mut self, rhs: &Self) {
        self.accumulate(rhs);
    }
}

/// Six-class failure fingerprint for attributing unsuccessful runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    Reason,
    Verify,
    Time,
    MaxTurns,
    Hang,
    Error,
}

/// Event kinds recorded in the append-only run telemetry ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunTelemetryEventKind {
    StepCompleted,
    ToolCalled,
    ToolRefused,
    DelegationSpawned,
    MessageDelivered,
    BoardMutated,
    ArtifactMutated,
    VerificationFinished,
    CompactionTriggered,
    DoomLoopDetected,
    RunTerminated,
}

/// A single structured telemetry record emitted during an agent run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunTelemetryEvent {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub run_id: String,
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_chat_id: Option<String>,
    #[serde(default)]
    pub depth: u8,
    #[serde(default)]
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub kind: RunTelemetryEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenUsageBreakdown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_action_turn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<FailureClass>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: serde_json::Value,
}

/// Verdict for a single dimension of multi-agent protocol adherence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AdherenceVerdict {
    Adherent,
    Deviant,
    #[default]
    Unverifiable,
}

/// Six-dimension OpenCollab adherence assessment for a multi-agent run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AdherenceReport {
    pub participation: AdherenceVerdict,
    pub delegation: AdherenceVerdict,
    pub role_boundary: AdherenceVerdict,
    pub budget_sharing: AdherenceVerdict,
    pub information_flow: AdherenceVerdict,
    pub context_policy: AdherenceVerdict,
}

impl AdherenceReport {
    /// Returns `true` only when all six adherence dimensions are [`AdherenceVerdict::Adherent`].
    pub fn is_adherent(&self) -> bool {
        self.participation == AdherenceVerdict::Adherent
            && self.delegation == AdherenceVerdict::Adherent
            && self.role_boundary == AdherenceVerdict::Adherent
            && self.budget_sharing == AdherenceVerdict::Adherent
            && self.information_flow == AdherenceVerdict::Adherent
            && self.context_policy == AdherenceVerdict::Adherent
    }
}

/// Aggregate telemetry metrics summarized across a run or thread tree.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RunMetricsSummary {
    pub total_steps: u64,
    pub no_action_turns: u64,
    pub total_tokens: TokenUsageBreakdown,
    pub cache_hit_rate: f64,
    pub total_cost_usd: f64,
    pub tool_calls: u64,
    pub refused_actions: u64,
    pub doom_loops: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<FailureClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adherence: Option<AdherenceReport>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_usage_breakdown_totals_cache_hit_rate_and_accumulation() {
        let empty = TokenUsageBreakdown::default();
        assert_eq!(empty.total_input(), 0);
        assert_eq!(empty.total(), 0);
        assert_eq!(empty.cache_hit_rate(), 0.0);

        let mut a = TokenUsageBreakdown {
            input_tokens: 100,
            cached_read_tokens: 800,
            cache_write_tokens: 100,
            output_tokens: 250,
        };
        assert_eq!(a.total_input(), 1_000);
        assert_eq!(a.total(), 1_250);
        assert!((a.cache_hit_rate() - 0.8).abs() < 1e-12);

        let b = TokenUsageBreakdown {
            input_tokens: 200,
            cached_read_tokens: 200,
            cache_write_tokens: 0,
            output_tokens: 50,
        };
        a.accumulate(&b);
        assert_eq!(a.total_input(), 1_400);
        assert_eq!(a.total(), 1_700);

        a += b;
        assert_eq!(a.input_tokens, 500);
        assert_eq!(a.cached_read_tokens, 1_200);
        assert_eq!(a.cache_write_tokens, 100);
        assert_eq!(a.output_tokens, 350);

        a += &b;
        assert_eq!(a.input_tokens, 700);
        assert_eq!(a.output_tokens, 400);
    }

    #[test]
    fn token_usage_saturates_on_overflow() {
        let mut a = TokenUsageBreakdown {
            input_tokens: u64::MAX - 5,
            cached_read_tokens: 10,
            cache_write_tokens: 10,
            output_tokens: u64::MAX,
        };
        assert_eq!(a.total_input(), u64::MAX);
        assert_eq!(a.total(), u64::MAX);
        a.accumulate(&TokenUsageBreakdown {
            input_tokens: 100,
            cached_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 1,
        });
        assert_eq!(a.input_tokens, u64::MAX);
        assert_eq!(a.output_tokens, u64::MAX);
    }

    #[test]
    fn failure_class_and_event_kind_serde_round_trip() {
        for (class, expected) in [
            (FailureClass::Reason, "reason"),
            (FailureClass::Verify, "verify"),
            (FailureClass::Time, "time"),
            (FailureClass::MaxTurns, "max_turns"),
            (FailureClass::Hang, "hang"),
            (FailureClass::Error, "error"),
        ] {
            let json = serde_json::to_value(class).unwrap();
            assert_eq!(json, serde_json::Value::String(expected.into()));
            assert_eq!(serde_json::from_value::<FailureClass>(json).unwrap(), class);
        }

        for (kind, expected) in [
            (RunTelemetryEventKind::StepCompleted, "stepCompleted"),
            (RunTelemetryEventKind::ToolCalled, "toolCalled"),
            (RunTelemetryEventKind::ToolRefused, "toolRefused"),
            (
                RunTelemetryEventKind::DelegationSpawned,
                "delegationSpawned",
            ),
            (RunTelemetryEventKind::MessageDelivered, "messageDelivered"),
            (RunTelemetryEventKind::BoardMutated, "boardMutated"),
            (RunTelemetryEventKind::ArtifactMutated, "artifactMutated"),
            (
                RunTelemetryEventKind::VerificationFinished,
                "verificationFinished",
            ),
            (
                RunTelemetryEventKind::CompactionTriggered,
                "compactionTriggered",
            ),
            (RunTelemetryEventKind::DoomLoopDetected, "doomLoopDetected"),
            (RunTelemetryEventKind::RunTerminated, "runTerminated"),
        ] {
            let json = serde_json::to_value(kind).unwrap();
            assert_eq!(json, serde_json::Value::String(expected.into()));
            assert_eq!(
                serde_json::from_value::<RunTelemetryEventKind>(json).unwrap(),
                kind
            );
        }
    }

    #[test]
    fn run_telemetry_event_and_summary_round_trip() {
        let now = DateTime::from_timestamp_millis(1_766_600_000_000).unwrap();
        let event = RunTelemetryEvent {
            seq: 7,
            timestamp: now,
            run_id: "run-1".into(),
            chat_id: "chat-2".into(),
            root_chat_id: Some("chat-root".into()),
            depth: 1,
            role: "worker".into(),
            harness: Some(HarnessId::Codex),
            model: Some("gpt-5".into()),
            kind: RunTelemetryEventKind::RunTerminated,
            tokens: Some(TokenUsageBreakdown {
                input_tokens: 50,
                cached_read_tokens: 450,
                cache_write_tokens: 0,
                output_tokens: 100,
            }),
            cost_usd: Some(0.042),
            no_action_turn: true,
            failure_class: Some(FailureClass::MaxTurns),
            payload: serde_json::json!({ "reason": "limit" }),
        };
        let encoded = serde_json::to_value(&event).unwrap();
        assert_eq!(encoded["failureClass"], "max_turns");
        assert_eq!(encoded["kind"], "runTerminated");
        assert_eq!(encoded["noActionTurn"], true);
        assert_eq!(
            serde_json::from_value::<RunTelemetryEvent>(encoded).unwrap(),
            event
        );

        let adherence = AdherenceReport {
            participation: AdherenceVerdict::Adherent,
            delegation: AdherenceVerdict::Adherent,
            role_boundary: AdherenceVerdict::Adherent,
            budget_sharing: AdherenceVerdict::Adherent,
            information_flow: AdherenceVerdict::Adherent,
            context_policy: AdherenceVerdict::Adherent,
        };
        assert!(adherence.is_adherent());

        let deviant = AdherenceReport {
            budget_sharing: AdherenceVerdict::Deviant,
            ..adherence
        };
        assert!(!deviant.is_adherent());
        assert!(!AdherenceReport::default().is_adherent());

        let summary = RunMetricsSummary {
            total_steps: 12,
            no_action_turns: 1,
            total_tokens: event.tokens.unwrap(),
            cache_hit_rate: 0.9,
            total_cost_usd: 0.042,
            tool_calls: 9,
            refused_actions: 1,
            doom_loops: 0,
            failure_class: Some(FailureClass::Verify),
            adherence: Some(adherence),
        };
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(
            serde_json::from_value::<RunMetricsSummary>(json).unwrap(),
            summary
        );
    }
}
