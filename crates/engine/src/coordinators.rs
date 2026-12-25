//! Spaces 2.0 coordinators: `AGENTS.md` / `CREW.md` / `NOTES.md` convention docs,
//! approval-gated `/goal` and `/swarm` objectives with metric history, and
//! precedence-ordered event-wake policy routing.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use pacific_proto::{
    ApprovalStatus, CoordinatorGoal, EventWakeRule, GoalKind, SwarmShape, WakeAction,
    WakeEventKind,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

const COORDINATORS_DB_FILE: &str = "coordinators.sqlite3";
const SCOPE_THREAD: &str = "thread";
const SCOPE_SPACE: &str = "space";

/// Convention documents attached to a coordinator thread or Space.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoordinatorDocs {
    /// Coordinator-only rules; never injected into spawned child threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents_md: Option<String>,
    /// Shared crew rules automatically loaded into every spawned child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew_md: Option<String>,
    /// Living coordinator roadmap/plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_md: Option<String>,
}

/// Identifies a single convention document slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoordinatorDocKind {
    Agents,
    Crew,
    Notes,
}

/// Request payload for proposing a new coordinator goal or swarm plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposeGoalRequest {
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
}

/// Time-series metric observation recorded against a [`GoalKind::Metric`] goal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricObservation {
    pub seq: i64,
    pub goal_id: String,
    pub value: f64,
    pub note: String,
    pub recorded_at: DateTime<Utc>,
}

/// Thread-safe SQLite store backing Spaces 2.0 coordinators, goals, and wake rules.
#[derive(Clone)]
pub struct CoordinatorStore {
    conn: Arc<Mutex<Connection>>,
}

impl CoordinatorStore {
    /// Opens or creates `{store_root}/coordinators.sqlite3`.
    pub fn open(store_root: &Path) -> Result<Self> {
        create_private_dir(store_root)
            .with_context(|| format!("failed to create store root {}", store_root.display()))?;
        tighten_dir_mode_0700(store_root, "coordinators store dir");
        let path = store_root.join(COORDINATORS_DB_FILE);
        precreate_private_sqlite_file(&path)
            .with_context(|| format!("failed to precreate coordinators db {}", path.display()))?;
        let conn = Connection::open(&path)
            .with_context(|| format!("failed to open coordinators db {}", path.display()))?;
        tighten_file_mode_0600(&path, "coordinators db");
        configure_connection(&conn)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        tighten_sqlite_sidecars(&path);
        Ok(store)
    }

