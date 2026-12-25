use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::{Map, Value as Json, json};
use pacific_proto::{
    AgentAccount, AgentAccountsSnapshot, Thread, ThreadConfig, DoneStatus, HarnessId, Model, ReasoningLevel,
    Session, SessionStatus, UserInputAnswer, run_errors::ProviderProblem,
};

pub const USAGE_READ: &str = "usage.read";
pub const ACCOUNTS_READ: &str = "accounts.read";
pub const ACCOUNTS_SWITCH: &str = "accounts.switch";
pub const ACCOUNTS_PIN: &str = "accounts.pin";
pub const MODELS_READ: &str = "models.read";
pub const MODELS_SET: &str = "models.set";
pub const MESSAGES_SEND: &str = "messages.send";
const FILES_READ: &str = "files.read";
const SESSIONS_READ: &str = "sessions.read";

pub const EVENTS: &[&str] = &[
    "usage.changed",
    "usage.threshold",
    "usage.reset",
    "limit.hit",
    "account.switched",
    "account.pinned",
    "account.unpinned",
    "run.preparing",
    "account.signed_out",
    "login.expired",
    "model.changed",
    "models.updated",
    "turn.started",
    "turn.finished",
    "turn.errored",
    "thread.awaiting_input",
    "thread.input_answered",
];

pub fn event_needs(event: &str) -> Option<&'static str> {
    Some(match event {
        "usage.changed" | "usage.threshold" | "usage.reset" | "limit.hit" => USAGE_READ,
        "account.switched" | "account.pinned" | "account.unpinned" | "account.signed_out" | "login.expired" => ACCOUNTS_READ,
        "run.preparing" => ACCOUNTS_PIN,
        "model.changed" | "models.updated" => MODELS_READ,
        "turn.started" | "turn.finished" | "turn.errored" | "thread.awaiting_input" | "thread.input_answered" => {
            SESSIONS_READ
        }
        _ => return None,
    })
}

#[derive(Debug, Clone)]
pub struct Pacing {
    pub refresh_gap: Duration,
    pub idle_wait: Duration,
    pub prepare_wait: Duration,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            refresh_gap: Duration::from_secs(5 * 60),
            idle_wait: Duration::from_secs(30 * 60),
            prepare_wait: Duration::from_secs(3),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub reason: &'static str,
    pub message: String,
}

impl Refused {
    fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }

    pub fn text(&self) -> String {
        format!("{}: {}", self.reason, self.message)
    }
}

pub mod reason {
    pub const NOT_ALLOWED: &str = "not_allowed";
    pub const PACED: &str = "paced";
    pub const ALREADY: &str = "already";
    pub const LOOP: &str = "loop";
    pub const NOT_FOUND: &str = "not_found";
    pub const BAD_CALL: &str = "bad_call";
    pub const FAILED: &str = "failed";
}

pub trait AgentHost: Send + Sync + 'static {
    fn accounts(&self, force: bool) -> BoxFuture<'static, Result<AgentAccountsSnapshot, String>>;
    fn activate(&self, harness: HarnessId, account: String) -> BoxFuture<'static, Result<AgentAccountsSnapshot, String>>;
    fn models(&self, harness: HarnessId) -> BoxFuture<'static, Result<Vec<Model>, String>>;
    fn threads(&self) -> Vec<Thread>;
    fn sessions(&self) -> Vec<Session>;
    fn set_thread_config(&self, thread: &str, config: ThreadConfig) -> Result<(), String>;
    fn status(&self, _thread: &str) -> Option<SessionStatus> {
        None
    }
    fn deliver(&self, _thread: &str, _text: &str, _attachments: Vec<String>, _how: Delivery) -> Result<String, String> {
        Err("Sending messages isn't available on this device".into())
    }
    fn create_thread(&self, _new: &NewThread) -> Result<(), String> {
        Err("Starting threads isn't available on this device".into())
    }
    fn pending_input(&self, _thread: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn answer(&self, _thread: &str, _request: &str, _answers: Vec<UserInputAnswer>) -> Result<String, String> {
        Err("Answering isn't available on this device".into())
    }
    fn mark_sent_by(&self, _thread: &str, _id: &str, _by: Json) {}
    fn default_harness(&self) -> Option<HarnessId> {
        None
    }
    fn pin_mechanism(&self, _account: &AgentAccount) -> Option<&'static str> {
        None
    }
    fn pins(&self) -> Vec<Pin> {
        Vec::new()
    }
    fn set_pin(&self, _harness: HarnessId, _thread: &str, _account: Option<&str>) -> Result<(), String> {
        Err("Pinning isn't available on this device".into())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pin {
    pub thread: String,
    pub harness: HarnessId,
    pub account: String,
    pub since: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Run,
    Steer,
    Queue,
}

impl Delivery {
    pub fn word(self) -> &'static str {
        match self {
            Delivery::Run => "run",
            Delivery::Steer => "steer",
            Delivery::Queue => "queue",
        }
    }
}

#[derive(Debug, Clone)]
pub struct NewThread {
    pub thread_id: String,
    pub device: Option<String>,
    pub project: Option<String>,
    pub config: ThreadConfig,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Grant {
    pub name: String,
    pub allowed: Vec<String>,
}

impl Grant {
    fn allows(&self, permission: &str) -> bool {
        self.allowed.iter().any(|p| p == permission)
    }
}

pub trait Sink: Send + Sync + 'static {
    fn grants(&self, plugin: &str) -> Option<Grant>;
    fn to_window(&self, plugin: &str, listener: &str, event: &str, data: Json);
    fn to_service(&self, plugin: &str, listener: &str, event: &str, data: Json) -> BoxFuture<'static, Result<(), String>>;
    fn ask_service(&self, _plugin: &str, _listener: &str, _event: &str, _data: Json) -> BoxFuture<'static, Result<Json, String>> {
        Box::pin(async { Err("its service isn't running here".into()) })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    Window,
    Service,
}

#[derive(Debug, Clone)]
struct Listener {
    key: String,
    event: String,
    said: String,
    opts: Json,
}

#[derive(Debug, Clone)]
struct By {
    plugin: String,
    name: String,
}

impl By {
    fn json(&self) -> Json {
        json!({ "plugin": self.plugin, "name": self.name })
    }
}

#[derive(Debug, Clone)]
struct PendingSwitch {
    account: String,
    by: By,
    until: Instant,
}

type ThreadModel = (Option<String>, Option<ReasoningLevel>, Map<String, Json>);

#[derive(Default)]
struct State {
    listeners: BTreeMap<(String, Target), Vec<Listener>>,
    below: HashMap<(String, Target, String, String, String, String), bool>,
    accounts: Option<AgentAccountsSnapshot>,
    sessions: Option<HashMap<String, SessionStatus>>,
    outcomes: HashMap<String, Option<DoneStatus>>,
    threads: Option<HashMap<String, ThreadModel>>,
    models: HashMap<String, Vec<String>>,
    problems: HashMap<String, ProviderProblem>,
    refreshed_at: HashMap<String, Instant>,
    pending: HashMap<(String, String), PendingSwitch>,
    switch_by: HashMap<String, (String, By)>,
    model_by: HashMap<String, By>,
    turn_by: HashMap<String, By>,
    queued_by: HashMap<String, By>,
    declined: HashSet<(String, HarnessId)>,
    replies: HashMap<String, String>,
    actions: HashMap<String, VecDeque<Json>>,
    notices: HashMap<String, VecDeque<String>>,
    failures: HashMap<(String, Target, String), u32>,
    echoed: HashMap<String, Instant>,
    chain: HashMap<String, u32>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

const ACTIONS_KEPT: usize = 20;
const NOTICES_KEPT: usize = 5;
const MAX_REPLY_BYTES: usize = 16 * 1024;
const MESSAGES_READ: &str = "messages.read";

pub const LOOP_HOPS: u32 = 16;
const LOOP_WINDOW: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Agents {
    inner: Arc<Inner>,
}

struct Inner {
    host: Mutex<Option<Arc<dyn AgentHost>>>,
    sink: Mutex<Option<Arc<dyn Sink>>>,
    pacing: Pacing,
    state: Mutex<State>,
    preparing: tokio::sync::Mutex<()>,
}

#[derive(Debug, Clone)]
struct Raw {
    event: &'static str,
    data: Map<String, Json>,
    extra: Vec<(&'static str, &'static str, Json)>,
}

impl Raw {
    fn new(event: &'static str, data: Json) -> Self {
        Self {
            event,
            data: data.as_object().cloned().unwrap_or_default(),
            extra: Vec::new(),
        }
    }

