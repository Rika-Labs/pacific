# Why the new harness ties with the old one, and how to fix it

Status: proposed, 2026-12-25. Nothing below is built yet unless it says so.

## What we measured

`scripts/eval/live-ab.sh` ran the same plain requests on the real old build (`7b4b7bf0`) and the new one:
4 tasks, 3 seeds, 3 agents, 72 live runs. Both passed 36/36. Median time ratio new/old was 0.99 and context 1.01.
Claude used more context on the new build in 9 of 12 pairs.

On top of that, a scripted stand-in agent (no model calls) recorded what each build's tools return.

## Why there is no difference

### A. The new features aren't used

Over the 27 new-build runs that looked something up (9 per agent). Recorded commands are cut at 300 characters, so counts
are minimums.

| Feature | Runs that used it |
|---|---|
| `read_thread` mode `extract` | 0 |
| `read_thread` mode `search` | 0 |
| Code Mode script | 2, both failed, then fell back to shell |
| Search filters (`project:` and so on) | 11 |

Agents went to `find_threads`, `read_thread` and `create_threads`, then looped and filtered in their own shell, as they did
on the old build. Causes:

1. **The descriptions were stripped.** `read_thread` lists `mode`, `question`, `pattern`, `start` and `role_glob` with no
   explanation, and lost the old text for `limit` and `offset`. A test holds the full catalog under 48 KB
   (`crates/mcp/src/tools.rs`, near line 3498), but agents on the CLI never load that catalog.
2. **Names don't match what models guess.** Claude sent `query` to `find_threads` in 8 of 9 runs; only `q` is accepted.
   Codex wrote `pacific.find_threads` in Code Mode; only `pacific.threads.find` exists, and the error is "not a function".
3. **The menu got longer.** 51 tools became 82. `pacific tool list --search thread` went from 3.0 KB to 6.4 KB.

### B. Two features are wrong when they are used

4. **`extract` can return the replaced decision as the current one.** For "which port did we finally decide", it answered
   "Latest authoritative state: ... port 8080 with HS256". The thread's real decision was message 61, which said "That
   replaces the first proposal and is final." The code (`thread_reader.rs`, `detect_supersession_marker`) recognises 17
   fixed phrases, and that isn't one. Otherwise keyword overlap outranks recency. The offline tests use phrases from the list
   ("instead", "Final decision"), so they passed. No model backend is connected to `extract`.
5. **Search finds the question, not the answer.** `find_threads` returns the asking thread, ranked first. It also needs every
   word to match (`to_fts5_match` joins with AND). "refresh token expired too early" returned only the asking thread.

### C. The baseline was already good

6. The old build already used the CLI with no tool schemas in context. The "97% smaller catalog" compared against a mode the
   old build didn't use by default for these runs.
7. Several offline suites write the old build's failure by hand (`ArmOutcome::fail` with a fixed note, as in `tool_mode.rs`
   and `external.rs`). "4.8% to 100%" is not a measurement of the old build.

### D. The live tasks can't show a gain

8. The old build scored 100%, so nothing could beat it. No task needed what is new: large workspaces, nested children,
   conflicting parallel edits, or blind verification.

## What published work says