    /// Creates an ephemeral in-memory SQLite store for unit tests.
    pub fn in_memory() -> Result<Self> {
        let conn =
            Connection::open_in_memory().context("failed to open in-memory coordinators db")?;
        configure_connection(&conn)?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute_batch(
            "
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS coordinator_docs (
                coordinator_id TEXT PRIMARY KEY,
                space_id TEXT,
                agents_md TEXT,
                crew_md TEXT,
                notes_md TEXT,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS coordinator_goals (
                id TEXT PRIMARY KEY,
                coordinator_chat_id TEXT NOT NULL,
                title TEXT NOT NULL,
                kind_json TEXT NOT NULL,
                swarm_shape TEXT,
                budget_usd REAL,
                max_concurrent INTEGER,
                allowed_models_json TEXT NOT NULL,
                approval TEXT NOT NULL,
                completed INTEGER NOT NULL DEFAULT 0,
                summary TEXT,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_coordinator_goals_chat
                ON coordinator_goals (coordinator_chat_id, created_at_ms DESC);

            CREATE TABLE IF NOT EXISTS goal_metric_observations (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                goal_id TEXT NOT NULL,
                value REAL NOT NULL,
                note TEXT NOT NULL,
                recorded_at_ms INTEGER NOT NULL,
                FOREIGN KEY (goal_id) REFERENCES coordinator_goals(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_goal_observations_goal
                ON goal_metric_observations (goal_id, seq ASC);

            CREATE TABLE IF NOT EXISTS wake_rules (
                scope_kind TEXT NOT NULL,
                scope_id TEXT NOT NULL,
                event_kind TEXT NOT NULL,
                action TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (scope_kind, scope_id, event_kind)
            );
            ",
        )
        .context("failed to initialize coordinators schema")?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Convention Docs (`AGENTS.md`, `CREW.md`, `NOTES.md`)
    // -------------------------------------------------------------------------

    /// Replaces all convention documents for `coordinator_id`.
    pub fn set_docs(
        &self,
        coordinator_id: &str,
        space_id: Option<&str>,
        docs: CoordinatorDocs,
    ) -> Result<CoordinatorDocs> {
        let now_ms = Utc::now().timestamp_millis();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO coordinator_docs (coordinator_id, space_id, agents_md, crew_md, notes_md, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(coordinator_id) DO UPDATE SET
                space_id = COALESCE(excluded.space_id, coordinator_docs.space_id),
                agents_md = excluded.agents_md,
                crew_md = excluded.crew_md,
                notes_md = excluded.notes_md,
                updated_at_ms = excluded.updated_at_ms",
            params![
                coordinator_id,
                space_id,
                docs.agents_md,
                docs.crew_md,
                docs.notes_md,
                now_ms
            ],
        )?;
        Ok(docs)
    }

    /// Updates a single convention document slot atomically while preserving the others.
    pub fn set_doc(
        &self,
        coordinator_id: &str,
        space_id: Option<&str>,
        doc: CoordinatorDocKind,
        content: Option<&str>,
    ) -> Result<CoordinatorDocs> {
        let now_ms = Utc::now().timestamp_millis();
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sql = match doc {
            CoordinatorDocKind::Agents => {
                "INSERT INTO coordinator_docs (coordinator_id, space_id, agents_md, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(coordinator_id) DO UPDATE SET
                    space_id = COALESCE(excluded.space_id, coordinator_docs.space_id),
                    agents_md = excluded.agents_md,
                    updated_at_ms = excluded.updated_at_ms"
            }
            CoordinatorDocKind::Crew => {
                "INSERT INTO coordinator_docs (coordinator_id, space_id, crew_md, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(coordinator_id) DO UPDATE SET
                    space_id = COALESCE(excluded.space_id, coordinator_docs.space_id),
                    crew_md = excluded.crew_md,
                    updated_at_ms = excluded.updated_at_ms"
            }
            CoordinatorDocKind::Notes => {
                "INSERT INTO coordinator_docs (coordinator_id, space_id, notes_md, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(coordinator_id) DO UPDATE SET
                    space_id = COALESCE(excluded.space_id, coordinator_docs.space_id),
                    notes_md = excluded.notes_md,
                    updated_at_ms = excluded.updated_at_ms"
            }
        };
        tx.execute(sql, params![coordinator_id, space_id, content, now_ms])?;
        let docs = get_docs_conn(&tx, coordinator_id)?;
        tx.commit()?;
        Ok(docs)
    }

    /// Reads all convention documents for `coordinator_id`.
    pub fn get_docs(&self, coordinator_id: &str) -> Result<CoordinatorDocs> {
        let conn = self.lock();
        get_docs_conn(&conn, coordinator_id)
    }

    /// Returns a deterministic frozen `CREW.md` instruction block for spawned
    /// child threads. Never includes coordinator-only `AGENTS.md` or `NOTES.md`.
    pub fn build_crew_instructions(&self, coordinator_id: &str) -> Option<String> {
        let docs = self.get_docs(coordinator_id).ok()?;
        let crew = docs.crew_md?.trim().to_owned();
        if crew.is_empty() {
            return None;
        }
        Some(format!("<!-- pacific:crew-instructions -->\n{crew}\n"))
    }

    /// Returns a deterministic `AGENTS.md` instruction block for the coordinator
    /// itself (never passed to child threads).
    pub fn build_coordinator_instructions(&self, coordinator_id: &str) -> Option<String> {
        let docs = self.get_docs(coordinator_id).ok()?;
        let agents = docs.agents_md?.trim().to_owned();
        if agents.is_empty() {
            return None;
        }
        Some(format!("<!-- pacific:coordinator-instructions -->\n{agents}\n"))
    }

    // -------------------------------------------------------------------------
    // Goals & Swarms (mandatory upfront proposal approval)
    // -------------------------------------------------------------------------

    /// Creates a new goal in [`ApprovalStatus::Proposed`]. Spending is hard-gated
    /// (`can_spend` returns `false`) until approved via [`Self::decide_goal_approval`].
    pub fn propose_goal(&self, req: ProposeGoalRequest) -> Result<CoordinatorGoal> {
        if req.coordinator_chat_id.trim().is_empty() {
            bail!("coordinator_chat_id must not be empty");
        }
        if req.title.trim().is_empty() {
            bail!("goal title must not be empty");
        }
        if let Some(budget) = req.budget_usd
            && (!budget.is_finite() || budget < 0.0)
        {
            bail!("budget_usd must be a finite non-negative number");
        }
        if let GoalKind::Metric {
            baseline,
            current,
            target,
            ..
        } = &req.kind
            && (!baseline.is_finite() || !current.is_finite() || !target.is_finite())
        {
            bail!("metric goal baseline, current, and target must be finite numbers");
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now();
        let now_ms = now.timestamp_millis();
        let kind_json = serde_json::to_string(&req.kind)?;
        let allowed_models_json = serde_json::to_string(&req.allowed_models)?;
        let shape_slug = req.swarm_shape.map(swarm_shape_slug);

        let conn = self.lock();
        conn.execute(
            "INSERT INTO coordinator_goals
                (id, coordinator_chat_id, title, kind_json, swarm_shape, budget_usd, max_concurrent, allowed_models_json, approval, completed, summary, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, NULL, ?10, ?11)",
            params![
                id,
                req.coordinator_chat_id,
                req.title,
                kind_json,
                shape_slug,
                req.budget_usd,
                req.max_concurrent.map(i64::from),
                allowed_models_json,
                approval_slug(ApprovalStatus::Proposed),
                now_ms,
                now_ms,
            ],
        )?;

        Ok(CoordinatorGoal {
            id,
            coordinator_chat_id: req.coordinator_chat_id,
            title: req.title,
            kind: req.kind,
            swarm_shape: req.swarm_shape,
            budget_usd: req.budget_usd,
            max_concurrent: req.max_concurrent,
            allowed_models: req.allowed_models,
            approval: ApprovalStatus::Proposed,
            completed: false,
            created_at: now,
            updated_at: now,
        })
    }

    /// Fetches a single goal by `goal_id`.
    pub fn get_goal(&self, goal_id: &str) -> Result<Option<CoordinatorGoal>> {
        let conn = self.lock();
        get_goal_conn(&conn, goal_id)
    }

    /// Returns `true` strictly when the goal exists, is [`ApprovalStatus::Approved`],
    /// and is not yet completed.
    pub fn can_spend(&self, goal_id: &str) -> Result<bool> {
        Ok(self
            .get_goal(goal_id)?
            .is_some_and(|g| g.approval == ApprovalStatus::Approved && !g.completed))
    }

    /// Transitions a [`ApprovalStatus::Proposed`] goal to [`ApprovalStatus::Approved`]
    /// or [`ApprovalStatus::Rejected`]. Rejects transitions from non-`Proposed` or
    /// already-completed goals.
    pub fn decide_goal_approval(&self, goal_id: &str, approved: bool) -> Result<CoordinatorGoal> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut goal = get_goal_conn(&tx, goal_id)?
            .ok_or_else(|| anyhow!("goal not found: {goal_id}"))?;
        if goal.completed {
            bail!("cannot change approval on completed goal: {goal_id}");
        }
        if goal.approval != ApprovalStatus::Proposed {
            bail!(
                "cannot change approval for goal {goal_id}: status is {:?}, expected Proposed",
                goal.approval
            );
        }
        let next_status = if approved {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Rejected
        };
        let now_ms = Utc::now().timestamp_millis();
        tx.execute(
            "UPDATE coordinator_goals SET approval = ?1, updated_at_ms = ?2 WHERE id = ?3",
            params![approval_slug(next_status), now_ms, goal_id],
        )?;
        tx.commit()?;
        goal.approval = next_status;
        goal.updated_at = ms_to_dt(now_ms);
        Ok(goal)
    }

    /// Updates `current` on a [`GoalKind::Metric`] goal, appends an observation
    /// to its time-series history, and automatically marks the goal completed
    /// when `target` is attained according to `higher_is_better`.
    pub fn record_metric_observation(
        &self,
        goal_id: &str,
        value: f64,
        note: &str,
    ) -> Result<CoordinatorGoal> {
        if !value.is_finite() {
            bail!("metric observation value must be finite");
        }
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut goal = get_goal_conn(&tx, goal_id)?
            .ok_or_else(|| anyhow!("goal not found: {goal_id}"))?;

        let reached = match &mut goal.kind {
            GoalKind::Metric {
                baseline,
                current,
                target,
                higher_is_better,
                ..
            } => {
                if !baseline.is_finite() || !current.is_finite() || !target.is_finite() {
                    bail!("metric goal ({goal_id}) contains non-finite baseline, current, or target");
                }
                *current = value;
                if *higher_is_better {
                    value >= *target
                } else {
                    value <= *target
                }
            }
            GoalKind::Outcome { .. } => {
                bail!("cannot record metric observation on an Outcome goal ({goal_id})");
            }
        };

        let now_ms = Utc::now().timestamp_millis();
        let completed = goal.completed || reached;
        let kind_json = serde_json::to_string(&goal.kind)?;
        tx.execute(
            "INSERT INTO goal_metric_observations (goal_id, value, note, recorded_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![goal_id, value, note, now_ms],
        )?;
        tx.execute(
            "UPDATE coordinator_goals SET kind_json = ?1, completed = ?2, updated_at_ms = ?3 WHERE id = ?4",
            params![kind_json, i64::from(completed), now_ms, goal_id],
        )?;
        tx.commit()?;

        goal.completed = completed;
        goal.updated_at = ms_to_dt(now_ms);
        Ok(goal)
    }

    /// Returns recorded metric observations for `goal_id` in chronological order.
    pub fn metric_history(&self, goal_id: &str) -> Result<Vec<MetricObservation>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT seq, goal_id, value, note, recorded_at_ms
             FROM goal_metric_observations
             WHERE goal_id = ?1
             ORDER BY seq ASC",
        )?;
        let rows = stmt
            .query_map(params![goal_id], |row| {
                Ok(MetricObservation {
                    seq: row.get(0)?,
                    goal_id: row.get(1)?,
                    value: row.get(2)?,
                    note: row.get(3)?,
                    recorded_at: ms_to_dt(row.get(4)?),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Marks `goal_id` completed, saving `summary` (and updating
    /// `progress_summary` for [`GoalKind::Outcome`] goals).
    pub fn complete_goal(&self, goal_id: &str, summary: &str) -> Result<CoordinatorGoal> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut goal = get_goal_conn(&tx, goal_id)?
            .ok_or_else(|| anyhow!("goal not found: {goal_id}"))?;
        if let GoalKind::Outcome {
            progress_summary, ..
        } = &mut goal.kind
        {
            *progress_summary = summary.to_owned();
        }
        let kind_json = serde_json::to_string(&goal.kind)?;
        let now_ms = Utc::now().timestamp_millis();
        tx.execute(
            "UPDATE coordinator_goals SET kind_json = ?1, completed = 1, summary = ?2, updated_at_ms = ?3 WHERE id = ?4",
            params![kind_json, summary, now_ms, goal_id],
        )?;
        tx.commit()?;
        goal.completed = true;
        goal.updated_at = ms_to_dt(now_ms);
        Ok(goal)
    }

    /// Lists goals, optionally filtered by `coordinator_chat_id`.
    pub fn list_goals(&self, coordinator_chat_id: Option<&str>) -> Result<Vec<CoordinatorGoal>> {
        let conn = self.lock();
        let (sql, param_val) = match coordinator_chat_id {
            Some(chat_id) => (
                "SELECT id, coordinator_chat_id, title, kind_json, swarm_shape, budget_usd, max_concurrent, allowed_models_json, approval, completed, created_at_ms, updated_at_ms
                 FROM coordinator_goals WHERE coordinator_chat_id = ?1 ORDER BY created_at_ms DESC, rowid DESC",
                Some(chat_id.to_owned()),
            ),
            None => (
                "SELECT id, coordinator_chat_id, title, kind_json, swarm_shape, budget_usd, max_concurrent, allowed_models_json, approval, completed, created_at_ms, updated_at_ms
                 FROM coordinator_goals ORDER BY created_at_ms DESC, rowid DESC",
                None,
            ),
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = if let Some(val) = param_val {
            stmt.query_map(params![val], row_to_goal)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            stmt.query_map([], row_to_goal)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    }

    // -------------------------------------------------------------------------
    // Event Wake Policy Router (thread > space > default)
    // -------------------------------------------------------------------------

    /// Returns the built-in default [`WakeAction`] for an event kind.
    pub fn default_wake_action(event: WakeEventKind) -> WakeAction {
        match event {
            WakeEventKind::CiFailed
            | WakeEventKind::CiPassed
            | WakeEventKind::PrReview
            | WakeEventKind::MergeConflict
            | WakeEventKind::Timer => WakeAction::React,
            WakeEventKind::Webhook => WakeAction::KeepAsContext,
        }
    }

    /// Sets or replaces a space-level wake rule override.
    pub fn set_space_wake_rule(&self, space_id: &str, rule: EventWakeRule) -> Result<()> {
        self.set_wake_rule(SCOPE_SPACE, space_id, rule)
    }

    /// Sets or replaces a thread-level wake rule override.
    pub fn set_thread_wake_rule(&self, chat_id: &str, rule: EventWakeRule) -> Result<()> {
        self.set_wake_rule(SCOPE_THREAD, chat_id, rule)
    }

    /// Removes a space-level wake rule override if present.
    pub fn clear_space_wake_rule(&self, space_id: &str, event: WakeEventKind) -> Result<bool> {
        self.clear_wake_rule(SCOPE_SPACE, space_id, event)
    }

    /// Removes a thread-level wake rule override if present.
    pub fn clear_thread_wake_rule(&self, chat_id: &str, event: WakeEventKind) -> Result<bool> {
        self.clear_wake_rule(SCOPE_THREAD, chat_id, event)
    }

    /// Lists configured wake rules for a space.
    pub fn list_space_wake_rules(&self, space_id: &str) -> Result<Vec<EventWakeRule>> {
        self.list_wake_rules(SCOPE_SPACE, space_id)
    }

    /// Lists configured wake rules for a thread.
    pub fn list_thread_wake_rules(&self, chat_id: &str) -> Result<Vec<EventWakeRule>> {
        self.list_wake_rules(SCOPE_THREAD, chat_id)
    }

    /// Evaluates the effective [`WakeAction`] using precedence:
    /// thread override > space override > [`Self::default_wake_action`].
    pub fn evaluate_wake_event(
        &self,
        chat_id: &str,
        space_id: Option<&str>,
        event: WakeEventKind,
    ) -> WakeAction {
        let conn = self.lock();
        let event_key = wake_event_slug(event);
        if let Ok(Some(action_str)) = conn
            .query_row(
                "SELECT action FROM wake_rules WHERE scope_kind = ?1 AND scope_id = ?2 AND event_kind = ?3",
                params![SCOPE_THREAD, chat_id, event_key],
                |row| row.get::<_, String>(0),
            )
            .optional()
        {
            return parse_wake_action(&action_str);
        }
        if let Some(sp) = space_id
            && let Ok(Some(action_str)) = conn
                .query_row(
                    "SELECT action FROM wake_rules WHERE scope_kind = ?1 AND scope_id = ?2 AND event_kind = ?3",
                    params![SCOPE_SPACE, sp, event_key],
                    |row| row.get::<_, String>(0),
                )
                .optional()
        {
            return parse_wake_action(&action_str);
        }
        Self::default_wake_action(event)
    }

    fn set_wake_rule(&self, scope_kind: &str, scope_id: &str, rule: EventWakeRule) -> Result<()> {
        let now_ms = Utc::now().timestamp_millis();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO wake_rules (scope_kind, scope_id, event_kind, action, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(scope_kind, scope_id, event_kind) DO UPDATE SET
                action = excluded.action,
                updated_at_ms = excluded.updated_at_ms",
            params![
                scope_kind,
                scope_id,
                wake_event_slug(rule.event),
                wake_action_slug(rule.action),
                now_ms,
            ],
        )?;
        Ok(())
    }

    fn clear_wake_rule(
        &self,
        scope_kind: &str,
        scope_id: &str,
        event: WakeEventKind,
    ) -> Result<bool> {
        let conn = self.lock();
        let changed = conn.execute(
            "DELETE FROM wake_rules WHERE scope_kind = ?1 AND scope_id = ?2 AND event_kind = ?3",
            params![scope_kind, scope_id, wake_event_slug(event)],
        )?;
        Ok(changed > 0)
    }

    fn list_wake_rules(&self, scope_kind: &str, scope_id: &str) -> Result<Vec<EventWakeRule>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT event_kind, action FROM wake_rules WHERE scope_kind = ?1 AND scope_id = ?2 ORDER BY event_kind ASC",
        )?;
        let rows = stmt
            .query_map(params![scope_kind, scope_id], |row| {
                let ev: String = row.get(0)?;
                let act: String = row.get(1)?;
                Ok(EventWakeRule {
                    event: parse_wake_event(&ev),
                    action: parse_wake_action(&act),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn tighten_dir_mode_0700(dir: &Path, label: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!(
                path = %dir.display(),
                error = %err,
                "failed to set 0o700 permissions on {label}"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, label);
    }
}

fn precreate_private_sqlite_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn tighten_file_mode_0600(path: &Path, label: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to set 0o600 permissions on {label}"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, label);
    }
}

fn tighten_sqlite_sidecars(db_path: &Path) {
    #[cfg(unix)]
    {
        let base = db_path.as_os_str();
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = base.to_os_string();
            sidecar.push(suffix);
            let sidecar_path = Path::new(&sidecar);
            if sidecar_path.exists() {
                tighten_file_mode_0600(sidecar_path, "coordinators db sidecar");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

fn configure_connection(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .context("failed to set coordinators db busy_timeout")?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .context("failed to set coordinators db journal_mode")?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .context("failed to set coordinators db synchronous")?;
    Ok(())
}

fn get_docs_conn(conn: &Connection, coordinator_id: &str) -> Result<CoordinatorDocs> {
    let docs = conn
        .query_row(
            "SELECT agents_md, crew_md, notes_md FROM coordinator_docs WHERE coordinator_id = ?1",
            params![coordinator_id],
            |row| {
                Ok(CoordinatorDocs {
                    agents_md: row.get(0)?,
                    crew_md: row.get(1)?,
                    notes_md: row.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default();
    Ok(docs)
}

fn get_goal_conn(conn: &Connection, goal_id: &str) -> Result<Option<CoordinatorGoal>> {
    conn.query_row(
        "SELECT id, coordinator_chat_id, title, kind_json, swarm_shape, budget_usd, max_concurrent, allowed_models_json, approval, completed, created_at_ms, updated_at_ms
         FROM coordinator_goals WHERE id = ?1",
        params![goal_id],
        row_to_goal,
    )
    .optional()
    .map_err(Into::into)
}

fn row_to_goal(row: &rusqlite::Row<'_>) -> rusqlite::Result<CoordinatorGoal> {
    let kind_json: String = row.get(3)?;
    let kind: GoalKind = serde_json::from_str(&kind_json)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e)))?;
    let shape: Option<String> = row.get(4)?;
    let max_concurrent: Option<i64> = row.get(6)?;
    let models_json: String = row.get(7)?;
    let allowed_models: Vec<String> = serde_json::from_str(&models_json).unwrap_or_default();
    let approval_str: String = row.get(8)?;
    Ok(CoordinatorGoal {
        id: row.get(0)?,
        coordinator_chat_id: row.get(1)?,
        title: row.get(2)?,
        kind,
        swarm_shape: shape.as_deref().and_then(parse_swarm_shape),
        budget_usd: row.get(5)?,
        max_concurrent: max_concurrent.map(|v| v.clamp(0, i64::from(u16::MAX)) as u16),
        allowed_models,
        approval: parse_approval(&approval_str),
        completed: row.get::<_, i64>(9)? != 0,
        created_at: ms_to_dt(row.get(10)?),
        updated_at: ms_to_dt(row.get(11)?),
    })
}

fn ms_to_dt(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_else(Utc::now)
}

fn swarm_shape_slug(shape: SwarmShape) -> &'static str {
    match shape {
        SwarmShape::MetricHillclimb => "metric-hillclimb",
        SwarmShape::BatchSweep => "batch-sweep",
        SwarmShape::MultiPartBuild => "multi-part-build",
    }
}

fn parse_swarm_shape(s: &str) -> Option<SwarmShape> {
    match s {
        "metric-hillclimb" => Some(SwarmShape::MetricHillclimb),
        "batch-sweep" => Some(SwarmShape::BatchSweep),
        "multi-part-build" => Some(SwarmShape::MultiPartBuild),
        _ => None,
    }
}

fn approval_slug(status: ApprovalStatus) -> &'static str {
    match status {
        ApprovalStatus::Proposed => "proposed",
        ApprovalStatus::Approved => "approved",
        ApprovalStatus::Rejected => "rejected",
    }
}

fn parse_approval(s: &str) -> ApprovalStatus {
    match s {
        "approved" => ApprovalStatus::Approved,
        "rejected" => ApprovalStatus::Rejected,
        _ => ApprovalStatus::Proposed,
    }
}

fn wake_event_slug(event: WakeEventKind) -> &'static str {
    match event {
        WakeEventKind::CiFailed => "ci-failed",
        WakeEventKind::CiPassed => "ci-passed",
        WakeEventKind::PrReview => "pr-review",
        WakeEventKind::MergeConflict => "merge-conflict",
        WakeEventKind::Timer => "timer",
        WakeEventKind::Webhook => "webhook",
    }
}

fn parse_wake_event(s: &str) -> WakeEventKind {
    match s {
        "ci-failed" => WakeEventKind::CiFailed,
        "ci-passed" => WakeEventKind::CiPassed,
        "pr-review" => WakeEventKind::PrReview,
        "merge-conflict" => WakeEventKind::MergeConflict,
        "timer" => WakeEventKind::Timer,
        "webhook" => WakeEventKind::Webhook,
        _ => WakeEventKind::Webhook,
    }
}

fn wake_action_slug(action: WakeAction) -> &'static str {
    match action {
        WakeAction::React => "react",
        WakeAction::KeepAsContext => "keep-as-context",
        WakeAction::Ignore => "ignore",
    }
}

fn parse_wake_action(s: &str) -> WakeAction {
    match s {
        "react" => WakeAction::React,
        "keep-as-context" => WakeAction::KeepAsContext,
        "ignore" => WakeAction::Ignore,
        _ => WakeAction::KeepAsContext,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_md_and_crew_md_are_strictly_isolated() {
        let store = CoordinatorStore::in_memory().unwrap();
        store
            .set_docs(
                "coord-1",
                Some("space-1"),
                CoordinatorDocs {
                    agents_md: Some("SECRET COORDINATOR POLICY ONLY".into()),
                    crew_md: Some("Every worker runs targeted tests.".into()),
                    notes_md: Some("Internal roadmap draft.".into()),
                },
            )
            .unwrap();

        let crew = store.build_crew_instructions("coord-1").unwrap();
        assert!(crew.contains("Every worker runs targeted tests."));
        assert!(!crew.contains("SECRET COORDINATOR POLICY ONLY"));
        assert!(!crew.contains("Internal roadmap draft."));

        let coord = store.build_coordinator_instructions("coord-1").unwrap();
        assert!(coord.contains("SECRET COORDINATOR POLICY ONLY"));
        assert!(!coord.contains("Every worker runs targeted tests."));

        store
            .set_doc("coord-1", Some("space-1"), CoordinatorDocKind::Crew, Some("  "))
            .unwrap();
        assert!(store.build_crew_instructions("coord-1").is_none());
        assert!(store.build_crew_instructions("missing").is_none());
    }

    #[test]
    fn goal_proposal_is_hard_gated_until_approved() {
        let store = CoordinatorStore::in_memory().unwrap();
        let goal = store
            .propose_goal(ProposeGoalRequest {
                coordinator_chat_id: "coord-1".into(),
                title: "Ship Wave 2".into(),
                kind: GoalKind::Outcome {
                    criteria: "All unit tests green".into(),
                    progress_summary: String::new(),
                },
                swarm_shape: Some(SwarmShape::MultiPartBuild),
                budget_usd: Some(12.5),
                max_concurrent: Some(4),
                allowed_models: vec!["claude-sonnet".into(), "gpt-5".into()],
            })
            .unwrap();

        assert_eq!(goal.approval, ApprovalStatus::Proposed);
        assert!(!goal.completed);
        assert!(!store.can_spend(&goal.id).unwrap());
        assert!(!store.can_spend("nonexistent").unwrap());

        let rejected = store.decide_goal_approval(&goal.id, false).unwrap();
        assert_eq!(rejected.approval, ApprovalStatus::Rejected);
        assert!(!store.can_spend(&goal.id).unwrap());

        // Re-approving a Rejected goal must be refused.
        assert!(store.decide_goal_approval(&goal.id, true).is_err());

        let goal2 = store
            .propose_goal(ProposeGoalRequest {
                coordinator_chat_id: "coord-1".into(),
                title: "Ship Wave 2 Approved".into(),
                kind: GoalKind::Outcome {
                    criteria: "All unit tests green".into(),
                    progress_summary: String::new(),
                },
                swarm_shape: Some(SwarmShape::MultiPartBuild),
                budget_usd: Some(12.5),
                max_concurrent: Some(4),
                allowed_models: vec!["claude-sonnet".into(), "gpt-5".into()],
            })
            .unwrap();
        let approved = store.decide_goal_approval(&goal2.id, true).unwrap();
        assert_eq!(approved.approval, ApprovalStatus::Approved);
        assert!(store.can_spend(&goal2.id).unwrap());

        let done = store.complete_goal(&goal2.id, "3/3 modules passed").unwrap();
        assert!(done.completed);
        assert!(!store.can_spend(&goal2.id).unwrap());
        // Completed goal approval cannot be mutated.
        assert!(store.decide_goal_approval(&goal2.id, false).is_err());
        match done.kind {
            GoalKind::Outcome {
                progress_summary, ..
            } => assert_eq!(progress_summary, "3/3 modules passed"),
            _ => panic!("expected outcome goal"),
        }

        assert_eq!(store.list_goals(Some("coord-1")).unwrap().len(), 2);
        assert!(store.list_goals(Some("other")).unwrap().is_empty());
    }

    #[test]
    fn metric_goal_tracks_history_and_auto_completes_both_directions() {
        let store = CoordinatorStore::in_memory().unwrap();

        let lower = store
            .propose_goal(ProposeGoalRequest {
                coordinator_chat_id: "coord-1".into(),
                title: "Reduce latency".into(),
                kind: GoalKind::Metric {
                    metric_name: "p95_ms".into(),
                    unit: Some("ms".into()),
                    baseline: 500.0,
                    current: 500.0,
                    target: 200.0,
                    higher_is_better: false,
                },
                swarm_shape: Some(SwarmShape::MetricHillclimb),
                budget_usd: Some(5.0),
                max_concurrent: Some(2),
                allowed_models: vec![],
            })
            .unwrap();

        let g1 = store
            .record_metric_observation(&lower.id, 350.0, "indexed queries")
            .unwrap();
        assert!(!g1.completed);
        let g2 = store
            .record_metric_observation(&lower.id, 180.0, "added cache")
            .unwrap();
        assert!(g2.completed);

        let history = store.metric_history(&lower.id).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].value, 350.0);
        assert_eq!(history[0].note, "indexed queries");
        assert_eq!(history[1].value, 180.0);

        let higher = store
            .propose_goal(ProposeGoalRequest {
                coordinator_chat_id: "coord-1".into(),
                title: "Cache hit rate".into(),
                kind: GoalKind::Metric {
                    metric_name: "hit_rate".into(),
                    unit: Some("%".into()),
                    baseline: 0.6,
                    current: 0.6,
                    target: 0.9,
                    higher_is_better: true,
                },
                swarm_shape: None,
                budget_usd: None,
                max_concurrent: None,
                allowed_models: vec![],
            })
            .unwrap();
        assert!(
            !store
                .record_metric_observation(&higher.id, 0.85, "almost")
                .unwrap()
                .completed
        );
        assert!(
            store
                .record_metric_observation(&higher.id, 0.92, "target hit")
                .unwrap()
                .completed
        );
    }

    #[test]
    fn event_wake_rule_precedence_is_thread_then_space_then_default() {
        let store = CoordinatorStore::in_memory().unwrap();

        // Built-in defaults.
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::CiFailed),
            WakeAction::React
        );
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::CiPassed),
            WakeAction::React
        );
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::PrReview),
            WakeAction::React
        );
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::MergeConflict),
            WakeAction::React
        );
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::Timer),
            WakeAction::React
        );
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::Webhook),
            WakeAction::KeepAsContext
        );