    fn with(mut self, permission: &'static str, field: &'static str, value: Json) -> Self {
        if !value.is_null() {
            self.extra.push((permission, field, value));
        }
        self
    }

    fn fitted(&self, grant: &Grant) -> Option<Json> {
        if !grant.allows(event_needs(self.event)?) {
            return None;
        }
        let mut data = self.data.clone();
        data.retain(|_, v| !v.is_null());
        for (permission, field, value) in &self.extra {
            if grant.allows(permission) {
                data.insert((*field).to_owned(), value.clone());
            }
        }
        Some(Json::Object(data))
    }
}

fn matches(opts: &Json, data: &Json) -> bool {
    ["provider", "account", "window", "thread"].iter().all(|key| match opts.get(*key).and_then(Json::as_str) {
        None => true,
        Some(want) => data.get(*key).and_then(Json::as_str).is_none_or(|have| have.eq_ignore_ascii_case(want)),
    })
}

fn in_both_words(mut data: Json) -> Json {
    if let Some(rows) = data.as_array_mut() {
        rows.iter_mut().for_each(|row| *row = in_both_words(row.take()));
    } else if let Some(thread) = data.get("thread").cloned() {
        data["chat"] = thread;
    }
    data
}

fn current_event(event: &str) -> String {
    event.strip_prefix("chat.").map_or_else(|| event.to_owned(), |rest| format!("thread.{rest}"))
}

fn percent(fraction: f32) -> f64 {
    (f64::from(fraction.clamp(0.0, 1.0)) * 1000.0).round() / 10.0
}

fn window_json(w: &pacific_proto::AgentUsageWindow) -> Json {
    json!({
        "label": w.label,
        "used": percent(w.used_fraction),
        "remaining": ((100.0 - percent(w.used_fraction)) * 10.0).round() / 10.0,
        "resets_at": w.resets_at.map(|t| t.timestamp_millis()),
    })
}

fn usage_row(a: &AgentAccount) -> Json {
    let limited_until = a
        .usage_windows
        .iter()
        .filter(|w| w.used_fraction >= 1.0)
        .filter_map(|w| w.resets_at.map(|t| t.timestamp_millis()))
        .filter(|at| *at > crate::now_ms())
        .max();
    let mut row = json!({
        "provider": a.harness.as_str(),
        "account": a.id,
        "active": a.active,
        "windows": a.usage_windows.iter().map(window_json).collect::<Vec<_>>(),
    });
    if let Some(plan) = &a.plan_label {
        row["plan"] = json!(plan);
    }
    if let Some(at) = a.usage_fetched_at {
        row["fetched_at"] = json!(at);
    }
    if let Some(error) = &a.usage_error {
        row["error"] = json!(error);
    }
    if let Some(until) = limited_until {
        row["limited_until"] = json!(until);
    }
    row
}

fn signed_out(error: &Option<String>) -> bool {
    error.as_deref().is_some_and(|e| {
        pacific_proto::run_errors::provider_problem(e) == Some(ProviderProblem::SignedOut)
            || e.to_ascii_lowercase().contains("sign in")
    })
}

fn account_row(a: &AgentAccount, mechanism: Option<&'static str>) -> Json {
    let mut row = json!({
        "provider": a.harness.as_str(),
        "account": a.id,
        "active": a.active,
        "switchable": a.switchable,
        "pinnable": mechanism.is_some(),
        "signed_out": signed_out(&a.usage_error),
    });
    if let Some(mechanism) = mechanism {
        row["mechanism"] = json!(mechanism);
    }
    for (key, value) in [
        ("email", &a.email),
        ("name", &a.display_name),
        ("organization", &a.organization),
        ("plan", &a.plan_label),
    ] {
        if let Some(v) = value {
            row[key] = json!(v);
        }
    }
    row
}

fn provider_arg(args: &Json, key: &str) -> Result<Option<HarnessId>, Refused> {
    match args.get(key).and_then(Json::as_str).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(slug) => HarnessId::from_slug(slug)
            .map(Some)
            .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("There's no provider \"{slug}\""))),
    }
}

