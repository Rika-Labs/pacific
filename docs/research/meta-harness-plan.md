# Pacific Meta-Harness: Deep Research Report, Architecture Upgrade Plan & Hill-Climbing Evaluation Suite

> **Status (December 25, 2026):** this is the original proposal. The board, tree artifacts, memory, refine, inbox, progress
> notes, verifier, drafts, coordinator goals, wake policy and telemetry were built, never used by an agent in 188 live runs,
> and deleted. See [the behaviour plan](../plans/2026-12-25-harness-behaviour-plan.md) for what was kept and measured.

> **Scope & Evidence Base**
> Conducted December 24, 2026 against Pacific's live Rust workspace (`crates/mcp`, `crates/engine`, `crates/harness`, `crates/proto`, `crates/sync`, `docs/delegation.md`, `docs/mcp.md`) and primary sources collected via `parallel-cli` across **Amp Code**, **Capy**, **Prime Agent (RLM + Continual Harness)**, **Databricks Omnigent**, **15+ open-source coding harnesses**, and **14 peer-reviewed / arXiv 2025–2026 empirical studies & benchmarks**.

---

## Executive Summary

In the 2026 taxonomy of agent systems (*Harness Engineering: A Source-Code Study of Eleven Systems*, [arXiv:2609.00006](https://arxiv.org/html/2609.00006)), Pacific is not merely a coding harness—it is a **local-first, CRDT-synced, multi-device Meta-Harness** wrapping 11 coding harnesses (`claude-code`, `codex`, `cursor`, `opencode`, `pi`, `omp`, `muse`, `devin`, `grok`, `hermes`, `fx`, `antigravity`).

### What 2026 Empirical Science Actually Proves About Harnesses

Before changing a line of code, four December 2026 controlled studies clarify **where harness engineering genuinely moves the needle vs. where teams chase noise**:

1. **On short, single-agent coding tasks, harnesses barely move pass rate—they buy 2×–40× token/cost/latency efficiency.**
   - *HarnessTax* (UC Berkeley, [arXiv:2612.05657](https://arxiv.org/html/2612.05657)): Across 7,092 runs (8 models × 3 harnesses × 4 benchmarks), pass-rate gaps are mostly within 5 pp, while costs diverge up to **5.1×** (e.g., Claude Code costs 2.1× Pi on Terminal-Bench 4.0 with no detectable accuracy lead). A 4-tool harness (`pi`) sits on the cost–success Pareto frontier on every benchmark.
   - *What Does a Harness Buy? Tokens, Mostly.* ([arXiv:2610.04433v3](https://arxiv.org/html/2610.04433v3)): Single-run comparisons are frequently noise—10 reruns of the exact same harness spread **2.2–6.0 pp** (~13% task flip rate). Rankings also flip across models (*model × harness interaction*).
   - *The Scaffold Effect* ([arXiv:2607.22585](https://arxiv.org/html/2607.22585)): Up to **40×** gap in tokens/solved task and **10×** gap in "no-action turns" (human oversight tax), with harness-specific failure fingerprints that replicate across models.
   - *Vals AI Harness Benchmark* (Dec 9, 2026, [vals.ai](https://www.vals.ai/benchmarks/harness-benchmark)): Scores stay within 6 pp per model, while costs vary **2.4×**—and no lab's native harness was the cheapest option for its own model.
2. **Where a meta-harness DOES produce massive capability AND cost breakthroughs:**
   - **Programmatic Tool Calling / Code Mode**: Capy's `execute` sandbox cut model turns by **62%** and kept **46%–91%** of raw tool output out of context (**19×–22× payload compression**); Cloudflare Code Mode collapsed 2,500+ API endpoints (1.17M tokens) into **2 tools (~1,000 tokens, 99.9% reduction)**.
   - **Compact Context, Prefix-Cache Discipline & Query-Focused Thread Reading**: Capy achieved **96.95% prompt cache hit rate** across **117.9B tokens** by freezing the system prefix and appending volatile deltas at the tail, and cut parent reads **369×** (849k → 2.3k tokens) via bounded headers + path-only Drive handoffs. Amp rewrote `read_thread` into a dedicated extraction subagent after threads hit **21M tokens / 68 compactions**.
   - **Recursive Nesting + Structured Shared State + Blind Verification**: Naive subagents hurt (*HarnessTax*: Codex subagents **3.0× cost, 0% accuracy gain**; Capy week-1 naive 34,491 nested subagents burned **$18k for 2 bugs**; *ParallACT* [arXiv:2611.00314](https://arxiv.org/html/2611.00314): uncoordinated parallel edits collapse **62% → 16%** on contradictory tasks). Adding **shared state outside chat + atomic task ownership + worktree/VM isolation + blind cross-model verification** flips the equation: Capy Swarms produced **990 verified exploits (94.6% maintainer confirmation)** at **435 runs per human turn**; *MSEval* ([arXiv:2607.27877](https://arxiv.org/html/2607.27877)) shows coordination topology swings quality by **>30 pp**; *OpenCollab* ([arXiv:2609.38345](https://arxiv.org/html/2609.38345)) gains **+9.7 pp on DeepSWE** once teams achieve high **Adherence**; Prime Agent's RLM hits **95.5% Best@1 on ARC-AGI-3** (beating the 95.4% human baseline) and **0.940 vs 0.500** on OOLONG vs native Codex; Databricks Omnigent's **cross-harness memory** triples pass rate while using **31% fewer tokens and 26% less time**.

### Pacific's Unfair Advantage

Pacific already owns four primitives that almost no competitor combines:
1. **Local-first Loro CRDT + SQLite (`docs.sqlite3`)** with multi-device relay AND hosted Cloud sandboxes.
2. **11 wrapped harnesses under one roof**, unlocking **true cross-vendor blind verification** (e.g., Claude Code writes → Codex or Gemini verifies in a fresh worktree with zero author reasoning) and cross-harness shared memory.
3. **CLI-first fast path** (`crates/mcp/src/cli.rs`, ~2–3 ms startup, ~150 tokens vs. ~45 KB / 58 MCP schemas) + **2-tool sandboxed bridge** (`pacific_discover`, `pacific_call`) + shared `McpClientPool`.
4. **Durable background delegation** (`crates/engine/src/delegation.rs`) with `Waiting` holdback and restart recovery that works uniformly across all 11 harnesses.

The roadmap below turns Pacific from a strong multi-harness launcher into a **frontier RLM-capable, deeply nested, Code-Mode-powered, self-evaluating Meta-Harness**.

---

## Part I — Audit of Pacific's Current Architecture & Concrete Gaps

### What Pacific Already Does Well
- **Low-overhead tool injection** ([docs/mcp.md](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/docs/mcp.md#L397-L428), [crates/mcp/src/jsonrpc.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/jsonrpc.rs#L53-L108)): CLI-first (`pacific tool ...`, `pacific mcp ...`) avoids the ~12k-token MCP schema tax; sandboxed Codex gets the 2-tool `pacific_discover`/`pacific_call` bridge.
- **Background delegation without blocking tool calls** ([docs/delegation.md](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/docs/delegation.md), [crates/engine/src/delegation.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/engine/src/delegation.rs)): `DelegatedTask` persists in `delegated-tasks.json`, holds back parent turn completion (`WaitingKind::SubagentChat`), coalesces settled children, and wakes the parent once with quoted replies.
- **Cross-provider chat switching & steering**: `send_message` supports step-boundary live steering where providers support it, and provider switching replays bounded context.

### Six Concrete Structural Gaps Found in Code

| # | Gap | Exact Code Location | Impact |
|---|---|---|---|
| **1** | **Hard 1-level delegation ceiling** | [crates/mcp/src/tools.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/tools.rs), [crates/mcp/src/pacific.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/pacific.rs), [crates/engine/src/delegation.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/engine/src/delegation.rs) | `origin.parent_chat_id.is_none()` and `parent.parent_chat_id.is_none()` explicitly reject grandchildren. `Delegation` is a 3-state enum (`Off/Parent/Child`) with no `depth`, `max_depth`, `root_chat_id`, or `tree_path`. `stop_parent` is 1-level, not recursive BFS. `coalesce` (800ms) has no urgent bypass for failures/Asks. No tree-wide budget, hop cap, or cycle guard. |
| **2** | **Shallow Space & Thread discovery** | [crates/mcp/src/tools.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/tools.rs), [crates/mcp/src/transcript.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/transcript.rs), [crates/proto/src/entities.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/proto/src/entities.rs) | `list_projects` returns only `{id, name, path, deviceId, deviceName, git}`—no search query, no `repositoryId` grouping across clones/worktrees, no `githubRepo`, no active thread counts, no repo description, no branch/worktree inventory. `list_chats` has no full-text search, no **file-touched reverse index**, no query DSL (`file:`, `after:`, `status:`, `tree:`), no descendant traversal. `read_chat` dumps up to 40 raw messages with 1-line truncated tool calls—no compact mode, no regex/slice over history, and no query-focused reading subagent. |
| **3** | **No RLM / Code Mode (`execute`) & multi-turn tool friction** | [crates/mcp/src/cli.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/cli.rs), [crates/mcp/src/tools.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/tools.rs) | Launching waves, filtering threads/projects, or chaining external MCP calls requires N sequential LLM turns and dumps raw JSON into context. Agents must run `list` → `schema` → `call` (3 shell calls) because `list` lacks compact parameter signatures. Validation errors lack minimal self-correcting diffs. |
| **4** | **No tree-scoped shared state, isolation control, or rich A2A ergonomics** | [crates/mcp/src/tools.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/tools.rs), [crates/mcp/src/tools/delegation.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/tools/delegation.rs) | Subagents inherit the parent's folder by default—parallel writers silently collide on working tree, git index, lockfiles, and ports. No `isolation: "shared" \| "worktree" \| "cloud"` or `stacked_on` branch chaining. No `draft` plan-before-launch. No per-path versioned shared artifact store (Drive), no atomic non-waking task/claim board, no `progress_note`, no `no_reply` handoff, no `wait_any`, no blind cross-vendor verification primitive. |
| **5** | **Missing prefix-cache guarantees & cross-harness memory** | [crates/mcp/src/jsonrpc.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/mcp/src/jsonrpc.rs), [crates/engine/src/sessions.rs](file:///Users/dallenpyrah/.pacific/worktrees/pacific/quiet-cedar/crates/engine/src/sessions.rs) | Connected MCP servers / delegation modes sit in system instructions without an explicit frozen-prefix contract. No cross-harness memory or continual skill/rule refinement across the 11 wrapped harnesses (lessons learned in Claude Code vanish when switching to Codex). |
| **6** | **No automated harness eval & hill-climbing pipeline** | Workspace tests (`pacific-mcp`, `steering_live`, `mem-smoke.sh`) | Strong unit & memory tests, but zero end-to-end multi-run evaluation benchmarks for discovery, long-thread reading, Code Mode compression, nested delegation Adherence/CACE, shared-codebase coordination, or external coding Harness Tax. |

---

## Part II — Deep Dive: Amp Code & Capy

### 2.1 Amp Code (`ampcode.com`): Thread-as-Memory, Discovery, Artifacts & Spaces

| Capability | How Amp Implements It | Why It Works So Well |
|---|---|---|
| **`find_thread` (Keyword + File Blame)** | Dual search: full-text keyword search + **file-touched reverse index** (*"Which thread last modified `src/terminal/pty.rs`?"* — `git blame` for conversations). Unified query DSL shared by agent tool and UI feed: bare words, `"phrases"`, `id:`, `label:`, `parent:`, `project:`, `repo:`, `author:`, `visibility:`, `archived:`, `snoozed:`, `pinned:`, `commit:`, `pr:`, `after:`, `before:`. | Turns every past conversation across a workspace into deterministic, queryable institutional memory without vector-embedding drift. |
| **`read_thread` v2 Subagent (July 2026)** | Rewritten from single-LLM extraction into a **dedicated extraction subagent** after threads reached 21M tokens / 68 compactions. Takes `(thread, question)`, searches the thread, reads original messages, and obeys 3 tuned prompt invariants: (1) *Never stop at the first hit—check later messages that revise, supersede, revert, or contradict it*; (2) *Tool calls record attempts, not outcomes—verify edits/commands actually succeeded*; (3) *Use compactions only for orientation; inspect original messages for exact code, commands, chronology, and verification*. Also works on **the current thread's own pre-compaction history**. | Solves both context-window overflow and "lost-in-the-middle / stale-early-attempt" hallucinations in long threads. |
| **`Amp-Thread-ID` Git Trailers** | Every agent commit carries an `Amp-Thread-ID` trailer, linking `git log` directly back to the producing thread and powering Space "Shipped" tracking. | Bridges repository history and conversation history with zero extra infrastructure. |
| **`Handoff` (Clean Context Transfer)** | Instead of only lossy in-place compaction, "Handoff and …" extracts only task-relevant context into a fresh linked thread. | Keeps each thread sharp and prevents context rot when pivoting subtasks. |
| **Shared Versioned `artifact` Tool** | Markdown or interactive documents attached to threads with revision history and **optimistic concurrency/merge** on concurrent saves. Child threads can edit a parent's or Space's artifact and automatically notify the owning thread what changed and why; parents can copy a child's draft into their own report. | Gives humans and subagents a shared, structured, diffable medium outside chat prose. |
| **Spaces (Multiplayer Coordination Rooms)** | Named goal-directed rooms (`Goal`, `Project`, separate **Space Model** vs. **Thread Model**, Slack intake, live status cards per spawned thread, catch-up cards, 30-day Shipped/Archived/Open progress chart). | Decouples high-level planning/triage from individual execution threads. |
| **Agent-to-Agent + Explicit File Exchange** | Threads start other threads on Orbs or Runners across projects/machines, report back, and **explicitly transfer files** (`send`/`retrieve`) across isolated workspaces. | Acknowledges that isolated workspaces do not share uncommitted files; makes cross-workspace artifact transfer explicit. |
| **Model-Family Tiering + Plugin Specialists** | Main `Task` subagent picks cheaper/stronger preferred models within the same family (`Haiku`/`Opus`/`Fable`, `Terra`/`Sol`/`Astra`, `Helium`/`Neon`). Specialist roles (`@amp/oracle` advisor, `@amp/librarian` external repo researcher, `@amp/finder` fast code search) are customizable plugins with pinned models/efforts. | Keeps fast read-only search cheap and hard architectural review deep. |

### 2.2 Capy (`capy.ai` / `docs.capy.ai`): Deep Nesting, Codemode, Swarms & Production Telemetry

Capy's December 17, 2026 Swarms architecture ([introducing-capy-swarms](https://capy.ai/blog/introducing-capy-swarms)) is backed by **104,397 real production agent runs across 325 repos processing 117.9 billion tokens**. Its empirical numbers are a masterclass in what breaks and what scales:

| Mechanism | Design Detail | Measured Impact |
|---|---|---|
| **Configurable Nested Subagents + Positional Paths** | Subagents spawn subagents **3 levels deep by default, configurable 1–8**. Addressed positionally (`Subagent 1`, `Subagent 1.3` / `taskPath`). | Clean human- and model-readable tree addressing without UUID soup. |
| **Editable Draft-Before-Start** | Subagents start in `draft` state (title + full prompt) and do nothing until launched. Lifecycle: `draft → working/waiting → idle → done/failed`. | Parent lays out, inspects, and refines an entire dependency plan before spending tokens. |
| **Explicit `shared` vs `fresh` Placement + `parallel` vs `stacked`** | Every spawn explicitly declares placement: **Shared** (same machine/working tree—for read-only exploration/audits) vs. **Fresh** (clean isolated VM/checkout—for writers). **Stacked** starts Subagent 2 from Subagent 1's PR branch. | **93%** of nested subagents shared parent's VM (8,121 VMs across 104,397 runs); **6%** booted fresh VMs only for conflicting builds/writes/verification. Zero silent working-tree collisions. |
| **Codemode (`execute` Sandbox)** | Default server-side sandbox where the model writes short TypeScript batching `Promise.all` / `Promise.allSettled` calls and filtering payloads before returning to context. | Across 1,679 live Captain calls (4,427 nested calls): **-62% model turns**, **-46% raw tool output overall**, **-91% (11.1×–22.4× compression)** on wide sweeps (up to 55 calls in 1 turn). |
| **Prefix-Cache Locking** | Freeze the opening system prompt prefix; append volatile mid-run changes as short notes at the tail of history + 1-hour cache TTL on root threads. | **96.95% prompt cache hit rate** (113.7B cached / 117.9B total tokens) vs. 51–98% cache misses on 5-minute TTL resumes before the fix. |
| **Compact Parent Reads & Path-Only Media** | Default thread reads return only header + 12 newest messages; full logs, diffs, and screenshots pass as **Drive file paths**. | **369× context reduction** on parent read of a long-lived worker (**849k → 2.3k tokens**). |
| **Bounded Sibling Wake Coalescing + Urgent Bypass** | Non-urgent sibling completions wait briefly so waves land in one coordinator turn; **failures, refusals, open Asks, archives, and PR merges skip the hold immediately**. | **53.8%** of 41,756 worker completions shared a Captain wake turn with at least one sibling; urgent failure handled in 8.6s. |
| **Runtime-Enforced Vertical Trees + Lateral Root Handoffs** | Inside a subagent tree, sibling cross-talk is **rejected by the runtime** (216,641 vertical parent-child deliveries, 0 sibling chatter) to avoid $O(N^2)$ noise. At the root crew/Captain tier, direct lateral handoffs (`no_reply` one-way mode) are open: 9,191 crew handoffs + 35,943 peer Captain messages (72.1% of non-completion traffic). | Eliminates subagent chatter storms while preserving high-bandwidth pipeline handoffs across domains. |
| **Per-Path Versioned Drive + Atomic Issue Board** | Content-addressed shared folder synced per-path under a short per-drive lock with CAS on tool writes (no shared git head contention!), paired with an atomic task claim board. | **0 rejected pushes** vs. up to **8.6 rejected pushes/publish** on a shared git branch; **8×–49× faster** peer visibility (8–78ms vs. 69ms–3.8s on per-worker git branches). |
| **Blind Second-Model-Family Verification** | Before escalating to a human, a fresh VM on a **second model family** receives only the frozen repro kit with **zero finder notes** and tests beside a control. | Week 1 naive self-grading: **$18,000 for 2 viable bugs**. With Drive + Issue Board + blind verifier: **990 verified PoCs, 94.6% maintainer confirmation rate**, **435 runs per human turn**. |
| **Captains, `/goal`, `/swarm`, Hard Limits & Proposal Cards** | Persistent coordinator with `AGENTS.md` (Captain rules), `CREW.md` (every worker reads on every turn), `NOTES.md` (plan). 3 swarm shapes (*Metric hillclimb*, *Batch sweep*, *Multi-part build*). Deterministic hard caps on **$ spend, concurrent VM memory, and allowed models**—approved upfront via a "Needs you" proposal card. | Prevents runaway swarm bills while allowing autonomous multi-day execution. |

---

## Part III — Deep Dive: Prime Agent (RLM) & 16 Open-Source Harnesses

### 3.1 Prime Agent (`PrimeIntellect-ai/prime-agent`) & Recursive Language Models

Grounded in *Recursive Language Models* ([arXiv:2512.24601](https://arxiv.org/html/2512.24601)), *Continual Harness* ([arXiv:2605.09998](https://arxiv.org/html/2605.09998)), and *Prime Agent: A Self-Improving RLM Harness* ([arXiv:2608.23552](https://arxiv.org/html/2608.23552)) plus its live Rust/Python prompt & runtime (`crates/pa-core/src/prompts/layers/core.md`, `docs/rlm-runtime.md`):

1. **Context-as-Variable + Programmatic Tool Calling (PTC)**: The model gets a **single persistent REPL tool (`python_repl`)**; bash, edit, apply_patch, subagents, inbox, board, compaction, goals, and harness CRUD are all async Python functions (`await` works globally). Intermediate data stays in REPL variables instead of polluting LLM context.
2. **RLM Subagent Primitives**:
   - `rlm.spawn(prompt, *, name, model?, thinking?, cwd?, kind?)` → returns immediately at admission (`RLMSpawnHandle`); results arrive via inbox/agent_message, never blocking spawn.
   - `rlm.spawn_many(specs, *, max_concurrency=8)` → bounded fan-out preserving order.
   - `rlm.collect(targets?, *, timeout_ms=0, wait_any=False)` → typed snapshots with per-child telemetry (`tool_uses`, `duration_ms`, `input_tokens`, `output_tokens`, `cost_usd`, `board_posts`); supports non-blocking poll (`0`) AND `wait_any=True`!
   - `rlm.progress_note(message)` → throttled (1/10s, ≤512 chars) non-waking progress beacon to parent.
   - `rlm.end_turn()` → sanctioned terminal call yielding to background completions.
   - `rlm.inbox.read(sender?, inbox_class?, since_ms?, before_ms?, key?)` + `rlm.inbox.count()` → typed inbox (`bash-done`, `agent-message`, `child-exited`, `child-failed`, `heartbeat`).
3. **Tree-Scoped Shared Board (`rlm.board`)**: Every session in a tree shares one durable board supporting `post(topic, message, key?, metadata?)` (idempotent upsert by key with monotonic `seq`), `read(topic?, since_seq, limit)`, atomic `claim(key, ttl_s, note)` / `release(key)`, and bounded `vote(proposal_id, choice, rationale)` / `tally(proposal_id, quorum)`.
4. **Programmatic History Slicing Past Compaction**: `rlm.session.messages(start, limit, role=..., agent=...)` reads exact pre-compaction messages from self or any nuclear-family member (`parent`, `sibling`, `child`) with role globs (`user`, `assistant`, `toolResult`, `compactionSummary`, `branchSummary`, `bashExecution`).
5. **Running → Idle → Inactive Subagent Eviction**: Subagents share the daemon's lifecycle and unload from memory after 30 min idle, reloading transparently from disk when addressed—crucial for deep trees.
6. **Continual Harness (`H = (ρ, G, K, M)`) & `/refine`**: Uniform CRUD (`create/update/delete/list/get/search/overview`) over **Prompt notes, Memories, Skills (Python-backed + `SKILL.md`), and Subagent specs** (local or `global_=True`), plus `/refine` (async background planner + fast turn-boundary apply + immutable base prompt + refinement ID rollback).
7. **Autonomous Goal Mode + Gate Command**: `goal.create(objective, token_budget)` + `--autonomous-gate "npm run check"` (re-prompts until `goal.complete()` passes the gate; **skips rerunning a failed gate if the workspace hasn't changed**).
8. **Measured Results**: **95.5% Best@1 on ARC-AGI-3** (Opus 5, beating 95.4% human baseline) at lower token cost than native harnesses; **OOLONG 128k: 0.940** (GPT-5.6 Sol / Prime Agent) vs. **0.500** (native Codex) and **0.700 vs 0.420** (GLM-5.2 vs Pi-mono w/ subagents); **EmulatorBench Rust emulators: 0.275 vs 0.228** (Codex) and **0.208 vs 0.000** (Pi-mono).

### 3.2 Comparative Matrix: 16 Open-Source Harnesses & Meta-Harnesses

| System | Type & Language | Max Subagent Depth & Addressing | Agent Communication & Shared State | Discovery & Context Strategy | Tool Calling / Code Mode | Signature Idea for Pacific to Adopt (or Avoid) |
|---|---|---|---|---|---|---|
| **Omnigent** (`omnigent-ai/omnigent`, Databricks) | **Meta-harness** over 15+ harnesses (Python/TS) | Multi-harness subagents (`Polly` tech lead + cross-vendor reviewer) | `@mention` any session, live multiplayer, **Kanban boards**, DAG **Workflows**, **cross-harness memory** | Cross-harness memory w/ overnight "dreaming" consolidation (**3× pass rate, -31% tokens, 26% faster**) | Omnigent Server MCP + stateful contextual policies + L7 egress secret-injection proxy | **Adopt**: Cross-harness memory, `@mention` session reads, deterministic DAG workflows, contextual policies, cross-vendor review (`Polly`). |
| **Prime Agent** (`PrimeIntellect-ai/prime-agent`) | RLM Harness (Rust + Python REPL) | Recursive (configurable), nuclear-family names | `agent_message.send` + `rlm.board` (post/claim/vote) + typed `rlm.inbox` | Pre-compaction `rlm.session.messages` slicing + Continual Harness `H=(ρ,G,K,M)` + `/refine` | Single `python_repl` tool + full async PTC | **Adopt**: `rlm.board` (TTL claims + `since_seq`), `wait_any`, `progress_note`, pre-compaction slicing, 30-min Idle→Inactive eviction, `/refine` rollback. |
| **OpenCode** (`sst/opencode` / `anomalyco`) | Client–Server Harness (TS / Effect) | Depth 1 default (`permission.task` can unlock); `sessionID` | Synthetic `<subagent>` message to parent; no peer messaging | Background pre-compaction at `ceiling - 60k`; SQLite `sqlite_fts` session search; shadow git snapshots | Streaming tool-fork (Effect fibers); outputs >2k lines / 50KiB spilled to disk (kept 7d); `doom_loop` (3 identical calls) | **Adopt**: Output-to-disk truncation spill, `doom_loop` guard, background pre-compaction preserving live cache. |
| **Pi** (`earendil-works/pi`) | Minimal Core Kit (TS) | None in core (unbounded extension example) | None in core | JSONL session **tree** (`/tree` branch switch w/ summary of abandoned branch); 4-tool minimal prompt | Native **QuickJS `codemode`** + `tool_search` (v1.0+); fails all tool calls if reply stopped on `"length"` | **Adopt**: QuickJS sandboxed Code Mode, fail-on-`length` truncated tool guard, minimal-prefix Pareto discipline. |
| **Oh My Pi (`omp`)** (`can1357/oh-my-pi`) | Batteries-Included Pi Fork (Bun + Rust N-API) | Built-in `task` (`scout`, `reviewer`, `security-reviewer`, `seance`) | Agent Hub + `/seance` past-session inspection | 6 compaction triggers; multi-backend memory; imports Claude/Codex/Cursor/OpenCode configs & sessions | `eval` persistent Python/JS kernels; **CoW worktree isolation** (APFS/Btrfs/ZFS/reflink); `--restore` crash resume of running subagents | **Adopt**: CoW/reflink fast worktree isolation (`APFS clonefile` on macOS!), crash-recovery resume of interrupted subagents, `/seance`. |
| **Hermes Agent** (`NousResearch/hermes-agent`) | Autonomous Gateway Harness (Python) | `max_spawn_depth` (default 1, configurable 1–3+), `max_concurrent_children` (default 10) | Parent queue + Kanban board cards; `worktree_isolation` w/ `refs/hermes/archive/` for dirty leaves | **SQLite FTS5 trigram `session_search`**; frozen 3-tier system prompt (CI-tested byte-stability!); `MEMORY.md` + `USER.md` + `skill_manage` self-written skills | `execute_code` PTC (**refunds `IterationBudget`**); read/write path-conflict tool batching; hardline safety floors | **Adopt**: SQLite FTS5 trigram thread index, CI-enforced frozen system-prompt prefix test, `worktree_isolation` archive refs, `execute_code` budget refund. |
| **Codex CLI** (`openai/codex`) | Provider Harness (Rust) | V1 depth 1; V2 tree paths (`/root/x/y`) unlimited (capped only by concurrency) | `send_message`, `followup_task`, sibling addressing by path | Custom TOML agents (`.codex/agents/`), cross-session memory pipeline, `codex-otel` | `apply_patch`, tool search, OS sandboxes (Seatbelt / bwrap+seccomp) | **Adopt**: Tree path addressing + TOML/MD role specs + OTLP telemetry. **Avoid**: V2's lack of hop/rate/cycle guards (siblings can loop forever!). |
| **Claude Code** | Provider Harness (TS/Bun) | Depth 3 default (`MAX_SUBAGENT_SPAWN_DEPTH`), concurrency 20 | `SendMessage` (teammates, subagents, `main`, `uds:` cross-session; resumes finished subagent!) + shared task list | `ToolSearch` deferred loading; `outputFile` offloaded results; audited/classifier-checked subagent delivery | **`Workflow` PTC script** (`parallel`/`pipeline`/`phase` + **`resumeFromRunId` idempotent step cache**, up to 1,000 agents); deterministic hooks (`PreToolUse`, `TeammateIdle`, `TaskCompleted`) | **Adopt**: `Workflow` idempotent `resumeFromRunId` caching, `outputFile` offloading, audited/sanitized subagent return against prompt injection, completion hooks. |
| **DeepSeek Harness (DSH)** | Modular Plugin Harness (TS) | Configurable across in-process spawn, fork, & external ACP/Codex/Claude | 3-tier inbox (`steer`/`followup`/`inject`); `team` shared task board (**non-waking writes**, CAS `revision`, `blockedBy` DAG, advisory `writeScopes`); `waitForTreeWork()` | Event-sourced step log; safe-zone compaction preserving tool_use/result pairing | `workflow` VM PTC (1,000 agents / 4,096 items); contiguous model-order slot commit | **Adopt**: Non-waking shared task board with CAS + `blockedBy` + advisory `writeScopes`, `waitForTreeWork()` full-subtree drain, 3-tier `steer`/`followup`/`inject` semantics. |
| **OpenProgram** (`openprogram.io`) | Collaborative Runtime (Python) | Configurable (`max_spawn_depth`) + `SID:HEAD` branch addressing | Addressable branches & peers + inbox dedup | **Cache-preserving binary tool hiding** (refuse at call rather than mutating schemas per depth tier) | Full loop controls: depth + concurrency + **per-chain hop & send budgets** + cycle/self-delivery refusal + sender rate limit; durable BFS cancel | **Adopt**: Cache-preserving depth enforcement + complete loop-prevention kit (depth alone does NOT stop cycles!). |
| **OpenHands SDK** (`All-Hands-AI/OpenHands`) | Event-Sourced Container Runtime (Python) | Micro-agent delegation + ACP hosting of rival harnesses | Event-sourced conversation stream | Condenser + cached system prompt + triggered skills | Container-as-engine deployment unit | **Adopt**: Event-sourced append-only trajectory ledger for replay & Adherence auditing. |
| **Goose** (`aaif-goose/goose`) | Protocol Broker (Rust) | Depth 1, 25-turn default | Bidirectional **MCP × 2 + ACP × 2** ("agent of agents") | Compacts at min(80%, 225k); recipes + scheduler | Code Mode MCP | **Avoid**: Up to 4 hidden LLM side-calls per turn (high latency/overhead if unchecked). |
| **Cline / Roo Code** | SDK + IDE Harness (TS) | Roo: Orchestrator boomerang subtasks (isolated histories) | Parent summary return | Shadow git checkpoints; Plan vs. Act model split | Native JSON tool calling (v3.35+ cut malformed calls & shrank prompt) | **Adopt**: Plan/Act model separation + shadow checkpoint undo. |
| **Aider** (`Aider-AI/aider`) | Repo-Aware CLI (Python) | Single-agent by design | None | **Tree-sitter PageRank repo map** (~1k tokens); Architect + Editor 2-model split | 13 polymorphic edit formats; auto lint+test feedback loop | **Adopt**: Compact tree-sitter symbol summary for Space/project discovery orientation. |
| **Letta Code** & **DeepAgents** | Memory / Batteries-Included Harnesses | `Agent` tool with explicit **`fork_context: true \| false`** | Summary return | Letta stateful memory blocks; DeepAgents `SKILL.md` progressive disclosure + todo middleware | Middleware-composable tool pipelines | **Adopt**: Explicit `fork_context` option alongside clean-prompt subagents. |
| **T3 Code** & **Loams** | Meta-Harness Control Surfaces | Wraps Claude Code, Codex, Cursor, OpenCode, Pi, ACP | Event-sourced projections + per-thread git worktrees | Hidden git refs for revert; normalized event adapters | Multi-provider adapter parity | **Benchmark against**: Pacific's closest direct desktop competitors (alongside Omnigent). |

---

## Part IV — Synthesis of 2026 Research Papers & Empirical Findings

| Paper | Venue / Date | Key Quantitative Finding | Direct Implication for Pacific |
|---|---|---|---|
| **Harness Engineering: Source-Code Study of Eleven Systems** ([arXiv:2609.00006](https://arxiv.org/html/2609.00006)) | Jul 2026 | Across 4M LOC in 11 systems: **0/11** use LangChain/AutoGen; **0/11** use vector embeddings for code retrieval (all use `ripgrep`/tree-sitter/FTS/Markdown); `SKILL.md` (9/11) beats MCP (8/11); meta-harnesses (Omnigent) are the next platform layer. | Build discovery on **SQLite FTS5 + deterministic file-touch indexes + `SKILL.md`**, NOT a vector DB. |
| **HarnessTax** (Pan, Stoica, Zaharia — [arXiv:2612.05657](https://arxiv.org/html/2612.05657)) | Dec 2026 | 7,092 runs: harnesses rarely shift pass rate, but create up to **5.1× cost tax**. Enabling Codex subagents increased cost **3.0× with 0% gain** on TB2. Early compaction raises cost & aggressive compaction hurts accuracy. Missing system primitives (image shrinking, hung-command timeouts) cause real failures. | Never force subagents on simple tasks; optimize **cost/solve & prefix size**; auto-shrink images & enforce hung-command timeouts in Pacific's runner. |
| **What Does a Harness Buy? Tokens, Mostly.** ([arXiv:2610.04433v3](https://arxiv.org/html/2610.04433v3)) | Dec 2026 | 10 reruns of 1 unchanged harness spread **2.2–6.0 pp** (13% task flip rate). OpenCode trails by 8–9 pp on Qwen3.8 (output-cap cutoff bug) yet leads by +14 pp on DeepSeek-V4.1. | **Mandatory rerun yardstick (K ≥ 3)** + multi-model evaluation in Pacific's eval suite; fix output-cap continuation across adapters. |
| **The Scaffold Effect** ([arXiv:2607.22585](https://arxiv.org/html/2607.22585)) | Jun 2026 | **40×** spread in tokens/solved task and **10×** spread in no-action turns across Goose/OpenHands/OpenCode; failure fingerprints are scaffold properties, not model properties. | Track **no-action turns** and **6-class failure fingerprints** per wrapped harness in Pacific telemetry. |
| **An Empirical Study of Harness Design** ([arXiv:2609.20804](https://arxiv.org/html/2609.20804)) | Sep 2026 | 176 matched settings: staged **rule-based elision before LLM summarization (T4)** wins efficiency; generic `recall_event` is rarely used (must be query-focused like Amp's `read_thread` or programmatic like RLM); planning boosts accuracy on weaker models & cuts cost on stronger models. | Make elision/compaction staged & externalized; make recall query-focused (`read_thread(question)`) or programmatic (`pacific_exec`). |
| **OpenCollab** ([arXiv:2609.38345](https://arxiv.org/html/2609.38345)) | Oct 2026 | **"Illusion of Collaboration"**: configured multi-agent teams collapse to **47.2% Adherence** (lead monopolizes budget/bypasses teammates). Formalizes **Adherence** & **CACE = ITT / Adherence**. With real adherence, Duo beats Single by **+3.4 pp TB2.1 / +9.7 pp DeepSWE**. | Emit structured role-attributed event streams and compute **Adherence & CACE** on every multi-agent eval run. |
| **MSEval** ([arXiv:2607.27877](https://arxiv.org/html/2607.27877)) | Jul 2026 | 10 full-stack projects × 10 topologies: topology shifts quality by **>30 pp** and 2× wall-clock time; structured artifact-handoff pipelines beat heavy managerial oversight. | Make **validated artifacts** (diffs, schemas, test reports) the unit of handoff, not noisy chat summaries. |
| **ParallACT** ([arXiv:2611.00314](https://arxiv.org/html/2611.00314)) | Oct 2026 | Uncoordinated parallel agents drop from **62% → 16%** on contradictory tasks and **86% → 57%** on complementary tasks. Simply adding a chat channel barely helps because agents fail to read/act on messages in time. | Solve via **explicit isolation (`worktree`), advisory `writeScopes` on the Tree Board, stacked branches, and structured merge/verification passes**. |
| **HarnessOpt-Bench** (Scale AI — [arXiv:2608.06301](https://arxiv.org/html/2608.06301)) | Nov 2026 | Formalizes automated harness hill-climbing under noisy/expensive evals: strict **dev (traces) / val (aggregate only) / hidden test** splits, fixed budget `B`, normalized gain `g`, and **transfer checks on 2 unseen target models**. | Adopt this exact split & disclosure protocol for Pacific's own hill-climbing loop. |
| **Harness-Bench** ([arXiv:2605.27922](https://arxiv.org/html/2605.27922)) | Oct 2026 | 300 realistic multi-module tasks with LLM-free oracles, partial credit + hard safety gates (`Q = g · Σ w_j x_j`). Leading mean-score harness often differs from leading full-credit (`R1`) harness. | Report mean score, `R0.8`, `R1` (full credit), and hard safety gates separately. |
| **RLM** ([arXiv:2512.24601](https://arxiv.org/html/2512.24601)), **Prime Agent** ([arXiv:2608.23552](https://arxiv.org/html/2608.23552)), **Continual Harness** ([arXiv:2605.09998](https://arxiv.org/html/2605.09998)) | Dec 2025 – Aug 2026 | Context-as-variable + async recursive subagent REPL + online trajectory CRUD refinement (`H = (ρ, G, K, M)`) unlock dramatic long-horizon & long-context gains across both open and frontier models. | Core blueprint for Pacific's `pacific_exec` RLM layer, nested trees, and cross-harness Continual Harness. |
| **Cloudflare Code Mode** ([blog.cloudflare.com](https://blog.cloudflare.com/code-mode-mcp)) & **Anthropic Advanced Tool Use** ([anthropic.com](http://anthropic.com/engineering/advanced-tool-use)) | Nov 2025 – Feb 2026 | `search()` + `execute()` over typed APIs cuts upfront tool schema tokens by **99.9%** (1.17M → 1k tokens) and keeps intermediate results in sandbox memory instead of context. | Upgrade Pacific's 2-tool bridge + CLI into a true sandboxed **Code Mode (`pacific_exec`)**. |

---

## Part V — Concrete Architecture & Implementation Plan for Pacific

```mermaid
flowchart TD
    U["User / Space / Captain / Automation"] --> R["Root Pacific Thread (depth 0)"]
    R --> CM["Pacific Code Mode (pacific_exec)<br/>Typed async SDK + idempotent Workflow cache"]
    R --> DISC["Discovery Layer (SQLite FTS5 + File-Touch Index)<br/>find_threads · discover_spaces · read_thread v2"]
    CM -->|"spawn / spawn_many / draft"| S1["Child 1 (depth 1)<br/>isolation: worktree | shared | cloud"]
    CM -->|"spawn"| S2["Child 2 (depth 1)<br/>stacked_on: Child 1"]
    S1 -->|"recursive spawn"| S11["Grandchild 1.1 (depth 2..N)"]
    S1 -->|"vertical report / progress_note"| R
    S11 -->|"vertical report"| S1
    S1 <-->|"atomic claim / post / writeScopes"| BD["Tree Board (non-waking, CAS, TTL)"]
    S1 <-->|"path-only handoffs"| DR["Tree Artifacts / Drive (per-path versioned)"]
    S2 <--> BD
    S2 <--> DR
    R -->|"blind cross-vendor verify"| VER["Verifier (Fresh Worktree/Cloud · 2nd Provider)<br/>Receives diff + spec only, zero author notes"]
    R <-->|"frozen startup snapshot + /refine"| MEM["Cross-Harness Continual Memory & Skills<br/>Shared across all 11 wrapped harnesses"]
```

### Phase 0 — Structured Telemetry, Event Ledger & Eval Harness First (Weeks 1–2)
**Goal:** Establish deterministic observability and our hill-climbing baseline before making architectural changes.
- **Structured Run Event Stream** (`crates/engine/src/run_journal.rs`, `crates/proto/src/telemetry.rs`):
  - Emit typed JSONL records per step: `run_id`, `thread_id`, `root_thread_id`, `depth`, `role`, `harness`, `model`, `step_idx`, `tokens{input, cached_read, cache_write, output}`, `cost_usd`, `tool_calls[]`, `no_action_turn: bool`, `delegation_event`, `board_event`, `refused_action`, `termination_reason`, `failure_class` (`REASON | VERIFY | TIME | MAX_TURNS | HANG | ERROR`).
  - Export optional OpenTelemetry spans (`PACIFIC_OTEL_ENDPOINT`, modeled on `codex-otel`, prompt/response bodies off by default).
- **Prefix-Cache Stability Guard** (`crates/mcp/src/jsonrpc.rs`, `crates/engine/src/sessions.rs`):
  - Lock the developer instruction prefix at turn 0; append dynamic mid-session deltas (newly connected MCP servers, inbox summaries, budget notices) as **tail user/harness notices** wrapped in `<pacific_notice ...>`, never by mutating the system prompt. Add a CI byte-stability test (Hermes pattern).
- **Eval Runner Skeleton** (`crates/eval/`):
  - Pin baseline scores (`K=3` runs) across Suites A–F (Part VI) before Phase 1 lands.

### Phase 1 — Thread & Space Discovery Overhaul (Weeks 2–4)
**Goal:** Make finding any past thread, file-change conversation, or project/space effortless in 1 tool call, and make reading even a 10M-token thread fast, accurate, and tiny in context.
- **Incremental Local Search & File-Touch Index** (`crates/engine/src/search_index.rs`, backed by SQLite FTS5 inside existing `docs.sqlite3` or sibling `search.sqlite3` per profile):
  - **FTS5 Trigram + BM25 Tables** over thread titles, message text, tool summaries, artifact titles, and space names/descriptions (Hermes `state.db` pattern; zero embeddings, local-first, rebuildable from Loro snapshots).
  - **File-Touch Reverse Index** (`thread_files(thread_id, repo_id, rel_path, op, last_touched_at, commit_sha)`): populated automatically from `ToolCall::{WriteFile, EditFile, ApplyPatch}` events, checkout diff snapshots, and git commits. Powers Amp-style *"which thread touched `crates/engine/src/delegation.rs`?"* in <5 ms!
  - **Optional `Pacific-Thread-ID` Git Trailer** (opt-in/default setting in `crates/engine/src/repos.rs` / developer instructions): links `git log` directly back to Pacific threads.
- **Upgraded `discover_spaces` (and enriched `list_projects`)** (`crates/mcp/src/tools.rs`, `crates/proto/src/entities.rs`):
  - Group spaces by `repositoryId` across devices, clones, and managed worktrees.
  - Add `query` (fuzzy match on name, path, `githubRepo`, auto-summary), `device`, `include_worktrees`, `has_active_threads`.
  - Enrich each space with: `repositoryId`, `githubRepo`, `defaultBranch`, `worktrees[]`, `activeThreadCount`, `waitingThreadCount`, `lastActivityAt`, and a cached **1-sentence repo summary** generated lazily from `README.md` / `Cargo.toml` / `package.json` (Capy Projects pattern).
- **New `find_threads` Tool (plus upgraded `list_threads`)** (`crates/mcp/src/tools.rs`):
  - Unified query DSL usable identically in the CLI (`pacific tool call find_threads '{"q":"file:delegation.rs after:7d status:completed"}'`), MCP, and desktop `Cmd+K` palette:
    - Full-text keywords & `"exact phrases"`
    - Structured filters: `file:`, `project:`, `repo:`, `device:`, `parent:`, `tree:<root_id>`, `depth:`, `status:`, `harness:`, `model:`, `label:`, `branch:`, `commit:`, `pr:`, `after:`, `before:`, `archived:true|false`.
  - Returns compact ranked snippets (`matchSnippet`, `matchedFiles`, `treePath`, `depth`, `childCount`, `status`, `lastActivityAt`).
- **Two-Tier `read_thread` (Compact Default + Query-Focused `read_thread` v2 Subagent)** (`crates/mcp/src/tools.rs`, `crates/mcp/src/transcript.rs`, `crates/engine/src/thread_reader.rs`):
  - Add `mode`:
    1. **`compact` (new default!)**: returns thread metadata header + child tree summary + artifact path list + **last 12 messages** (bounded chars per message, media/large outputs as file paths instead of inline blobs — Capy's **369×** reduction!).
    2. **`slice`**: Prime Agent-style programmatic pagination (`start`, `limit`, `role: "user|assistant|tool|error|*"`, `include_compacted: true`) — works on **the calling thread's own full Loro history** too!
    3. **`search`**: in-thread regex / keyword search returning matched message indices + surrounding window.
    4. **`extract` (`question: "..."`)**: Amp's July 2026 **`read_thread` v2**! Spawns a fast, cheap specialist reader (using a configured system/fast model with internal `slice` + `search` tools over the Loro doc) tuned with Amp's 3 exactness rules:
       - *Never stop at the first relevant hit; verify whether newer messages revised, superseded, reverted, or contradicted it.*
       - *Tool calls record attempted actions, not outcomes; verify command exit codes and file results.*
       - *Use compactions only for orientation; inspect original messages for exact code, commands, decisions, and chronology.*

### Phase 2 — Recursive Nested Subagents, Tree Addressing & Hard Governance (Weeks 4–6)
**Goal:** Unlock Capy/Prime-style arbitrarily nested subagent trees safely across local machines and Cloud sandboxes without runaway loops, cache thrashing, or working-tree collisions.
- **Data Model Extensions (Additive `#[serde(default)]` in `crates/proto`)**:
  - `Chat`: add `root_chat_id: Option<String>`, `depth: u8` (0 = top-level), `tree_path: Option<String>` (e.g. `"1.3"` — positional like Capy, plus optional human slug `"auth/jwt"`), `isolation: Option<ThreadIsolation>` (`Shared | Worktree | Cloud`), `stacked_on: Option<String>`, `draft: bool`, `labels: Vec<String>`.
  - `DelegationPolicy` (tree-root config, persisted on root chat & Settings): `max_depth: u8` (default **3**, configurable **1..=8**), `max_concurrent_children: u16` (default **8**), `max_total_tree_spawns: u32` (default **64**), `max_hops_per_chain: u8` (default **6**), `max_sends_per_hour: u32` (default **60**), `max_tree_usd: Option<f64>`, `allowed_models: Option<Vec<String>>`.
  - Replace 3-state `Delegation::{Off, Parent, Child}` in `crates/mcp/src/pacific.rs` with `DelegationContext { depth, max_depth, root_chat_id, parent_chat_id, tree_path }`.
- **Lift the 1-Level Ceiling Safely** (`crates/mcp/src/tools.rs`, `crates/engine/src/delegation.rs`):
  - Remove the `origin.parent_chat_id.is_none()` / `parent.parent_chat_id.is_none()` hard walls; enforce `depth < policy.max_depth` and tree budgets **at execution time** while keeping CLI instructions & tool schemas **byte-identical across depths** (OpenProgram's prompt-cache preservation rule!).
  - **Durable Recursive BFS Cascading Cancel**: `stop_parent` walks `parent_chat_id` links across all devices using a visited set (with cycle guard), interrupts every live descendant, marks cohorts stopped, and releases held waits cleanly.
  - **`wait_for_tree_work` & Coalesced Wakes with Urgent Bypass**:
    - Extend `crates/engine/src/delegation.rs` coalescing (default 1.5s bounded window for routine sibling finishes, configurable) so **failures, `awaitingInput` (Asks), refusals, cancellations, and `urgent: true` messages bypass the hold immediately** (Capy Swarms pattern!).
    - Allow `wake: "each" | "any" | "all" | "tree"` (`tree` waits until the entire descendant subtree is quiescent, DSH's `waitForTreeWork()`!).
- **Explicit Isolation, Worktrees & Stacking** (`crates/mcp/src/tools.rs`, `crates/engine/src/repos.rs`):
  - Add `isolation: "shared" | "worktree" | "cloud"` to `create_thread` / `create_threads`:
    - `shared`: runs in parent's working tree (ideal for read-only exploration/audits; default when `sandbox: "read-only"` or `plan: true`).
    - `worktree`: auto-provisions an isolated managed worktree under `~/.pacific/worktrees/` (using APFS `clonefile` / CoW reflink for fast deps copy where supported, inspired by Oh My Pi!). On clean completion with zero commits, auto-prunes; with uncommitted leftovers, archives ref under `refs/pacific/archive/<thread-id>` (Hermes pattern!) so nothing is lost.
    - `cloud`: boots a fresh Cloud sandbox.
  - Add `stacked_on: "<thread-id>"` to create a worktree branched directly from a predecessor subagent's branch (Capy's Stacked pattern!).
  - Add `fork_context: bool` (default `false` — clean prompt-only isolation; `true` forks parent history like Letta Code!).
- **Editable Draft-Before-Start (`draft: true` + `start_threads`)**:
  - `create_threads` accepts `draft: true` to lay out an entire tree/wave without spending tokens, inspect/edit prompts (`update_thread_draft`), and launch in batches (`start_threads`).
- **Running → Idle → Inactive Subagent Lifecycle** (`crates/engine/src/sessions.rs`):
  - Automatically tear down idle subagent harness subprocesses after 15–30 minutes of inactivity while keeping their Loro session doc & resume handle intact; `send_message` transparently revives them (Prime Agent pattern!).

### Phase 3 — RLM Programmatic Tool Calling (`pacific_exec` / Code Mode) & Tool Surface Polish (Weeks 6–8)
**Goal:** Deliver Capy/Cloudflare/Prime-level multi-call compression (**-50%+ turns, 10×–20× smaller context**) across ALL 11 wrapped harnesses, including ones without native PTC.
- **Engine-Hosted Sandboxed `pacific_exec` (Code Mode + RLM Runtime)** (`crates/codemode/` — new crate):
  - **Runtime Choice**: Embed **QuickJS** (`rquickjs`, pure Rust/C, <2 MB binary overhead, millisecond cold start, hard memory + fuel/CPU timeouts, zero filesystem/network/env leakage — same engine Pi v1.0 adopted!) exposing an async `pacific` + `mcp` + `rlm` TypeScript-typed SDK. *(Why QuickJS over Luau here? Frontier models—Claude, GPT, Gemini, DeepSeek, GLM—write flawless async JS/TS with `Promise.allSettled` on the first try, whereas Luau has weaker model priors for complex orchestration logic. Keep Luau for `show_visual` and ZGX UI plugins! Optional phase-later persistent Python kernel for data/RLM power users.)*
  - **Available on BOTH transports**:
    - CLI-first harnesses: `pacific exec --stdin` (or `pacific exec 'async () => { ... }'`)
    - Sandboxed 2-tool MCP bridge (Codex sandboxed modes): add a 3rd tiny tool `pacific_exec` alongside `pacific_discover` and `pacific_call` (~1.6 KB total)!
  - **Typed SDK inside `pacific_exec`**:
    ```ts
    // All calls run inside engine with run-scoped auth, depth/budget enforcement & structured telemetry
    pacific.spaces.discover({ query?, device? })
    pacific.threads.find({ q?, file?, tree?, status?, limit? })
    pacific.threads.read(id, { mode: "compact" | "slice" | "search" | "extract", question?, start?, limit? })
    pacific.threads.spawn({ prompt, title?, harness?, model?, isolation?, stackedOn?, draft?, wake? })
    pacific.threads.spawnMany(specs, { maxConcurrency?: 8 })
    pacific.threads.collect(ids, { timeoutMs?: 0, waitAny?: false }) // returns status + cost + tokens + summary
    pacific.threads.send(id, text, { delivery?: "steer" | "followup" | "inject", noReply?: false, peer?: false })
    pacific.threads.verify(id, { spec, harness?, model? }) // blind cross-vendor verifier!
    pacific.board.post / read / claim / release / vote / tally
    pacific.artifacts.read / write / patch / list / copy
    pacific.inbox.read / count
    pacific.mcp.search(query) / call(server, tool, args)
    pacific.workflow.step(key, fn) // idempotent cached step by (runId, key, inputHash)!
    ```
  - **Idempotent Workflow Caching (`resume_from_run_id`)**: Inspired by Claude Code & DSH `Workflow`: scripts can pass `run_id` / `resume_from` so completed `spawn()` or `mcp.call()` steps with identical inputs hit the local run-journal cache instead of re-spending tokens on retry.
- **Tool-Calling Ergonomics Overhaul** (`crates/mcp/src/cli.rs`, `crates/mcp/src/tools.rs`):
  1. **Compact Typed Signatures in `list`**: `pacific tool list` prints 1-line typed signatures (`find_threads(q?, file?, project?, status?, after?, limit=20)`) instead of prose-only summaries—eliminating the `list` → `schema` → `call` extra turn for 80%+ of calls.
  2. **BM25 + Trigram Tool Search**: Upgrade `--search` in `pacific tool list` and `pacific mcp tools` from simple substring match to ranked fuzzy + tag search.
  3. **Self-Correcting Validation Errors**: When an agent passes invalid JSON/enum/missing fields, return the exact field diff + allowed values + 1-line valid example (following Cursor's sandbox-denial lesson: *"a denial the model can read is a denial it can act on"*).
  4. **Automatic Output-to-Disk Spill & Image Shrinking**: Truncate oversized tool/MCP outputs (>16 KB / 400 lines) with a saved scratch path (`Full output (142 KB) saved to ~/.pacific/run-blobs/<id>.txt — filter with pacific_exec or read lines`), and auto-downscale giant images (fixing the HarnessTax request-size failure mode!).
  5. **Doom-Loop & Hung-Command Guard**: Detect ≥3 identical failing tool calls in a row (OpenCode `doom_loop`) and inject a structured nudge; enforce configurable command timeouts across all wrapped harnesses.

### Phase 4 — Effortless Agent Communication, Tree Shared State & Blind Cross-Vendor Verification (Weeks 8–10)
**Goal:** Give multi-agent trees the exact coordination substrate that turned Capy Swarms from "$18k / 2 bugs" into "990 verified bugs / 94.6% accuracy" and closes ParallACT's 62%→16% coordination gap.
- **Structured Agent Communication** (`crates/mcp/src/tools/delegation.rs`, `crates/engine/src/delegation.rs`):
  - **Vertical by Default, Explicit Peer & Nuclear-Family Routing**: Inside a subagent tree, parent↔child reporting is automatic; sibling messaging is opt-in per tree policy (preventing Capy's $O(N^2)$ chatter trap) while root-tier peers & Captains can exchange direct messages with **`no_reply: true`** (one-way handoffs that don't waste a reply turn!).
  - **3-Tier Delivery Semantics** (DSH pattern): `delivery: "steer"` (next step boundary), `"followup"` (after current turn), `"inject"` (append to context without waking an idle thread).
  - **Non-Waking `progress_note(message)`** (Prime Agent pattern): throttled 1/10s beacon shown live in parent's `task_status`, `collect()`, and ZGX UI without waking or bloating parent history.
  - **Typed Inbox (`inbox_read` / `inbox_count`)**: filterable by `class` (`subagent-done`, `subagent-failed`, `subagent-ask`, `peer-message`, `command-done`, `ci-event`, `timer`) and `sender`.
  - **Prompt-Injection Defense on Subagent Returns**: Keep quoted/delimited subagent blocks AND add optional **content-sanitization / untrusted-data framing** on child results (Claude Code audited-delivery pattern) so an injected repo file read by a child cannot hijack the parent orchestrator.
- **Tree-Scoped Shared State Outside Chat**:
  1. **Pacific Tree Artifacts / Drive** (`crates/engine/src/artifacts.rs`, backed by Loro + content-addressed blob store, optionally synced across devices & mounted/linked at `.pacific-tree/` or accessed via `pacific artifact`):
     - Per-path versioned documents with **CAS revision checks & merge rejection** (Amp `artifact` + Capy per-path Drive—zero git-head lock contention!).
     - Workers write large reports, test logs, diffs, and screenshots to artifact paths and return only a 10-line summary + path pointers to their parent.
     - Cross-thread file transfer helper (`pacific artifact export <path> --to-workspace`) for explicit Amp-style file exchange across isolated worktrees/Cloud sandboxes.
  2. **Pacific Tree Board** (`crates/engine/src/tree_board.rs`, stored per `root_chat_id` in SQLite/Loro):
     - `board.post(topic, body, key?, metadata?)` / `board.read(topic?, since_seq?, limit?)`
     - `board.claim(key, ttl_s, write_scopes?, blocked_by?, note?)` / `board.release(key)` — **atomic compare-and-swap task claiming** + **advisory `writeScopes`** (warns or blocks before two parallel workers edit the same file!) + **`blockedBy` acyclic DAG**!
     - `board.vote(proposal_id, choice, rationale)` / `board.tally(proposal_id, quorum?)`
     - **Non-waking writes** (DSH rule!): board mutations NEVER spam wake messages into agents; agents inspect the board on demand or at turn boundaries.
- **Built-In Blind Cross-Vendor Verification (`verify_thread`)** (`crates/mcp/src/tools/meta_harness.rs`):
  - One-line tool/SDK call: given a worker's `thread_id` (or worktree/branch) + acceptance criteria/commands, Pacific automatically picks a **different provider/model family** (e.g., if author was `claude-code`, defaults verifier to `codex` or `gemini`/`opencode`), creates a **fresh read-only worktree or Cloud sandbox**, passes **ONLY the diff + acceptance spec + test commands (zero author reasoning/chat history)**, runs deterministic gates + adversarial review, and returns `{ verdict: "pass" | "fail" | "needs_revision", evidence, findings[] }`.

### Phase 5 — Spaces 2.0 (Captains/Swarms), Cross-Harness Continual Memory & Automations (Weeks 10–14)
**Goal:** Turn Pacific into an autonomous, self-improving, cross-harness engineering platform.
- **Spaces 2.0 & Coordinator Threads (Amp Spaces + Capy Captains)**:
  - Any Space or promoted thread can act as a long-lived coordinator with three convention files stored in Pacific's synced Drive: `AGENTS.md` (coordinator policy), `CREW.md` (auto-loaded into every spawned child), and `NOTES.md` (living roadmap).
  - **`/goal` (Metric & Outcome Goals)** + **`/swarm` (Metric Hillclimb, Batch Sweep, Multi-Part Build)** with upfront **Budget/Concurrency/Model Proposal Cards** (hard engine-enforced limits—zero spend until approved!).
  - **UI Visualization in ZGX (`apps/zgx/ui/`)**: Nested subagent tree explorer (positional `1.3` breadcrumbs, status badges, cost/token rollups, one-click inspect/steer/stop), Tree Board & Artifacts tab in the companion panel, and Kanban/Space overview!
- **Cross-Harness Continual Memory & Skills (`H = (ρ, G, K, M)`)** (`crates/engine/src/memory.rs`):
  - Store user-, project-, and space-scoped **Prompt Notes, Memories, `SKILL.md` Skills, and Custom Subagent Profiles** in Pacific's local-first Loro/SQLite store—versioned with rollback IDs!
  - Inject a **frozen startup snapshot** into **every wrapped harness** (Claude Code, Codex, Cursor, OpenCode, Pi, Hermes, etc.) via each harness's native instruction channel (`--append-system-prompt`, `developerInstructions`, etc.)—bringing Omnigent's **3× pass rate / -31% tokens** cross-harness learning to Pacific!
  - **`/refine` Self-Improvement Loop** (Prime Agent + Continual Harness): non-blocking background trajectory analyzer proposes minimal evidence-backed CRUD edits to memories/skills/rules, applies at turn boundary (or awaits user approval), and supports instant rollback by refinement ID.
- **Event-Driven Wakes & Automations**:
  - Wake threads on GitHub CI failures/passes, PR reviews, merge conflicts, timers, and webhooks with per-event `React | Keep as context | Ignore` settings (Capy Async Work).

---

## Part VI — Rigorous Evaluation & Hill-Climbing Suite (`pacific-eval`)

### 6.1 Five Non-Negotiable Scientific Rules (Preventing Hill-Climbing Mirage)

Based directly on *What Does a Harness Buy?* (`2610.04433v3`), *HarnessTax* (`2612.05657`), *HarnessOpt-Bench* (`2608.06301`), *OpenCollab* (`2609.38345`), and *The Scaffold Effect* (`2607.22585`):

1. **Always Measure Against a Rerun Yardstick (`K ≥ 3`)**: Single-run deltas of 2–6 pp are indistinguishable from noise. Every candidate comparison runs **≥3 independent repeats per task**, using paired McNemar tests (single-run) or paired task-bootstrap 95% CIs (`B = 10,000`) and reports the **baseline rerun flip rate** alongside the candidate gain.
2. **Strict `dev` / `val` / `test` Split Discipline** (HarnessOpt-Bench):
   - **`dev` (25%)**: Full trajectories, error logs, and per-case diagnostics visible for root-cause debugging.
   - **`val` (35%)**: Aggregate scores + cost/latency only—used to choose among candidate harness changes.
   - **`test` (40%)**: Frozen and untouched until milestone promotion.
   - **Cross-Harness Transfer Check**: Every improvement tuned on primary harnesses (e.g., `claude-code` + `codex`) MUST be verified on ≥2 held-out wrapped harnesses (`opencode`, `pi`, or `gemini`/`antigravity`) to prevent overfitting to one provider's quirks.
3. **Pareto-Frontier Multi-Metric Scorecard (Never Pass Rate Alone)**: Every eval run logs 7 first-class metrics:
   - **Quality**: Mean module score, Full-Credit Rate (`R1`), High-Credit Rate (`R0.8`), Safety Gate Pass (`g ∈ {0,1}`).
   - **Efficiency**: **Amortized Cost per Solved Task** (`Σ cost_all_trials / #solved`, including failed runs!), Total Tokens / Solved Task, Model Turns.
   - **Speed**: Wall-Clock Latency (p50 / p95).
   - **Cache Health**: **Prompt Cache Hit Rate** (`cached_read_tokens / total_input_tokens`, target **≥90%** on multi-turn/tree runs!).
   - **Oversight Tax**: **No-Action Turns per Task** & Human Escalations per 100 Runs.
   - **Multi-Agent Validity**: **Structural Adherence** (`adh(r)` across participation, delegation, role boundary, budget, flow, context) and **CACE** (`ΔPass@1 / Adherence`).
   - **Diagnostic Fingerprint**: 6-class failure breakdown (`REASON`, `VERIFY`, `TIME`, `MAX_TURNS`, `HANG`, `ERROR`).
4. **Hermetic, Offline Environments**: Enforce network egress blocks (except model API) during coding benchmarks so agents can never fetch upstream fixes from GitHub (71% contamination rate observed in `2610.04433v3` before network isolation!). Pin wrapped harness versions.
5. **Dual-Axis Verification**: Separate **Meta-Harness Native Suites** (measuring the new Pacific capabilities directly) from **External Coding Benchmarks** (measuring Pacific's single-agent "Harness Tax" and long-horizon advantage).

### 6.2 The 6-Suite Pacific Benchmark Matrix (`pacific-eval`)

| Suite | Size & Split (d/v/t) | What It Tests | Deterministic / LLM-Free Oracle | Primary Hill-Climbing Targets |
|---|---|---|---|---|
| **A. `DiscoverBench`** *(Spaces & Threads)* | 40 tasks (10 / 14 / 16) over a seeded synthetic workspace (500 threads, 15 spaces, 3 devices, git histories) | Finding threads by **file touched**, keyword/phrase, branch/commit, date range, status, and cross-device Space/repo identity. | Exact target `threadId` / `spaceId` match + Recall@5; hard budget of ≤3 tool calls. | Recall@5: **≥95%**; Median turns-to-find: **≤1.5**; Discovery tokens: **-70%** vs. current `list_chats` + `read_chat` loop. |
| **B. `ReadThreadBench`** *(Long-Thread Extraction)* | 30 tasks (8 / 10 / 12) over 100k–2M-token multi-compaction transcripts | Extracting exact decisions/scripts/bugs where **earlier hits were revised, reverted, or contradicted**, or where tool calls failed. Includes **self-history** queries. | Automated assertions on extracted facts/code + adversarial "stale-hit trap" detector (0 credit if reverted attempt is returned). | Fact accuracy: **≥90%**; Stale-hit hallucination: **<5%**; Parent context tokens ingested: **≤5k** (**≥50×–200× reduction** vs. raw read). |
| **C. `ToolModeBench`** *(Code Mode & Tool Ergonomics)* | 40 tasks (10 / 14 / 16): wave launches, cross-MCP data joins, filtered sweeps, malformed-arg recovery | Compares (1) CLI-only vs. (2) 2-tool bridge vs. (3) `pacific_exec` Code Mode + typed `list` signatures + self-correcting errors. | Exact end-state assertions on created threads, MCP mutations, and filtered JSON output. | Model turns: **-50%+**; Context payload: **-80%+**; Zero-retry tool-call accuracy: **≥95%**. |
| **D. `NestRLMBench`** *(Recursive Nesting & Governance)* | 30 tasks (8 / 10 / 12): 2–3 level decompositions, parallel + stacked work, mid-flight steer, cascading cancel, budget/cycle traps | Tests depth 1 vs. depth 2–3, `draft` launch, `wait_any`, `progress_note`, BFS cascading stop, hop/budget caps, cycle refusal. | End-artifact verifier + **OpenCollab Adherence** (all 6 axes) + **CACE** + zero orphan processes / zero budget overruns. | Adherence: **≥90%**; Zero orphan children on cancel; 100% deterministic budget & cycle enforcement; Positive **CACE** on deep tasks. |
| **E. `CoordBench`** *(Shared-Codebase Multi-Agent)* | 40 tasks (10 / 14 / 16): 15 complementary + 15 contradictory (ParallACT-style) + 10 multi-module builds (MSEval-style) | Ablates (1) shared folder naive parallel vs. (2) `worktree` + Tree Board (`writeScopes`/`claim`) + Artifacts vs. (3) + **Blind Cross-Vendor Verification** (Claude ↔ Codex). | Joint test suite (BOTH specs must pass simultaneously!) + merge-conflict count + maintainer-grade false-positive rate. | Close ParallACT contradictory gap (**16% → ≥55%+**); Complementary joint pass (**≥80%**); Verified-finding precision **≥90%**. |
| **F. `ExternalBench`** *(Pareto Frontier & Harness Tax)* | 50-task unsaturated stratified subset: 20 SWE-bench Verified `hard45` / Pro + 20 Terminal-Bench 2.0/Pro + 10 Harness-Bench multi-module workflows | Runs fixed models through stock wrapped harness (`claude-code`, `codex`, `opencode`/`pi`) vs. **same harness inside Pacific** (single-agent & RLM/multi-agent modes). | Official Docker/Daytona/Harbor benchmark verifiers (`R1` + partial credit). | Single-agent **Harness Tax ≤ 1.05×** stock cost (zero overhead penalty!); Long-horizon / multi-module tasks **beat stock native harness on Pareto frontier** (higher score and/or ≥30% lower cost/solve). |

### 6.3 Continuous Hill-Climbing Cadence & Automated Optimization Loop

1. **Tier 1 — PR Gate (~5 min, deterministic + mock/cheap models)**:
   - Runs prefix-cache byte-stability test, loop/cycle/budget/cancel unit & integration suites, and a 12-task fast subset of `DiscoverBench` + `ToolModeBench` + `NestRLMBench` (mock + fast model). Blocks any regression in schema bloat, cache breaks, or cancel leaks.
2. **Tier 2 — Nightly Hill-Climb (`dev` + `val`, `K=3`)**:
   - Runs full Suites A–E on `dev` (emitting rich trajectory bundles for failure clustering) and `val` (aggregate Pareto dashboard: Score, Cost/Solve, Cache Hit %, Turns, No-Action Turns, Adherence, Failure Fingerprint).
   - Tracks normalized gain $g = \frac{\mathcal{E}(H^+) - \mathcal{E}(H_0)}{1 - \mathcal{E}(H_0)}$ per phase commit.
3. **Tier 3 — Milestone Promotion (`test` held-out + Suite F + Cross-Harness Transfer)**:
   - Before shipping each phase, evaluates on frozen `test` partitions and `ExternalBench` across ≥3 wrapped harnesses (`claude-code`, `codex`, `opencode`/`pi`).
4. **Dogfooding Pacific on Pacific (Self-Optimizing Meta-Harness)**:
   - Once Phases 2–5 land, run a **Pacific Space/Captain** in **Metric Hillclimb `/swarm`** mode following the **HarnessOpt-Bench** protocol: the optimizer reads `dev` failure traces from `pacific-eval`, edits Pacific's prompts, tool descriptions, `read_thread` prompts, coalescing timings, or `pacific_exec` helpers in isolated worktrees, validates on `val` (`K=3`), and opens PRs only for statistically significant Pareto improvements!

---

## Phased Rollout Summary & Expected Impact

| Phase | Core Deliverables | Primary Eval Suites Moved | Target Impact |
|---|---|---|---|
| **Phase 0** *(Wk 1–2)* | Structured run-event telemetry, frozen-prefix CI test, `pacific-eval` baseline (`K=3`) | All (baseline) | Ground-truth observability; eliminates single-run guesswork |
| **Phase 1** *(Wk 2–4)* | SQLite FTS5 + file-touch index, `find_threads` DSL, rich `discover_spaces`, compact `read_thread` + v2 reader subagent | **Suites A & B** | ≥95% discovery Recall@5; **50×–200×** smaller thread reads; <5% stale-hit rate |
| **Phase 2** *(Wk 4–6)* | Depth 1–8 nested subagents, `1.3` tree paths, BFS cascading stop, urgent-bypass coalescing, `worktree`/`cloud`/`stacked_on`, `draft`, Idle→Inactive eviction, hard loop/budget caps | **Suite D** | ≥90% nested Adherence; 0 orphan processes; safe deep trees |
| **Phase 3** *(Wk 6–8)* | QuickJS sandboxed `pacific_exec` (Code Mode + `resumeFromRunId` workflow cache), typed signatures in `list`, BM25 tool search, self-correcting errors, disk-spill truncation, `doom_loop` guard | **Suites C & F** | **-50%+ turns**, **-80%+ tool payload bloat**, ≤1.05× single-agent Harness Tax |
| **Phase 4** *(Wk 8–10)* | Tree Artifacts/Drive (CAS per-path), Tree Board (atomic TTL claims + `writeScopes` + non-waking writes), `progress_note` / `no_reply` / 3-tier delivery, **Blind Cross-Vendor Verification** | **Suites D & E** | Closes ParallACT conflict collapse; ≥90% verified finding precision |
| **Phase 5** *(Wk 10–14)* | Spaces 2.0 (Captains, `/goal`, `/swarm`, proposal cards), Cross-Harness Continual Memory (`H=(ρ,G,K,M)` + `/refine`), event-driven CI/PR/timer wakes | **Suites E & F** | Cross-harness compounding gains; autonomous multi-day software factories |

---

## Locked Design Decisions

1. **Sandbox runtime for `pacific_exec` (Phase 3):** **Embedded QuickJS (`rquickjs`)** with a typed async JS/TS SDK (`pacific.*`, `mcp.*`, `rlm.*`) — zero external dependencies, <2 MB footprint, millisecond startup, memory/fuel limits, and strong model priors for `Promise.allSettled` batching across local and Cloud sandboxes.
2. **Communication topology inside nested subagent trees (Phases 2 & 4):** **Capy's model** — runtime-enforced **vertical-only parent↔child reporting** inside subagent trees (zero sibling cross-talk by default to prevent $O(N^2)$ chatter), open **lateral peer handoffs** (including one-way `no_reply`) at the root crew / Space-coordinator tier, plus a tree-wide **non-waking Tree Board** and **Tree Artifacts / Drive** shared across the entire tree.
3. **Default isolation for write-capable subagents (Phase 2):** **Auto-provision managed git worktrees** (`~/.pacific/worktrees/`, using CoW/reflink where supported) whenever parallel write-capable children run in the same space, while read-only/plan subagents default to `shared` (parent tree).
4. **Implementation & Evaluation Status:** Phases 0–5, `crates/codemode`, `crates/eval` (230 tasks / 42 strict gates), and 3 rounds of adversarial review have been implemented and verified.