        // Space override beats default.
        store
            .set_space_wake_rule(
                "s1",
                EventWakeRule {
                    event: WakeEventKind::CiPassed,
                    action: WakeAction::Ignore,
                },
            )
            .unwrap();
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::CiPassed),
            WakeAction::Ignore
        );
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s2"), WakeEventKind::CiPassed),
            WakeAction::React
        );

        // Thread override beats space override.
        store
            .set_thread_wake_rule(
                "c1",
                EventWakeRule {
                    event: WakeEventKind::CiPassed,
                    action: WakeAction::KeepAsContext,
                },
            )
            .unwrap();
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::CiPassed),
            WakeAction::KeepAsContext
        );
        assert_eq!(
            store.evaluate_wake_event("c2", Some("s1"), WakeEventKind::CiPassed),
            WakeAction::Ignore
        );

        // Clearing thread override falls back to space rule.
        assert!(store.clear_thread_wake_rule("c1", WakeEventKind::CiPassed).unwrap());
        assert_eq!(
            store.evaluate_wake_event("c1", Some("s1"), WakeEventKind::CiPassed),
            WakeAction::Ignore
        );
        assert_eq!(store.list_space_wake_rules("s1").unwrap().len(), 1);
        assert!(store.list_thread_wake_rules("c1").unwrap().is_empty());
    }

    #[test]
    fn disk_persistence_reopens_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let goal_id = {
            let store = CoordinatorStore::open(dir.path()).unwrap();
            store
                .set_doc("coord-p", Some("sp-p"), CoordinatorDocKind::Crew, Some("rules"))
                .unwrap();
            store
                .propose_goal(ProposeGoalRequest {
                    coordinator_chat_id: "coord-p".into(),
                    title: "Persist".into(),
                    kind: GoalKind::Outcome {
                        criteria: "ok".into(),
                        progress_summary: String::new(),
                    },
                    swarm_shape: None,
                    budget_usd: Some(2.0),
                    max_concurrent: Some(1),
                    allowed_models: vec![],
                })
                .unwrap()
                .id
        };
        let reopened = CoordinatorStore::open(dir.path()).unwrap();
        assert!(reopened.build_crew_instructions("coord-p").unwrap().contains("rules"));
        assert!(!reopened.can_spend(&goal_id).unwrap());
    }

    #[test]
    fn metric_goal_rejects_non_finite_values() {
        let store = CoordinatorStore::in_memory().unwrap();
        for (baseline, current, target) in [
            (f64::NAN, 1.0, 2.0),
            (1.0, f64::INFINITY, 2.0),
            (1.0, 1.0, f64::NEG_INFINITY),
        ] {
            let res = store.propose_goal(ProposeGoalRequest {
                coordinator_chat_id: "coord-1".into(),
                title: "Bad metric".into(),
                kind: GoalKind::Metric {
                    metric_name: "m".into(),
                    unit: None,
                    baseline,
                    current,
                    target,
                    higher_is_better: true,
                },
                swarm_shape: None,
                budget_usd: None,
                max_concurrent: None,
                allowed_models: vec![],
            });
            assert!(res.is_err());
        }

        let ok = store
            .propose_goal(ProposeGoalRequest {
                coordinator_chat_id: "coord-1".into(),
                title: "Finite metric".into(),
                kind: GoalKind::Metric {
                    metric_name: "m".into(),
                    unit: None,
                    baseline: 0.0,
                    current: 0.0,
                    target: 1.0,
                    higher_is_better: true,
                },
                swarm_shape: None,
                budget_usd: None,
                max_concurrent: None,
                allowed_models: vec![],
            })
            .unwrap();
        assert!(store.record_metric_observation(&ok.id, f64::NAN, "bad").is_err());
        assert!(store.record_metric_observation(&ok.id, f64::INFINITY, "bad").is_err());
    }

    #[test]
    fn set_doc_updates_single_column_without_clobbering_siblings() {
        let store = CoordinatorStore::in_memory().unwrap();
        store
            .set_doc("c1", Some("sp1"), CoordinatorDocKind::Agents, Some("agents"))
            .unwrap();
        store
            .set_doc("c1", Some("sp1"), CoordinatorDocKind::Crew, Some("crew"))
            .unwrap();
        let docs = store
            .set_doc("c1", None, CoordinatorDocKind::Notes, Some("notes"))
            .unwrap();
        assert_eq!(docs.agents_md.as_deref(), Some("agents"));
        assert_eq!(docs.crew_md.as_deref(), Some("crew"));
        assert_eq!(docs.notes_md.as_deref(), Some("notes"));
    }

    #[cfg(unix)]
    #[test]
    fn open_sets_private_dir_db_and_sidecar_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store_dir = tmp.path().join("private-coordinators");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _store = CoordinatorStore::open(&store_dir).unwrap();
        assert_eq!(
            std::fs::metadata(&store_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let db_path = store_dir.join(COORDINATORS_DB_FILE);
        assert_eq!(
            std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for suffix in ["-wal", "-shm"] {
            let sidecar = store_dir.join(format!("{COORDINATORS_DB_FILE}{suffix}"));
            if sidecar.exists() {
                assert_eq!(
                    std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
    }
}
