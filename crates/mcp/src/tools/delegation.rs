use serde::Deserialize;
use serde_json::{Value, json};
use pacific_proto::{AccessMode, Thread, ChildKind, DelegatedStatus, DelegatedTask, DelegatedTaskView, DelegationMode};
use pacific_rpc::methods;

use super::{Delivered, ToolDef, Tools};
use crate::pacific::{Delegation, short};

pub(super) const TASK_STATUS: &str = "task_status";
pub(super) const CANCEL_TASK: &str = "cancel_task";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Async,
    Wait,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Wake {
    #[default]
    Each,
    Any,
    All,
    Tree,
}

impl Wake {
    fn wire(self) -> pacific_proto::CompletionWake {
        match self {
            Wake::Each => pacific_proto::CompletionWake::Always,
            Wake::Any => pacific_proto::CompletionWake::Any,
            Wake::All => pacific_proto::CompletionWake::SettledOnly,
            Wake::Tree => pacific_proto::CompletionWake::Tree,
        }
    }
}

#[derive(Deserialize, Default)]
pub(super) struct TaskStatusArgs {
    task: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct CancelTaskArgs {
    task: String,
}

pub(super) struct Started {
    task_id: String,
}

impl Started {
    pub(super) fn describe(&self, result: &mut Value, wait: bool) {
        result["taskId"] = json!(self.task_id);
        if !wait {
            result["status"] = json!("running");
            result["note"] = json!(
                "Running in the background. Carry on, or end your turn: this thread then reads as waiting, and you're woken with the result. Don't poll or wait for it."
            );
        }
    }
}

pub(super) fn inherited_access(ceiling: AccessMode, modes: &[AccessMode]) -> AccessMode {
    if ceiling.is_full_access() {
        return ceiling;
    }
    let rank = |mode: &AccessMode| AccessMode::WITH_AUTO.iter().position(|m| m == mode).unwrap_or(0);
    modes
        .iter()
        .filter(|mode| rank(mode) <= rank(&ceiling))
        .max_by_key(|mode| rank(mode))
        .copied()
        .unwrap_or(ceiling)
}

const CREATE_THREAD: &str = "Delegate work to a child of your thread (kind subagent, the default): any connected provider (see list_harnesses), whichever you run on, on this device or another of the person's. Put the whole task in `prompt`. It runs in the background: this returns a taskId at once, you carry on or end your turn, your thread then reads as waiting, and Pacific wakes you with the result. Don't wait or poll. `mode: \"wait\"` blocks instead: only for something short you can't go on without. For several at once use create_threads. Subagents nest up to the tree's depth limit (default 3) and report vertically to their parent. kind side is a side conversation for the person; kind standalone is a session with no parent, on any device: only when the person asks for one, or the work has to live outside this thread. With cloud or isolation \"cloud\", the thread runs on a Cloud machine of its own (any built-in agent), from a Cloud thread or a project with a GitHub repository. Without a project, device or cwd it works in your own folder; name a project and/or device to put it elsewhere (catalogs are validated on that host).";
const START_THREAD: &str = "Start a thread of this space: a full session with its own agent and context and, in a Git project, its own worktree and branch. Put the whole brief in `prompt`: it can't see this conversation. It runs in the background: this returns a taskId at once, you carry on or end your turn, and Pacific wakes you with the result. Don't wait or poll. For several at once use create_threads. It uses your agent, model and project unless you name others: name another agent or model only when the person asks. It can run on another of the person's devices (name the project there too), or with cloud on a Cloud machine of its own. kind standalone is a session outside the space: only when the person asks for one.";
const START_THREADS: &str = "Start several threads of this space at once (create_thread's arguments per request, each with its whole brief in prompt). All run together in the background and wake you as they settle (`wake: \"all\"` on each: once, when every one has). End your turn when you have nothing else to do. Results preserve request order and include per-request errors; successful requests are not rolled back.";
const SEND_TO_THREAD: &str = "Send one of your threads more work or a correction. Messages are attributed to this space. A thread that's idle starts a turn, one that's working reads it at its next step, and either way its result wakes you (mode async, the default: returns at once). mode 'wait' blocks for the reply instead; 'queue' holds it until the thread's turn ends. Use delivery 'steer'|'followup'|'inject', no_reply for one-way handoff, or urgent to bypass coalesce holds. Any other thread needs peer: true.";
const SEND_TO_THREADS: &str = "Send messages to several of your threads at once (send_message's arguments per request). Results preserve request order and include per-request errors; successful sends are not rolled back. Do not include dependent messages to the same thread.";
const CREATE_THREADS: &str = "Delegate to several children at once (create_thread's arguments per request, each with its prompt). All run together in the background and wake you as they settle (`wake: \"all\"` on each: once, when every one has). End your turn when you have nothing else to do. Results preserve request order and include per-request errors; successful requests are not rolled back.";
const SEND_MESSAGE: &str = "Send one of your child threads more work or a correction. Messages are attributed to your thread. A child that's idle starts a turn, one that's working reads it at its next step, and either way its result wakes you (mode async, the default: returns at once). mode 'wait' blocks for the reply instead; 'queue' holds it until the child's turn ends. Use delivery 'steer'|'followup'|'inject', no_reply for one-way handoff, or urgent to bypass coalesce holds. Sibling and non-child threads need peer: true (or use board_*/artifact_*).";
const SEND_MESSAGES: &str = "Send messages to several of your child threads at once (send_message's arguments per request). Results preserve request order and include per-request errors; successful sends are not rolled back. Do not include dependent messages to the same thread.";
const WAIT_FOR_TURN: &str = "Block until a thread's turn settles: completed, awaitingInput, interrupted, errored, or timedOut. Your children's results come to you without it: end your turn and you're woken. Use it only when the person asked you to wait, or for a thread that isn't your child. Native pendingInput can be answered with respond_to_input; terminalActivity input must be handled in its terminal. Stale/offline activity is not completion.";

const WAIT_ON_BACKGROUND: &str = "Say that you'll wait on background commands your own tools started (a test run, a build), so this thread reads as waiting after your turn ends, until they end and you're woken. Pass the ids your tools gave them. Never for a dev server or a file watcher. Not for threads you delegated to: their tasks are waited on already, and their task ids aren't taken here. `waiting: false` takes a mark back.";

pub(super) fn adapt(tools: &mut Vec<ToolDef>, delegation: Delegation) {
    if delegation == Delegation::Off {
        return;
    }
    let parent = delegation.hands_out_work();
    let coordinating = delegation == Delegation::Coordinator;
    let wake = json!({ "type": "string", "enum": ["each", "any", "all", "tree"], "default": "each", "description": "When the result wakes you: each, any (first), all (batch settled), or tree (entire subtree settled)." });
    let peer = json!({ "type": "boolean", "default": false, "description": "For a thread that isn't your child: set only when the person asked for this, when you're answering a message that thread sent you, or when there is no other way." });
    for tool in tools.iter_mut() {
        let properties = match tool.name {
            "create_threads" | "send_messages" => &mut tool.input_schema["properties"]["requests"]["items"]["properties"],
            _ => &mut tool.input_schema["properties"],
        };
        match tool.name {
            "create_thread" | "create_threads" if parent => {
                properties["mode"] = json!({ "type": "string", "enum": ["async", "wait"], "default": "async", "description": "With prompt, for a subagent: async returns a taskId at once and wakes you with the result; wait blocks until the first turn finishes and returns the reply." });
                properties["wake"] = wake.clone();
                if let Some(properties) = properties.as_object_mut() {
                    properties.remove("wait");
                }
                tool.description = match (coordinating, tool.name) {
                    (false, "create_thread") => CREATE_THREAD,
                    (false, _) => CREATE_THREADS,
                    (true, "create_thread") => START_THREAD,
                    (true, _) => START_THREADS,
                };
                if coordinating {
                    describe_threads(properties);
                }
            }
            "send_message" | "send_messages" => {
                properties["peer"] = peer.clone();
                if parent {
                    properties["mode"] = json!({ "type": "string", "enum": ["async", "wait", "run", "steer", "queue"], "default": "async" });
                    properties["wake"] = wake.clone();
                    if let Some(properties) = properties.as_object_mut() {
                        properties.remove("wait");
                    }
                    tool.description = match (coordinating, tool.name) {
                        (false, "send_message") => SEND_MESSAGE,
                        (false, _) => SEND_MESSAGES,
                        (true, "send_message") => SEND_TO_THREAD,
                        (true, _) => SEND_TO_THREADS,
                    };
                }
            }
            "interrupt_thread" | "respond_to_input" | "archive_thread" => properties["peer"] = peer.clone(),
            "wait_for_turn" if parent => tool.description = WAIT_FOR_TURN,
            super::WAIT_ON_BACKGROUND if parent => tool.description = WAIT_ON_BACKGROUND,
            _ => {}
        }
    }
    if parent {
        tools.push(ToolDef {
            name: TASK_STATUS,
            description: "The work you delegated: each task's child thread, device, agent and status (queued, running, awaitingInput, completed, failed, cancelled), and whether its device can be reached now. You don't need it to get results: they wake you.",
            input_schema: json!({ "type": "object", "properties": {
                "task": { "type": "string", "description": "One task's id. Omit for all, newest first." }
            } }),
        });
        tools.push(ToolDef {
            name: CANCEL_TASK,
            description: "Take back a task you delegated: stops its child thread's turn, and its result no longer wakes you.",
            input_schema: json!({ "type": "object", "properties": {
                "task": { "type": "string", "description": "The task's id." }
            }, "required": ["task"] }),
        });
    }
}

fn describe_threads(properties: &mut Value) {
    let Some(properties) = properties.as_object_mut() else { return };
    properties.remove("parent");
    let mut describe = |name: &str, schema: Value| {
        properties.insert(name.to_owned(), schema);
    };
    describe("kind", json!({ "type": "string", "enum": ["thread", "standalone"], "default": "thread", "description": "thread: part of this space. standalone: a session outside it, only when the person asks for one." }));
    describe("title", json!({ "type": "string", "description": "A short name for the piece of work, as the person will see it." }));
    describe("prompt", json!({ "type": "string", "description": "The thread's whole brief." }));
    describe("harness", json!({ "type": "string", "description": "Harness id (see list_harnesses). Defaults to yours: name another only when the person asks." }));
    describe("model", json!({ "type": "string", "description": "Model id (see list_models). Defaults to yours: name another only when the person asks." }));
    describe("worktree", json!({ "type": "boolean", "default": true, "description": "In a Git project, give the thread its own worktree on a new branch. false: it works in the project's folder itself, for work that changes nothing or has to happen there." }));
    describe("branch", json!({ "type": "string", "description": "A name for the worktree's new branch, when it matters. Omit for a made-up one." }));
    describe("base", json!({ "type": "string", "description": "The branch or commit its worktree starts from. Defaults to what the project's folder has checked out. To build on work that has landed remotely, fetch, then name it (origin/main)." }));
}

impl Tools {
    fn origin_thread(&self) -> Option<&str> {
        self.pacific.origin().thread_id.as_deref()
    }