| Finding | Source | Bearing on us |
|---|---|---|
| Too many or overlapping tools distract agents; many invalid-parameter errors point to unclear descriptions or missing examples | [Anthropic, tools for agents](https://www.anthropic.com/engineering/writing-tools-for-agents) | A1, A2, A3 |
| Examples in tool definitions raised complex-parameter accuracy from 72% to 90% (internal test) | [Anthropic, advanced tool use](https://www.anthropic.com/engineering/advanced-tool-use) | A1 |
| Scripted tool calls help with 3+ dependent calls or large data, and less with quick, small lookups | same | Our tasks were mostly the second kind |
| Renaming tool parts to what models expect cut schema-mismatch errors by 80% (small models only) | [PA-Tool](https://arxiv.org/abs/2510.07248) | A2 |
| A skill was never opened in 56% of cases; putting the same content in always-loaded context went from 53% to 100% (one vendor's suite) | [Vercel](https://vercel.com/blog/agents-md-outperforms-skills-in-our-agent-evals) | Optional features go unused |
| Cutting an agent to two tools was 3.5x faster (5 queries only) | [Vercel](https://vercel.com/blog/we-removed-80-percent-of-our-agents-tools) | A3; read in summaries, not the post itself |
| At 100% an eval only catches regressions; start where the agent struggles, with 20-50 tasks from real failures | [Anthropic, evals](https://www.anthropic.com/engineering/demystifying-evals-for-ai-agents) | C, D |
| Multi-agent: +81% on work that splits up, -70% on sequential planning; little gain where one agent is already strong | [Scaling agent systems](https://arxiv.org/abs/2512.08296) | Judge delegation only on work that splits up |

## The plan

Each step has a check that decides whether it stays. Steps 1 and 2 can go in parallel; 3 needs both.

### 1. Make the features correct

- [x] Code Mode `threads.read`, `threads.verify` and `threads.startDrafts` no longer always fail. *(done, uncommitted)*
- [x] `find_threads` leaves out the asking thread, unless it is asked for by id.
- [x] Search tries all words first, then falls back to any word, ranked by how many match.
- [x] `extract` stops claiming a "latest authoritative state". It returns matching messages in time order, newest marked, and
      the agent decides. Delete the phrase list rather than growing it.
- [x] Check whether agents lost sight of threads in other projects. `agent_can_read_chat` allows only the same project or
      tree; the old build's scope hasn't been compared. *(Compared: the old build let an agent read any thread in the workspace;
      the new one only its own tree and space. The old reading scope is back: an agent can read any thread.
      Messaging and stopping keep their rules.)*

**Check:** 30 decision threads with varied wording, written without looking at the code. The current decision is present every
time and a replaced one is never labelled current. 30 plain-language searches: the right thread is in the top 3 at least 90%
of the time.

Found on the way, by the live runs:

- [x] `isolation: "worktree"` only wrote a label, and the child shared its parent's folder. It now makes a worktree, from
      `create_thread`, from Code Mode's `spawn` and when a draft starts.
- [x] Code Mode crashed on any call that starts a process (`spawn` with a worktree, `verify`). Host calls now run on the engine's
      own runtime.
- [x] A child's own children were never recorded, so their results didn't wake it and its parent was told it had finished.

### 2. Make the features easy to find and hard to get wrong

- [x] `find_threads` takes `query`, with `q` still accepted.
- [x] Code Mode offers the CLI's tool names (`pacific.find_threads(...)`) as well as the grouped ones, and an unknown name
      answers with the nearest real one.
- [x] Every parameter says what it does, and the ten most-used tools carry one example each. Apply the 48 KB limit only where
      the full catalog is really sent; budget `tool list --search` output instead.
- [x] `read_thread` picks the mode itself: `question` means extract, `pattern` means search. `mode` becomes optional.
- [x] `tool list` shows everyday tools first and groups the rest (board, artifacts, memory, refine, telemetry) under one line
      each. `--search` returns at most 8.
- [x] The standing instructions say *when* to use a feature ("more than about five threads: one `pacific exec` script") with one
      working example, instead of naming features.

**Check:** rerun the same 72 runs. First-call parameter errors near zero (Claude is at 8 of 9), no failed Code Mode scripts
from wrong names, and Claude's context no higher than on the old build.

### 3. Measure where a gain is possible

- [x] Hard tasks with neutral prompts, aiming for 20 to 60% on the old build:
  - find a decision among 500 threads, where the wording differs and near-misses exist
  - combine facts across 60 threads
  - two children editing the same file, both changes needed
  - work that needs a child to start its own children
  - a child that reports success wrongly
- [x] Tasks where the new features should *not* be used, so we notice overuse.
- [x] Pilot 3 runs per task. Drop tasks both builds always pass or always fail, then run at least 10 per build and agent.
- [x] Record full commands (now cut at 300 characters), tokens, and which features were used.
- [x] Keep half of the tasks unseen until the end.
- [x] Offline suites: remove hand-written baseline failures and stop reporting a before/after number. Keep them as regression tests.

**Check:** at least 3 hard tasks where the old build scores under 60%. Without that we can't claim anything either way.

### 4. Keep what earns its place

Run the hard tasks with one feature group turned off at a time: search, Code Mode, board and artifacts, nesting, isolated
worktrees, verifier, memory and refine.

- **Keep:** clearly better pass rate, or the same pass rate for at least 20% less time or context.
- **Hide or remove:** no measurable effect, or never used without being told to.

Safety features (limits, stopping a whole tree, access checks) are judged by their own tests, not by this rule.

## Results

Claude only: Codex and Antigravity had no quota left. Ten new seeds per build and model in each row; every trial had its own
scratch folder. An earlier batch without that let trials read each other's files, and was thrown away.

| Task | Model | Old | New | Seconds, old / new |
|---|---|---|---|---|
| Find one decision in 500 threads | default | 10/10 | 10/10 | 23 / 11 |
| Find one decision in 500 threads | Haiku | 6/10 | 10/10 | 42 / 12 |
| Children with children of their own | default | 0/10 (not allowed) | 10/10 | 61 / 63 |
| Children with children of their own | Haiku | 0/10 (not allowed) | 7/10 | 56 / 50 |
| Four children, one file | default | 10/10 | 10/10 | 28 / 32 |
| Four children, one file | Haiku | 6/10 | 8/10 | 34 / 30 |
| Six everyday tasks | default | 60/60 | 60/60 | 11.4 / 10.0 |

- The check "at least 3 hard tasks where the old build scores under 60%" was **not met**: only `nested` did, and the old build
  can't do that one at all. `incidents` and `claim` were passed every time by both.
- `nested` is no longer held back: its first run (14/20) showed the bug above, and the row here is after the fix.
- Haiku's remaining failures are children given less access than their parent, waiting for a person to approve a command.

### Step 4

- **Kept:** search, `read_thread` with a question, child threads, nesting, worktrees.
- **No measurable effect:** telling agents about Code Mode (30/30 with and without, same time, context 5% lower, p=0.2). Agents found
  and used it either way. Left in.
- **Deleted** (called in 0 of 188 runs): board, tree artifacts, memory, refine, inbox, progress notes, verifier, drafts,
  coordinator goals, wake policy, telemetry. Their tools, requests, stores and tests are gone. A thread saved as a draft now
  loads as an ordinary thread.
- **Agents can read threads in other projects.** Messaging and stopping threads follow the same rules as before.
- Not switched off one by one: a group nobody calls can't change a result beyond the text it adds.

## Order

1. Steps 1 and 2, then the 72-run check.
2. Step 3's pilot.
3. The full hard run, then step 4's cuts.

If the new build still ties on the hard tasks after steps 1 and 2, the answer is a smaller harness: fixed search, child
threads and isolation, without the rest.