fn effort_word(level: ReasoningLevel) -> String {
    serde_json::to_value(level)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn model_row(m: &Model) -> Json {
    json!({
        "id": m.id,
        "label": m.label,
        "description": m.description,
        "efforts": m.reasoning_levels.iter().map(|l| effort_word(*l)).collect::<Vec<_>>(),
        "options": m.options.iter().map(|o| json!({
            "id": o.id,
            "label": o.label,
            "default": o.default_choice,
            "choices": o.choices.iter().map(|c| json!({ "id": c.id, "label": c.label })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

fn thread_model_json(thread: &str, config: &ThreadConfig) -> Json {
    json!({
        "thread": thread,
        "provider": config.harness.as_str(),
        "model": config.model,
        "effort": config.reasoning.map(effort_word),
        "options": config.model_options,
    })
}

fn active(snapshot: &AgentAccountsSnapshot, harness: HarnessId) -> Option<&AgentAccount> {
    snapshot.accounts.iter().find(|a| a.harness == harness && a.active)
}

impl Default for Agents {
    fn default() -> Self {
        Self::new(Pacing::default())
    }
}

impl Agents {
    pub fn new(pacing: Pacing) -> Self {
        Self {
            inner: Arc::new(Inner {
                host: Mutex::new(None),
                sink: Mutex::new(None),
                pacing,
                state: Mutex::new(State::default()),
                preparing: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn set_host(&self, host: Arc<dyn AgentHost>) {
        *lock(&self.inner.host) = Some(host);
    }

    pub fn shutdown(&self) {
        lock(&self.inner.host).take();
    }

    pub fn set_sink(&self, sink: Arc<dyn Sink>) {
        *lock(&self.inner.sink) = Some(sink);
    }

    fn host(&self) -> Result<Arc<dyn AgentHost>, Refused> {
        lock(&self.inner.host)
            .clone()
            .ok_or_else(|| Refused::new(reason::FAILED, "Usage, accounts and models aren't available on this device"))
    }

    fn sink(&self) -> Option<Arc<dyn Sink>> {
        lock(&self.inner.sink).clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.inner.state)
    }

    pub async fn call(&self, plugin: &str, args: Json) -> Result<Json, Refused> {
        self.run(plugin, args).await.map(in_both_words)
    }

    async fn run(&self, plugin: &str, args: Json) -> Result<Json, Refused> {
        let grant = self
            .sink()
            .and_then(|s| s.grants(plugin))
            .ok_or_else(|| Refused::new(reason::NOT_ALLOWED, format!("{plugin} isn't on here")))?;
        let op = args.get("op").and_then(Json::as_str).unwrap_or_default().to_owned();
        let need = |permission: &str, what: &str| {
            if grant.allows(permission) {
                Ok(())
            } else {
                Err(Refused::new(
                    reason::NOT_ALLOWED,
                    format!("{} wasn't allowed to {what} on this device (it needs \"{permission}\")", grant.name),
                ))
            }
        };
        let by = By {
            plugin: plugin.to_owned(),
            name: grant.name.clone(),
        };
        match op.as_str() {
            "usage" => {
                need(USAGE_READ, "see your agents' usage")?;
                let provider = provider_arg(&args, "provider")?;
                let snapshot = self.read_accounts(false).await?;
                Ok(json!(
                    snapshot
                        .accounts
                        .iter()
                        .filter(|a| provider.is_none_or(|p| a.harness == p))
                        .map(usage_row)
                        .collect::<Vec<_>>()
                ))
            }
            "usage_refresh" => {
                need(USAGE_READ, "see your agents' usage")?;
                {
                    let mut st = self.state();
                    let now = Instant::now();
                    if let Some(at) = st.refreshed_at.get(plugin)
                        && now.duration_since(*at) < self.inner.pacing.refresh_gap
                    {
                        let wait = self.inner.pacing.refresh_gap - now.duration_since(*at);
                        return Err(Refused::new(
                            reason::PACED,
                            format!("Usage was read again for {} {} s ago; try in {} s", grant.name, now.duration_since(*at).as_secs(), wait.as_secs()),
                        ));
                    }
                    st.refreshed_at.insert(plugin.to_owned(), now);
                }
                let snapshot = self.read_accounts(true).await?;
                Ok(json!(snapshot.accounts.iter().map(usage_row).collect::<Vec<_>>()))
            }
            "accounts" => {
                need(ACCOUNTS_READ, "see your agents' accounts")?;
                let provider = provider_arg(&args, "provider")?;
                let snapshot = self.read_accounts(false).await?;
                let host = self.host()?;
                Ok(json!(
                    snapshot
                        .accounts
                        .iter()
                        .filter(|a| provider.is_none_or(|p| a.harness == p))
                        .map(|a| account_row(a, host.pin_mechanism(a)))
                        .collect::<Vec<_>>()
                ))
            }
            "pin_account" => {
                need(ACCOUNTS_PIN, "run your threads on saved accounts")?;
                self.pin_account(&by, &args).await
            }
            "pins" => {
                need(ACCOUNTS_READ, "see your agents' accounts")?;
                let provider = provider_arg(&args, "provider")?;
                let names = grant.allows(SESSIONS_READ);
                Ok(json!(
                    self.host()?
                        .pins()
                        .iter()
                        .filter(|p| provider.is_none_or(|h| p.harness == h))
                        .map(|p| {
                            let mut row = json!({ "provider": p.harness.as_str(), "account": p.account, "since": p.since });
                            if names {
                                row["thread"] = json!(p.thread);
                            }
                            row
                        })
                        .collect::<Vec<_>>()
                ))
            }
            "switch_account" => {
                need(ACCOUNTS_SWITCH, "switch your agents' accounts")?;
                self.switch(&by, &args).await
            }
            "models" => {
                need(MODELS_READ, "see your agents' models")?;
                let harness = provider_arg(&args, "harness")?
                    .ok_or_else(|| Refused::new(reason::BAD_CALL, "Say which harness's models"))?;
                let models = self.read_models(harness).await?;
                Ok(json!(models.iter().map(model_row).collect::<Vec<_>>()))
            }
            "thread_model" | "chat_model" => {
                need(MODELS_READ, "see your agents' models")?;
                let thread = self.thread(&args)?;
                let config = thread
                    .config
                    .as_ref()
                    .ok_or_else(|| Refused::new(reason::NOT_FOUND, "That thread hasn't chosen a model yet"))?;
                Ok(thread_model_json(&thread.id, config))
            }
            "set_model" => {
                need(MODELS_SET, "change your threads' models")?;
                self.set_model(&by, &args).await
            }
            "send_message" => {
                need(MESSAGES_SEND, "send messages in your threads")?;
                if args.get("attachments").and_then(Json::as_array).is_some_and(|a| !a.is_empty()) {
                    need(FILES_READ, "attach files")?;
                }
                self.send_message(&by, &args)
            }
            "new_thread" | "new_chat" => {
                need(MESSAGES_SEND, "start threads")?;
                self.new_thread(&by, &args).await
            }
            "answer" => {
                need(MESSAGES_SEND, "answer your threads' questions")?;
                self.answer(&by, &args)
            }
            "set_default_model" => {
                need(MODELS_SET, "change your threads' models")?;
                let harness = provider_arg(&args, "harness")?
                    .ok_or_else(|| Refused::new(reason::BAD_CALL, "Say which harness's default"))?;
                let model = args.get("model").and_then(Json::as_str).unwrap_or_default().to_owned();
                let models = self.read_models(harness).await?;
                let found = models
                    .iter()
                    .find(|m| m.id == model)
                    .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("{} has no model \"{model}\"", harness.as_str())))?;
                let effort = self.effort(found, &args)?;
                self.loop_guard(&by)?;
                let data = json!({
                    "default": true,
                    "provider": harness.as_str(),
                    "model": model,
                    "effort": effort.map(effort_word),
                    "by": by.json(),
                });
                self.record(&by, json!({ "op": "set_default_model", "provider": harness.as_str(), "model": model }));
                self.tell(vec![Raw::new("model.changed", data.clone())]);
                Ok(data)
            }
            "" => Err(Refused::new(reason::BAD_CALL, "Say which op")),
            other => Err(Refused::new(reason::BAD_CALL, format!("\"{other}\" isn't an op"))),
        }
    }

    async fn read_accounts(&self, force: bool) -> Result<AgentAccountsSnapshot, Refused> {
        let snapshot = self
            .host()?
            .accounts(force)
            .await
            .map_err(|why| Refused::new(reason::FAILED, why))?;
        self.observe_accounts(&snapshot);
        Ok(snapshot)
    }

    async fn read_models(&self, harness: HarnessId) -> Result<Vec<Model>, Refused> {
        let models = self
            .host()?
            .models(harness)
            .await
            .map_err(|why| Refused::new(reason::FAILED, why))?;
        self.observe_models(harness, &models);
        Ok(models)
    }

    fn thread(&self, args: &Json) -> Result<Thread, Refused> {
        let id = args.get("thread").or_else(|| args.get("chat")).and_then(Json::as_str).unwrap_or_default();
        if id.is_empty() {
            return Err(Refused::new(reason::BAD_CALL, "Say which thread"));
        }
        self.host()?
            .threads()
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("There's no thread {id}")))
    }

    fn busy(&self, host: &dyn AgentHost, harness: HarnessId) -> bool {
        let threads: HashMap<String, HarnessId> = host
            .threads()
            .into_iter()
            .filter_map(|c| Some((c.id, c.config?.harness)))
            .collect();
        host.sessions().iter().any(|s| {
            matches!(s.status, SessionStatus::Working | SessionStatus::AwaitingInput)
                && threads.get(&s.thread_id) == Some(&harness)
        })
    }

    async fn switch(&self, by: &By, args: &Json) -> Result<Json, Refused> {
        let harness = provider_arg(args, "provider")?
            .ok_or_else(|| Refused::new(reason::BAD_CALL, "Say which provider's account"))?;
        let account = args.get("account").and_then(Json::as_str).unwrap_or_default().to_owned();
        if account.is_empty() {
            return Err(Refused::new(reason::BAD_CALL, "Say which account"));
        }
        let host = self.host()?;
        let snapshot = self.read_accounts(false).await?;
        let target = snapshot
            .accounts
            .iter()
            .find(|a| a.harness == harness && a.id == account)
            .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("There's no saved {} account {account}", harness.as_str())))?;
        if target.active {
            return Err(Refused::new(reason::ALREADY, "That account is the active one already"));
        }
        if !target.switchable {
            return Err(Refused::new(reason::FAILED, "Pacific can't switch to that account"));
        }
        self.loop_guard(by)?;
        if args.get("when_idle").and_then(Json::as_bool) == Some(true) && self.busy(host.as_ref(), harness) {
            self.state().pending.insert(
                (by.plugin.clone(), harness.as_str().to_owned()),
                PendingSwitch {
                    account: account.clone(),
                    by: by.clone(),
                    until: Instant::now() + self.inner.pacing.idle_wait,
                },
            );
            self.record(by, json!({ "op": "switch_account", "provider": harness.as_str(), "account": account, "waiting": true }));
            return Ok(json!({ "status": "waiting", "provider": harness.as_str(), "account": account }));
        }
        self.activate(by, harness, &account).await
    }

    async fn pin_account(&self, by: &By, args: &Json) -> Result<Json, Refused> {
        let harness = provider_arg(args, "provider")?
            .ok_or_else(|| Refused::new(reason::BAD_CALL, "Say which provider's account"))?;
        let thread = self.thread(args)?.id;
        let account = args.get("account").and_then(Json::as_str).filter(|a| !a.is_empty());
        let host = self.host()?;
        let current = host.pins().into_iter().find(|p| p.harness == harness && p.thread == thread);
        let Some(account) = account else {
            let current = current.ok_or_else(|| Refused::new(reason::ALREADY, "That thread isn't pinned to an account"))?;
            self.loop_guard(by)?;
            host.set_pin(harness, &thread, None).map_err(|why| Refused::new(reason::FAILED, why))?;
            self.record(by, json!({ "op": "pin_account", "provider": harness.as_str(), "thread": thread }));
            self.tell_unpinned(harness, &current.account, &thread, Some(by), None);
            return Ok(json!({ "provider": harness.as_str(), "thread": thread }));
        };
        let snapshot = self.read_accounts(false).await?;
        let target = snapshot
            .accounts
            .iter()
            .find(|a| a.harness == harness && a.id == account)
            .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("There's no saved {} account {account}", harness.as_str())))?;
        if host.pin_mechanism(target).is_none() {
            return Err(Refused::new(reason::FAILED, "Pacific can't run a thread on that account on this device"));
        }
        if current.as_ref().is_some_and(|p| p.account == account) {
            return Err(Refused::new(reason::ALREADY, "That thread runs on that account already"));
        }
        self.loop_guard(by)?;
        self.apply_pin(by, harness, &thread, account, current.map(|p| p.account))
    }

    fn apply_pin(&self, by: &By, harness: HarnessId, thread: &str, account: &str, from: Option<String>) -> Result<Json, Refused> {
        self.host()?
            .set_pin(harness, thread, Some(account))
            .map_err(|why| Refused::new(reason::FAILED, why))?;
        self.record(by, json!({ "op": "pin_account", "provider": harness.as_str(), "thread": thread, "account": account }));
        self.tell(vec![
            Raw::new("account.pinned", json!({ "provider": harness.as_str(), "account": account, "from": from, "by": by.json() }))
                .with(SESSIONS_READ, "thread", json!(thread)),
        ]);
        Ok(json!({ "provider": harness.as_str(), "account": account, "thread": thread }))
    }

    fn tell_unpinned(&self, harness: HarnessId, account: &str, thread: &str, by: Option<&By>, why: Option<&str>) {
        let mut data = json!({ "provider": harness.as_str(), "account": account });
        if let Some(by) = by {
            data["by"] = by.json();
        }
        if let Some(why) = why {
            data["reason"] = json!(why);
        }
        self.tell(vec![Raw::new("account.unpinned", data).with(SESSIONS_READ, "thread", json!(thread))]);
    }

    pub async fn preparing(&self, harness: HarnessId, thread: &str) -> Option<String> {
        let (host, sink) = (self.host().ok()?, self.sink()?);
        let _one_at_a_time = self.inner.preparing.lock().await;
        let listeners: Vec<(String, String)> = {
            let st = self.state();
            if st.declined.contains(&(thread.to_owned(), harness)) {
                return None;
            }
            st.listeners
                .iter()
                .filter(|((_, target), _)| *target == Target::Service)
                .flat_map(|((plugin, _), list)| {
                    list.iter()
                        .filter(|l| l.event == "run.preparing" && matches(&l.opts, &json!({ "provider": harness.as_str() })))
                        .map(move |l| (plugin.clone(), l.key.clone()))
                })
                .collect()
        };
        if listeners.is_empty() || host.pins().iter().any(|p| p.harness == harness && p.thread == thread) {
            return None;
        }
        let snapshot = self.read_accounts(false).await.ok()?;
        if !snapshot.accounts.iter().any(|a| a.harness == harness && host.pin_mechanism(a).is_some()) {
            return None;
        }
        let mut chosen = None;
        for (plugin, key) in listeners {
            let Some(grant) = sink.grants(&plugin).filter(|g| g.allows(ACCOUNTS_PIN)) else { continue };
            let by = By { plugin: plugin.clone(), name: grant.name.clone() };
            let mut data = json!({ "provider": harness.as_str() });
            if grant.allows(SESSIONS_READ) {
                data["thread"] = json!(thread);
            }
            let asked = tokio::time::timeout(
                self.inner.pacing.prepare_wait,
                sink.ask_service(&plugin, &key, "run.preparing", in_both_words(data)),
            )
            .await;
            let answer = match asked {
                Err(_) => {
                    self.notice(&plugin, format!("Its run.preparing listener didn't answer in {} s, so a thread ran without it", self.inner.pacing.prepare_wait.as_secs().max(1)));
                    continue;
                }
                Ok(Err(why)) => {
                    self.notice(&plugin, format!("Its run.preparing listener failed: {why}"));
                    continue;
                }
                Ok(Ok(answer)) => answer,
            };
            let Some(account) = answer.get("account").and_then(Json::as_str).map(str::to_owned) else { continue };
            let usable = snapshot
                .accounts
                .iter()
                .find(|a| a.harness == harness && a.id == account)
                .is_some_and(|a| host.pin_mechanism(a).is_some());
            if !usable {
                self.notice(&plugin, format!("Its run.preparing answer named {account}, which can't be pinned here"));
                continue;
            }
            if self.loop_guard(&by).is_err() {
                continue;
            }
            if self.apply_pin(&by, harness, thread, &account, None).is_ok() {
                chosen = Some(account);
                break;
            }
        }
        if chosen.is_none() {
            self.state().declined.insert((thread.to_owned(), harness));
        }
        chosen
    }

    async fn activate(&self, by: &By, harness: HarnessId, account: &str) -> Result<Json, Refused> {
        let host = self.host()?;
        self.state()
            .switch_by
            .insert(harness.as_str().to_owned(), (account.to_owned(), by.clone()));
        tracing::info!(plugin = %by.plugin, provider = harness.as_str(), "plugins: switching the active account");
        let snapshot = match host.activate(harness, account.to_owned()).await {
            Ok(snapshot) => snapshot,
            Err(why) => {
                self.state().switch_by.remove(harness.as_str());
                return Err(Refused::new(reason::FAILED, why));
            }
        };
        self.record(by, json!({ "op": "switch_account", "provider": harness.as_str(), "account": account }));
        self.observe_accounts(&snapshot);
        Ok(json!({ "status": "switched", "provider": harness.as_str(), "account": account }))
    }

    fn effort(&self, model: &Model, args: &Json) -> Result<Option<ReasoningLevel>, Refused> {
        let Some(word) = args.get("effort").and_then(Json::as_str).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        model
            .reasoning_levels
            .iter()
            .copied()
            .find(|l| effort_word(*l) == word)
            .map(Some)
            .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("{} has no effort \"{word}\"", model.id)))
    }

    async fn set_model(&self, by: &By, args: &Json) -> Result<Json, Refused> {
        let thread = self.thread(args)?;
        let mut config = thread
            .config
            .clone()
            .ok_or_else(|| Refused::new(reason::NOT_FOUND, "That thread hasn't chosen a provider yet"))?;
        if let Some(asked) = args.get("provider").and_then(Json::as_str)
            && asked != config.harness.as_str()
        {
            return Err(Refused::new(reason::BAD_CALL, "A plugin changes a thread's model on its own provider only"));
        }
        let models = self.read_models(config.harness).await?;
        let model_id = args
            .get("model")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .or_else(|| config.model.clone())
            .or_else(|| models.iter().find(|m| m.default).or(models.first()).map(|m| m.id.clone()))
            .unwrap_or_default();
        let model = models.iter().find(|m| m.id == model_id).ok_or_else(|| {
            Refused::new(reason::NOT_FOUND, format!("{} has no model \"{model_id}\"", config.harness.as_str()))
        })?;
        let effort = self.effort(model, args)?;
        let mut options = config.model_options.clone();
        for (id, choice) in args.get("options").and_then(Json::as_object).into_iter().flatten() {
            let option = model
                .options
                .iter()
                .find(|o| o.id == *id)
                .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("{} has no option \"{id}\"", model.id)))?;
            let choice = choice.as_str().unwrap_or_default();
            if !option.choices.iter().any(|c| c.id == choice) {
                return Err(Refused::new(reason::NOT_FOUND, format!("{id} has no choice \"{choice}\"")));
            }
            options.insert(id.clone(), json!(choice));
        }
        let changed_model = config.model.as_deref() != Some(model.id.as_str());
        config.model = Some(model.id.clone());
        if let Some(effort) = effort {
            config.reasoning = Some(effort);
        } else if changed_model && config.reasoning.is_some_and(|r| !model.reasoning_levels.contains(&r)) {
            config.reasoning = None;
        }
        config.model_options = options;
        if thread.config.as_ref() == Some(&config) {
            return Err(Refused::new(reason::ALREADY, "That thread has that model already"));
        }
        self.loop_guard(by)?;
        let host = self.host()?;
        self.state().model_by.insert(thread.id.clone(), by.clone());
        if let Err(why) = host.set_thread_config(&thread.id, config.clone()) {
            self.state().model_by.remove(&thread.id);
            return Err(Refused::new(reason::FAILED, why));
        }
        tracing::info!(plugin = %by.plugin, thread = %thread.id, "plugins: set a thread's model");
        self.record(by, json!({ "op": "set_model", "thread": thread.id, "model": config.model }));
        Ok(json!({ "status": "set", "applies": "next_turn", "model": thread_model_json(&thread.id, &config) }))
    }

    fn send_message(&self, by: &By, args: &Json) -> Result<Json, Refused> {
        let text = args.get("text").and_then(Json::as_str).unwrap_or_default().trim().to_owned();
        if text.is_empty() {
            return Err(Refused::new(reason::BAD_CALL, "A message needs its text"));
        }
        let thread = self.thread(args)?;
        if thread.config.is_none() {
            return Err(Refused::new(reason::NOT_FOUND, "That thread hasn't chosen a provider yet"));
        }
        let attachments: Vec<String> = args
            .get("attachments")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().or_else(|| a.get("path").and_then(Json::as_str)).map(str::to_owned))
            .filter(|p| !p.is_empty())
            .collect();
        let host = self.host()?;
        let status = host.status(&thread.id);
        let running = matches!(status, Some(SessionStatus::Working | SessionStatus::AwaitingInput));
        let how = match args.get("mode").and_then(Json::as_str).unwrap_or("queue") {
            _ if !running => Delivery::Run,
            "queue" | "" => Delivery::Queue,
            "steer" if status == Some(SessionStatus::Working) => Delivery::Steer,
            "steer" => {
                return Err(Refused::new(
                    reason::BAD_CALL,
                    "That thread is waiting for an answer: answer it (pacific.answer), or queue this",
                ));
            }
            other => return Err(Refused::new(reason::BAD_CALL, format!("\"{other}\" isn't a mode: \"queue\" or \"steer\""))),
        };
        self.loop_guard(by)?;
        let id = host.deliver(&thread.id, &text, attachments, how).map_err(|why| Refused::new(reason::FAILED, why))?;
        self.attribute(by, &thread.id, &id, how);
        tracing::info!(plugin = %by.plugin, thread = %thread.id, delivery = how.word(), "plugins: sent a message");
        Ok(json!({ "status": "sent", "thread": thread.id, "delivery": how.word(), "id": id }))
    }

    fn attribute(&self, by: &By, thread: &str, id: &str, how: Delivery) {
        if let Ok(host) = self.host() {
            host.mark_sent_by(thread, id, json!({ "plugin": by.plugin, "name": by.name, "kind": how.word(), "at": crate::now_ms() }));
        }
        {
            let mut st = self.state();
            match how {
                Delivery::Queue => st.queued_by.insert(thread.to_owned(), by.clone()),
                Delivery::Run | Delivery::Steer => st.turn_by.insert(thread.to_owned(), by.clone()),
            };
        }
        self.record(by, json!({ "op": "send_message", "thread": thread, "id": id, "delivery": how.word() }));
    }

    async fn new_thread(&self, by: &By, args: &Json) -> Result<Json, Refused> {
        let prompt = args.get("prompt").and_then(Json::as_str).unwrap_or_default().trim().to_owned();
        if prompt.is_empty() {
            return Err(Refused::new(reason::BAD_CALL, "A new thread needs its first message (prompt)"));
        }
        let host = self.host()?;
        let harness = match provider_arg(args, "harness")? {
            Some(h) => h,
            None => host
                .default_harness()
                .ok_or_else(|| Refused::new(reason::BAD_CALL, "Say which harness the thread runs"))?,
        };
        let asked_model = args.get("model").and_then(Json::as_str).filter(|m| !m.is_empty());
        let asked_effort = args.get("effort").and_then(Json::as_str).filter(|e| !e.is_empty());
        let (model, reasoning) = if asked_model.is_some() || asked_effort.is_some() {
            let models = self.read_models(harness).await?;
            let found = match asked_model {
                Some(id) => models.iter().find(|m| m.id == id).ok_or_else(|| {
                    Refused::new(reason::NOT_FOUND, format!("{} has no model \"{id}\"", harness.as_str()))
                })?,
                None => models
                    .first()
                    .ok_or_else(|| Refused::new(reason::NOT_FOUND, format!("{} lists no models", harness.as_str())))?,
            };
            (asked_model.map(str::to_owned), self.effort(found, args)?)
        } else {
            (None, None)
        };
        let text = |key: &str| args.get(key).and_then(Json::as_str).filter(|s| !s.trim().is_empty()).map(str::to_owned);
        let new = NewThread {
            thread_id: crate::new_id(),
            device: text("device"),
            project: text("project"),
            config: ThreadConfig {
                harness,
                model,
                reasoning,
                unrecognized_reasoning: None,
                unrecognized_sandbox: None,
                model_options: Map::new(),
                sandbox: pacific_proto::SandboxLevel::WorkspaceWrite,
                access: Default::default(),
                plan: false,
            },
            cwd: text("cwd"),
        };
        self.loop_guard(by)?;
        host.create_thread(&new).map_err(|why| Refused::new(reason::FAILED, why))?;
        let id = host
            .deliver(&new.thread_id, &prompt, Vec::new(), Delivery::Run)
            .map_err(|why| Refused::new(reason::FAILED, why))?;
        self.attribute(by, &new.thread_id, &id, Delivery::Run);
        tracing::info!(plugin = %by.plugin, thread = %new.thread_id, "plugins: started a thread");
        Ok(json!({ "status": "sent", "thread": new.thread_id, "id": id }))
    }

    fn answer(&self, by: &By, args: &Json) -> Result<Json, Refused> {
        let thread = self.thread(args)?;
        let host = self.host()?;
        let request = match args.get("request").and_then(Json::as_str).filter(|r| !r.is_empty()) {
            Some(r) => r.to_owned(),
            None => host
                .pending_input(&thread.id)
                .map_err(|why| Refused::new(reason::FAILED, why))?
                .ok_or_else(|| Refused::new(reason::NOT_FOUND, "That thread isn't waiting on a question"))?,
        };
        let labels = |v: &Json| -> Vec<String> {
            match v {
                Json::String(s) => vec![s.clone()],
                Json::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect(),
                _ => Vec::new(),
            }
        };
        let answers: Vec<UserInputAnswer> = match args.get("answers") {
            Some(Json::Array(list)) => list
                .iter()
                .filter_map(|a| {
                    let question = a.get("question").or_else(|| a.get("question_id")).and_then(Json::as_str)?;
                    Some(UserInputAnswer { question_id: question.to_owned(), labels: labels(a.get("labels").or_else(|| a.get("label"))?) })
                })
                .collect(),
            Some(Json::Object(map)) => map
                .iter()
                .map(|(question, v)| UserInputAnswer { question_id: question.clone(), labels: labels(v) })
                .collect(),
            _ => Vec::new(),
        };
        if answers.is_empty() || answers.iter().any(|a| a.labels.is_empty()) {
            return Err(Refused::new(reason::BAD_CALL, "Say each question's answer: answers = { { question, labels } }"));
        }
        self.loop_guard(by)?;
        let id = host.answer(&thread.id, &request, answers).map_err(|why| Refused::new(reason::FAILED, why))?;
        self.record(by, json!({ "op": "answer", "thread": thread.id, "request": request }));
        tracing::info!(plugin = %by.plugin, thread = %thread.id, "plugins: answered a thread's question");
        Ok(json!({ "status": "answered", "thread": thread.id, "request": request, "id": id }))
    }

    fn record(&self, by: &By, mut action: Json) {
        action["at"] = json!(crate::now_ms());
        let mut st = self.state();
        let kept = st.actions.entry(by.plugin.clone()).or_default();
        if kept.len() >= ACTIONS_KEPT {
            kept.pop_front();
        }
        kept.push_back(action);
    }

    pub fn status(&self, plugin: &str) -> Json {
        let st = self.state();
        let actions: Vec<Json> = st.actions.get(plugin).map(|a| a.iter().cloned().collect()).unwrap_or_default();
        let notices: Vec<String> = st.notices.get(plugin).map(|n| n.iter().cloned().collect()).unwrap_or_default();
        if actions.is_empty() && notices.is_empty() {
            return Json::Null;
        }
        json!({ "actions": actions, "notices": notices })
    }

    pub fn notices(&self, plugin: &str) -> Vec<String> {
        self.state().notices.get(plugin).map(|n| n.iter().cloned().collect()).unwrap_or_default()
    }

    fn notice(&self, plugin: &str, notice: String) {
        {
            let mut st = self.state();
            let kept = st.notices.entry(plugin.to_owned()).or_default();
            if kept.len() >= NOTICES_KEPT {
                kept.pop_front();
            }
            kept.push_back(notice.clone());
        }
        if let Some(sink) = self.sink() {
            sink.to_window(plugin, "@notice", "plugin.notice", json!({ "notice": notice }));
        }
    }

    fn loop_guard(&self, by: &By) -> Result<(), Refused> {
        let now = Instant::now();
        let mut st = self.state();
        let set_off = st.echoed.remove(&by.plugin).is_some_and(|at| now.duration_since(at) < LOOP_WINDOW);
        let hops = if set_off { st.chain.get(&by.plugin).copied().unwrap_or(0) + 1 } else { 1 };
        if hops > LOOP_HOPS {
            st.chain.remove(&by.plugin);
            st.echoed.remove(&by.plugin);
            drop(st);
            tracing::warn!(plugin = %by.plugin, "plugins: stopped a loop of a plugin's own changes");
            self.notice(
                &by.plugin,
                format!("Stopped a loop: {} changes in a row, each set off by its own last one", LOOP_HOPS),
            );
            return Err(Refused::new(
                reason::LOOP,
                format!("{}'s changes kept setting each other off ({LOOP_HOPS} in a row): this one wasn't made", by.name),
            ));
        }
        st.chain.insert(by.plugin.clone(), hops);
        Ok(())
    }

    pub fn listen(&self, plugin: &str, target: Target, listeners: &[(String, String, Json)]) {
        let mut st = self.state();
        let key = (plugin.to_owned(), target);
        let listeners: Vec<Listener> = listeners
            .iter()
            .filter(|(_, event, _)| EVENTS.contains(&current_event(event).as_str()))
            .map(|(key, event, opts)| {
                let mut opts = if opts.is_object() { opts.clone() } else { json!({}) };
                if let Some(thread) = opts.get("chat").filter(|_| opts.get("thread").is_none()).cloned() {
                    opts["thread"] = thread;
                }
                Listener { key: key.clone(), event: current_event(event), said: event.clone(), opts }
            })
            .collect();
        if listeners.is_empty() {
            st.listeners.remove(&key);
        } else {
            st.listeners.insert(key, listeners);
        }
        st.below.retain(|(p, t, ..), _| !(p == plugin && *t == target));
        st.failures.retain(|(p, t, _), _| !(p == plugin && *t == target));
        let accounts = st.accounts.clone();
        drop(st);
        if let Some(snapshot) = accounts {
            self.thresholds(&snapshot, true);
        }
    }

    pub fn retain(&self, keep: &HashSet<String>) {
        let mut st = self.state();
        st.listeners.retain(|(p, _), _| keep.contains(p));
        st.pending.retain(|(p, _), _| keep.contains(p));
    }

    fn tell(&self, events: Vec<Raw>) {
        if events.is_empty() {
            return;
        }
        let Some(sink) = self.sink() else { return };
        let listeners: Vec<((String, Target), Vec<Listener>)> =
            self.state().listeners.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for ((plugin, target), list) in listeners {
            let Some(grant) = sink.grants(&plugin) else { continue };
            for raw in &events {
                if raw.event == "usage.threshold" {
                    continue;
                }
                let Some(data) = raw.fitted(&grant) else { continue };
                let own = raw.data.get("by").and_then(|b| b.get("plugin")).and_then(Json::as_str) == Some(plugin.as_str());
                let mut told = false;
                for listener in list.iter().filter(|l| l.event == raw.event && matches(&l.opts, &data)) {
                    self.deliver(&sink, &plugin, target, &listener.key, &listener.said, in_both_words(data.clone()));
                    told = true;
                }
                if told {
                    let mut st = self.state();
                    if own {
                        st.echoed.insert(plugin.clone(), Instant::now());
                    } else {
                        st.echoed.remove(&plugin);
                    }
                }
            }
        }
    }

    fn deliver(&self, sink: &Arc<dyn Sink>, plugin: &str, target: Target, key: &str, event: &str, data: Json) {
        match target {
            Target::Window => sink.to_window(plugin, key, event, data),
            Target::Service => {
                let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
                let told = sink.to_service(plugin, key, event, data);
                let (this, plugin, key, event) = (self.clone(), plugin.to_owned(), key.to_owned(), event.to_owned());
                runtime.spawn(async move {
                    let outcome = told.await;
                    this.heard(&plugin, target, &key, &event, outcome);
                });
            }
        }
    }

    pub fn heard(&self, plugin: &str, target: Target, key: &str, event: &str, outcome: Result<(), String>) {
        let id = (plugin.to_owned(), target, key.to_owned());
        match outcome {
            Ok(()) => {
                self.state().failures.remove(&id);
            }
            Err(why) => {
                let n = {
                    let mut st = self.state();
                    let n = st.failures.entry(id).or_default();
                    *n += 1;
                    *n
                };
                tracing::warn!(%plugin, %event, %why, failures = n, "plugins: a listener failed");
                let times = if n == 1 { String::new() } else { format!(" ({n} times in a row)") };
                self.notice(plugin, format!("Its {event} listener failed{times}: {why}"));
            }
        }
    }

    pub fn observe_accounts(&self, next: &AgentAccountsSnapshot) {
        let prev = {
            let mut st = self.state();
            if st.accounts.as_ref() == Some(next) {
                return;
            }
            st.accounts.replace(next.clone())
        };
        let mut events = Vec::new();
        if let Some(prev) = &prev {
            let key = |a: &AgentAccount| (a.harness, a.id.clone());
            let before: HashMap<_, &AgentAccount> = prev.accounts.iter().map(|a| (key(a), a)).collect();
            let after: HashMap<_, &AgentAccount> = next.accounts.iter().map(|a| (key(a), a)).collect();
            for a in &next.accounts {
                let Some(was) = before.get(&key(a)) else { continue };
                if was.usage_windows != a.usage_windows || was.plan_label != a.plan_label {
                    events.push(
                        Raw::new("usage.changed", usage_row(a)).with(ACCOUNTS_READ, "email", json!(a.email)),
                    );
                }
                for w in &a.usage_windows {
                    let Some(old) = was.usage_windows.iter().find(|o| o.label == w.label) else { continue };
                    let advanced = matches!((old.resets_at, w.resets_at), (Some(o), Some(n)) if n > o);
                    if (advanced && w.used_fraction < old.used_fraction) || old.used_fraction - w.used_fraction >= 0.5 {
                        events.push(Raw::new(
                            "usage.reset",
                            json!({ "provider": a.harness.as_str(), "account": a.id, "window": w.label, "next_reset_at": w.resets_at.map(|t| t.timestamp_millis()) }),
                        ));
                    }
                    if old.used_fraction < 1.0 && w.used_fraction >= 1.0 {
                        events.push(Raw::new(
                            "limit.hit",
                            json!({ "provider": a.harness.as_str(), "account": a.id, "window": w.label, "resets_at": w.resets_at.map(|t| t.timestamp_millis()) }),
                        ));
                    }
                }
                let signed_out = |e: &Option<String>| {
                    e.as_deref().is_some_and(|e| {
                        pacific_proto::run_errors::provider_problem(e) == Some(ProviderProblem::SignedOut)
                            || e.to_ascii_lowercase().contains("sign in")
                    })
                };
                if !signed_out(&was.usage_error) && signed_out(&a.usage_error) {
                    events.push(Raw::new("login.expired", json!({ "provider": a.harness.as_str(), "account": a.id })));
                }
            }
            for (k, a) in &before {
                if !after.contains_key(k) {
                    events.push(Raw::new("account.signed_out", json!({ "provider": a.harness.as_str(), "account": a.id })));
                }
            }
            let harnesses: HashSet<HarnessId> = next.accounts.iter().map(|a| a.harness).collect();
            for harness in harnesses {
                let (from, to) = (active(prev, harness), active(next, harness));
                let Some(to) = to else { continue };
                if from.is_some_and(|f| f.id == to.id) {
                    continue;
                }
                let by = {
                    let mut st = self.state();
                    match st.switch_by.remove(harness.as_str()) {
                        Some((account, by)) if account == to.id => Some(by),
                        _ => None,
                    }
                };
                let mut data = json!({ "provider": harness.as_str(), "account": to.id, "from": from.map(|f| f.id.clone()) });
                if let Some(by) = by {
                    data["by"] = by.json();
                }
                events.push(
                    Raw::new("account.switched", data)
                        .with(ACCOUNTS_READ, "email", json!(to.email))
                        .with(ACCOUNTS_READ, "from_email", json!(from.and_then(|f| f.email.clone()))),
                );
            }
        }
        self.tell(events);
        self.thresholds(next, prev.is_none());
        self.unpin_gone(next);
    }

    fn unpin_gone(&self, snapshot: &AgentAccountsSnapshot) {
        let Ok(host) = self.host() else { return };
        for pin in host.pins() {
            if snapshot.accounts.iter().any(|a| a.harness == pin.harness && a.id == pin.account) {
                continue;
            }
            if host.set_pin(pin.harness, &pin.thread, None).is_ok() {
                self.tell_unpinned(pin.harness, &pin.account, &pin.thread, None, Some("removed"));
            }
        }
    }

    fn thresholds(&self, snapshot: &AgentAccountsSnapshot, baseline: bool) {
        let Some(sink) = self.sink() else { return };
        let mut tell = Vec::new();
        {
            let mut st = self.state();
            let listeners: Vec<((String, Target), Listener)> = st
                .listeners
                .iter()
                .flat_map(|(k, v)| v.iter().filter(|l| l.event == "usage.threshold").map(move |l| (k.clone(), l.clone())))
                .collect();
            for ((plugin, target), listener) in listeners {
                let Some(below) = listener.opts.get("below").and_then(Json::as_f64) else { continue };
                let Some(grant) = sink.grants(&plugin) else { continue };
                if !grant.allows(USAGE_READ) {
                    continue;
                }
                let account = listener.opts.get("account").and_then(Json::as_str);
                for a in &snapshot.accounts {
                    if account.map_or(!a.active, |id| id != a.id) {
                        continue;
                    }
                    for w in &a.usage_windows {
                        let remaining = 100.0 - percent(w.used_fraction);
                        let mut data = json!({
                            "provider": a.harness.as_str(),
                            "account": a.id,
                            "window": w.label,
                            "remaining": (remaining * 10.0).round() / 10.0,
                            "below": below,
                            "resets_at": w.resets_at.map(|t| t.timestamp_millis()),
                        });
                        if !matches(&listener.opts, &data) {
                            continue;
                        }
                        let id = (plugin.clone(), target, listener.key.clone(), a.harness.as_str().to_owned(), a.id.clone(), w.label.clone());
                        let now_below = remaining < below;
                        let was = st.below.insert(id, now_below);
                        if !baseline && was == Some(false) && now_below {
                            if grant.allows(ACCOUNTS_READ)
                                && let Some(email) = &a.email
                            {
                                data["email"] = json!(email);
                            }
                            tell.push((plugin.clone(), target, listener.key.clone(), data));
                        }
                    }
                }
            }
        }
        for (plugin, target, key, data) in tell {
            self.deliver(&sink, &plugin, target, &key, "usage.threshold", data);
        }
    }

    pub fn observe_sessions(&self, sessions: &[Session]) {
        let mut events = Vec::new();
        let provider_of = |thread: &str| -> Option<String> {
            let host = lock(&self.inner.host).clone()?;
            host.threads().into_iter().find(|c| c.id == thread)?.config.map(|c| c.harness.as_str().to_owned())
        };
        let mut settled = false;
        {
            let mut st = self.state();
            let first = st.sessions.is_none();
            let mut prev = st.sessions.take().unwrap_or_default();
            let mut next = HashMap::new();
            for s in sessions {
                let was = prev.remove(&s.thread_id);
                next.insert(s.thread_id.clone(), s.status);
                st.outcomes.insert(s.thread_id.clone(), s.last_turn_outcome.map(|o| o.status));
                if first {
                    continue;
                }
                let active = |x: Option<SessionStatus>| matches!(x, Some(SessionStatus::Working | SessionStatus::AwaitingInput));
                if !active(was)
                    && active(Some(s.status))
                    && let Some(by) = st.queued_by.remove(&s.thread_id)
                {
                    st.turn_by.insert(s.thread_id.clone(), by);
                }
                let mut thread = json!({ "thread": s.thread_id });
                if let Some(by) = st.turn_by.get(&s.thread_id) {
                    thread["by"] = by.json();
                }
                match (was, s.status) {
                    (w, SessionStatus::Working) if !active(w) => {
                        st.problems.remove(&s.thread_id);
                        st.replies.remove(&s.thread_id);
                        events.push(("turn.started", s.thread_id.clone(), thread));
                    }
                    (Some(SessionStatus::Working), SessionStatus::AwaitingInput) => {
                        events.push(("thread.awaiting_input", s.thread_id.clone(), thread));
                    }
                    (w, SessionStatus::AwaitingInput) if !active(w) => {
                        events.push(("thread.awaiting_input", s.thread_id.clone(), thread));
                    }
                    (Some(SessionStatus::AwaitingInput), SessionStatus::Working) => {
                        events.push(("thread.input_answered", s.thread_id.clone(), thread));
                    }
                    (w, SessionStatus::Idle | SessionStatus::Errored) if active(w) => {
                        settled = true;
                        let problem = st.problems.remove(&s.thread_id);
                        let outcome = if problem == Some(ProviderProblem::LimitReached) {
                            "limited"
                        } else if s.status == SessionStatus::Errored {
                            "errored"
                        } else {
                            match s.last_turn_outcome.map(|o| o.status) {
                                Some(DoneStatus::Interrupted) => "interrupted",
                                Some(DoneStatus::Errored) => "errored",
                                _ => "completed",
                            }
                        };
                        let mut data = json!({ "thread": s.thread_id, "outcome": outcome });
                        if problem == Some(ProviderProblem::SignedOut) {
                            data["problem"] = json!("signed_out");
                        }
                        if let Some(by) = st.turn_by.remove(&s.thread_id) {
                            data["by"] = by.json();
                        }
                        let mut finished = data.clone();
                        if let Some(reply) = st.replies.remove(&s.thread_id) {
                            finished["@reply"] = json!(reply);
                        }
                        events.push(("turn.finished", s.thread_id.clone(), finished));
                        if outcome == "errored" || outcome == "limited" {
                            events.push(("turn.errored", s.thread_id.clone(), data));
                        }
                    }
                    _ => {}
                }
            }
            if !prev.is_empty() {
                settled = true;
            }
            st.sessions = Some(next);
        }
        let raws = events
            .into_iter()
            .map(|(event, thread, mut data)| {
                let reply = data.as_object_mut().and_then(|d| d.remove("@reply")).unwrap_or(Json::Null);
                Raw::new(event, data)
                    .with(MODELS_READ, "provider", json!(provider_of(&thread)))
                    .with(MESSAGES_READ, "reply", reply)
            })
            .collect();
        self.tell(raws);
        if settled {
            self.run_pending();
        }
    }

    pub fn observe_reply(&self, thread: &str, reply: &str) {
        let mut reply = reply.to_owned();
        if reply.len() > MAX_REPLY_BYTES {
            let mut cut = reply.len() - MAX_REPLY_BYTES;
            while !reply.is_char_boundary(cut) {
                cut += 1;
            }
            reply = reply[cut..].to_owned();
        }
        self.state().replies.insert(thread.to_owned(), reply);
    }

    pub fn observe_problem(&self, thread: &str, message: &str) {
        let Some(problem) = pacific_proto::run_errors::provider_problem(message) else { return };
        {
            let mut st = self.state();
            if st.problems.get(thread) == Some(&problem) {
                return;
            }
            st.problems.insert(thread.to_owned(), problem);
        }
        let provider = lock(&self.inner.host)
            .clone()
            .and_then(|h| h.threads().into_iter().find(|c| c.id == thread))
            .and_then(|c| c.config.map(|c| c.harness.as_str().to_owned()));
        let event = match problem {
            ProviderProblem::LimitReached => "limit.hit",
            ProviderProblem::SignedOut => "login.expired",
        };
        self.tell(vec![
            Raw::new(event, json!({ "provider": provider, "blocked_turn": true })).with(SESSIONS_READ, "thread", json!(thread)),
        ]);
    }

    pub fn observe_threads(&self, threads: &[Thread]) {
        let mut events = Vec::new();
        {
            let mut st = self.state();
            let first = st.threads.is_none();
            let prev = st.threads.take().unwrap_or_default();
            let mut next = HashMap::new();
            for thread in threads {
                let Some(config) = &thread.config else { continue };
                let now: ThreadModel = (config.model.clone(), config.reasoning, config.model_options.clone());
                if !first && prev.get(&thread.id).is_some_and(|was| *was != now) {
                    let mut data = thread_model_json(&thread.id, config);
                    if let Some(by) = st.model_by.remove(&thread.id) {
                        data["by"] = by.json();
                    }
                    events.push(Raw::new("model.changed", data));
                }
                next.insert(thread.id.clone(), now);
            }
            st.threads = Some(next);
        }
        self.tell(events);
    }

    pub fn observe_models(&self, harness: HarnessId, models: &[Model]) {
        let ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
        let changed = {
            let mut st = self.state();
            match st.models.insert(harness.as_str().to_owned(), ids.clone()) {
                Some(was) => was != ids,
                None => false,
            }
        };
        if changed {
            self.tell(vec![Raw::new("models.updated", json!({ "provider": harness.as_str(), "models": ids }))]);
        }
    }

    fn run_pending(&self) {
        let Ok(host) = self.host() else { return };
        let now = Instant::now();
        let due: Vec<(String, String, PendingSwitch)> = {
            let mut st = self.state();
            st.pending.retain(|_, p| p.until > now);
            st.pending.iter().map(|((pl, h), p)| (pl.clone(), h.clone(), p.clone())).collect()
        };
        for (plugin, provider, pending) in due {
            let Some(harness) = HarnessId::from_slug(&provider) else { continue };
            if self.busy(host.as_ref(), harness) {
                continue;
            }
            self.state().pending.remove(&(plugin.clone(), provider.clone()));
            let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
            let this = self.clone();
            runtime.spawn(async move {
                let still = this.sink().and_then(|s| s.grants(&plugin)).is_some_and(|g| g.allows(ACCOUNTS_SWITCH));
                if !still {
                    return;
                }
                if let Err(refused) = this.activate(&pending.by, harness, &pending.account).await {
                    tracing::info!(%plugin, reason = refused.reason, "plugins: a waiting switch didn't happen");
                }
            });
        }
    }
}