    pub(super) fn is_delegate(&self, thread: &Thread) -> bool {
        let Some(origin) = self.origin_thread().filter(|_| self.delegation().hands_out_work()) else {
            return false;
        };
        thread.is_thread_of(origin)
            || thread.parent_thread_id.as_deref() == Some(origin) && thread.child_kind == Some(ChildKind::Subagent)
    }

    pub(super) async fn ensure_within_reach(&self, thread: &Thread, peer: bool) -> anyhow::Result<()> {
        if peer || self.delegation() == Delegation::Off {
            return Ok(());
        }
        let Some(origin) = self.origin_thread() else {
            return Ok(());
        };
        if thread.id == origin || thread.parent_thread_id.as_deref() == Some(origin) || thread.is_thread_of(origin) {
            return Ok(());
        }
        if let Ok(threads) = self.pacific.threads().await
            && let Some(own) = threads.iter().find(|t| t.id == origin)
        {
            let own_depth = super::meta_harness::effective_depth(own, &threads);
            if own_depth > 0
                && own.parent_thread_id.is_some()
                && thread.parent_thread_id == own.parent_thread_id
                && thread.id != own.id
            {
                let root = super::meta_harness::effective_root_id(own, &threads);
                let policy = self.tree_policy(Some(&root)).await;
                if !policy.allow_sibling_messaging {
                    anyhow::bail!(
                        "Sibling messaging is disabled in vertical-tree mode ({} and {} share the same parent). Report vertically to your parent, or coordinate without waking via board_* / artifact_* tools. Set peer: true only if explicitly required.",
                        short(&own.id),
                        short(&thread.id),
                    );
                }
                return Ok(());
            }
            if matches!(self.delegation(), Delegation::Child | Delegation::SpaceThread)
                && (own.parent_thread_id.as_deref() == Some(thread.id.as_str())
                    || own.is_thread_of(&thread.id))
            {
                anyhow::bail!(
                    "That thread delegated this work to you, and your final reply goes back to it by itself: put your result there and end your turn. Set peer: true only if it must hear something before you can finish."
                );
            }
        } else if matches!(self.delegation(), Delegation::Child | Delegation::SpaceThread)
            && self
                .pacific
                .resolve_thread(origin)
                .await
                .ok()
                .is_some_and(|own| own.parent_thread_id.as_deref() == Some(&thread.id) || own.is_thread_of(&thread.id))
        {
            anyhow::bail!(
                "That thread delegated this work to you, and your final reply goes back to it by itself: put your result there and end your turn. Set peer: true only if it must hear something before you can finish."
            );
        }
        anyhow::bail!(
            "{} isn't your child thread. Work with the threads you created (create_thread starts one). Set peer: true only if the person asked you to act on it, you're answering a message it sent you, or there is no other way.",
            thread.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or(short(&thread.id)),
        )
    }

    pub(super) async fn delegate(
        &self,
        thread: &Thread,
        message_id: &str,
        wait: bool,
        wake: Wake,
        title: Option<&str>,
        urgent: bool,
    ) -> anyhow::Result<Option<Started>> {
        if !self.is_delegate(thread) {
            return Ok(None);
        }
        let task: DelegatedTask = serde_json::from_value(
            self.pacific
                .call(
                    methods::REGISTER_DELEGATED_TASK,
                    json!({
                        "chatId": self.origin_thread(),
                        "childChatId": thread.id,
                        "messageId": message_id,
                        "mode": if wait { DelegationMode::Wait } else { DelegationMode::Async },
                        "completionWake": wake.wire(),
                        "title": title,
                        "urgent": urgent,
                    }),
                )
                .await?,
        )?;
        Ok(Some(Started { task_id: task.task_id }))
    }

    pub(super) async fn note_handed(&self, index: usize, thread: &str, title: Option<&str>, message: bool) {
        let Some(origin) = self.origin_thread() else { return };
        if let Err(error) = self
            .pacific
            .call(
                methods::NOTE_HANDED,
                json!({
                    "chatId": origin, "index": index, "handedChatId": thread,
                    "title": title.map(str::trim).filter(|t| !t.is_empty()), "message": message,
                }),
            )
            .await
        {
            tracing::debug!(%error, "the engine wasn't told which thread a call made");
        }
    }