pub fn follow(
    agents: &Agents,
    mut accounts: tokio::sync::watch::Receiver<Option<AgentAccountsSnapshot>>,
    mut sessions: tokio::sync::watch::Receiver<Vec<Session>>,
    mut threads: tokio::sync::watch::Receiver<Vec<Thread>>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return Vec::new();
    };
    let weak: Weak<Inner> = Arc::downgrade(&agents.inner);
    let up = move |w: &Weak<Inner>| w.upgrade().map(|inner| Agents { inner });
    let (w1, w2, w3) = (weak.clone(), weak.clone(), weak);
    vec![
        runtime.spawn(async move {
            loop {
                let snapshot = accounts.borrow_and_update().clone();
                if let (Some(snapshot), Some(agents)) = (snapshot, up(&w1)) {
                    agents.observe_accounts(&snapshot);
                }
                if accounts.changed().await.is_err() {
                    return;
                }
            }
        }),
        runtime.spawn(async move {
            loop {
                let list = sessions.borrow_and_update().clone();
                match up(&w2) {
                    Some(agents) => agents.observe_sessions(&list),
                    None => return,
                }
                if sessions.changed().await.is_err() {
                    return;
                }
            }
        }),
        runtime.spawn(async move {
            loop {
                let list = threads.borrow_and_update().clone();
                match up(&w3) {
                    Some(agents) => agents.observe_threads(&list),
                    None => return,
                }
                if threads.changed().await.is_err() {
                    return;
                }
            }
        }),
    ]
}

#[cfg(test)]
#[path = "agents_tests.rs"]
pub(crate) mod tests;