    async fn update_task(&self, task_id: &str, action: &str, status: Option<DelegatedStatus>) -> anyhow::Result<bool> {
        let reply = self
            .pacific
            .call(
                methods::UPDATE_DELEGATED_TASK,
                json!({ "chatId": self.origin_thread(), "taskId": task_id, "action": action, "status": status }),
            )
            .await?;
        Ok(reply["ok"] == true)
    }

    pub(super) async fn sent_or_discard(
        &self,
        task: Option<&Started>,
        sent: anyhow::Result<Delivered>,
    ) -> anyhow::Result<Delivered> {
        if let (Err(_), Some(task)) = (&sent, task)
            && let Err(error) = self.update_task(&task.task_id, "discard", None).await
        {
            tracing::warn!(%error, "a task whose message wasn't sent couldn't be discarded");
        }
        sent
    }

    pub(super) async fn after_wait(&self, task: &Started, turn: Option<&Value>, result: &mut Value) {
        let updated = match turn.and_then(settled) {
            Some(status) => self.update_task(&task.task_id, "acknowledge", Some(status)).await,
            None => {
                result["note"] = json!(
                    "Not finished: it goes on in the background, and you're woken with the result once it is."
                );
                self.update_task(&task.task_id, "async", None).await
            }
        };
        if let Err(error) = updated {
            tracing::warn!(%error, "a delegated task couldn't be updated");
        }
    }

    pub(super) async fn acknowledge_turn(&self, thread: &Thread, turn: &Value) {
        let Some(status) = settled(turn).filter(|_| self.is_delegate(thread)) else {
            return;
        };
        let Ok(tasks) = self.delegated().await else {
            return;
        };
        for task in tasks.iter().filter(|t| t.task.child_thread_id == thread.id && t.task.holds_parent()) {
            if let Err(error) = self.update_task(&task.task.task_id, "acknowledge", Some(status)).await {
                tracing::warn!(%error, "a delegated task couldn't be updated");
            }
        }
    }

    async fn delegated(&self) -> anyhow::Result<Vec<DelegatedTaskView>> {
        Ok(serde_json::from_value(
            self.pacific
                .call(methods::LIST_DELEGATED_TASKS, json!({ "chatId": self.origin_thread() }))
                .await?,
        )?)
    }

    pub(super) async fn task_status(&self, args: TaskStatusArgs) -> anyhow::Result<Value> {
        let mut tasks = self.delegated().await?;
        if let Some(id) = args.task.as_deref() {
            tasks.retain(|t| t.task.task_id == id);
            anyhow::ensure!(!tasks.is_empty(), "no task {id:?} of this thread");
        }
        tasks.reverse();
        Ok(json!({
            "tasks": tasks.iter().map(|t| json!({
                "taskId": t.task.task_id,
                "threadId": t.task.child_thread_id,
                "deviceId": t.task.target_device_id,
                "title": t.task.title,
                "harness": t.task.harness,
                "model": t.task.model,
                "status": t.task.status,
                "mode": t.task.mode,
                "delivery": t.task.delivery_state,
                "stopped": t.cohort == pacific_proto::CohortDisposition::Stopped,
                "unreachable": t.unreachable,
                "startedAt": t.task.created_at,
                "settledAt": t.task.settled_at,
            })).collect::<Vec<_>>()
        }))
    }

    pub(super) async fn cancel_task(&self, args: CancelTaskArgs) -> anyhow::Result<Value> {
        anyhow::ensure!(
            self.update_task(&args.task, "cancel", None).await?,
            "no task {:?} of this thread",
            args.task
        );
        Ok(json!({ "taskId": args.task, "status": "cancelled" }))
    }
}

fn settled(turn: &Value) -> Option<DelegatedStatus> {
    match turn["outcome"].as_str()? {
        "completed" => Some(DelegatedStatus::Completed),
        "errored" => Some(DelegatedStatus::Failed),
        "interrupted" => Some(DelegatedStatus::Cancelled),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_access_steps_down_to_what_the_agent_has() {
        use AccessMode::*;
        assert_eq!(inherited_access(FullAccess, &[Supervised]), FullAccess);
        assert_eq!(inherited_access(Auto, &[Supervised, AutoAcceptEdits, FullAccess]), AutoAcceptEdits);
        assert_eq!(inherited_access(Auto, &[Supervised, Auto, FullAccess]), Auto);
        assert_eq!(inherited_access(AutoAcceptEdits, &[Supervised, FullAccess]), Supervised);
        assert_eq!(inherited_access(Supervised, &[FullAccess]), Supervised);
        assert_eq!(inherited_access(Supervised, &[]), Supervised);
    }
}
