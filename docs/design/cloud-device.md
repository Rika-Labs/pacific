# Cloud device and credential vault

Status: implemented (2026-12-25). Supersedes the "restricted runners are deferred"
note in the encrypted-sync RFC for the Cloud device only.

## Product shape

**Cloud is a place a session runs, and every Cloud session gets its own machine.** It is a
row of the composer's device menu, after the devices holding the project: offered while Cloud
is on, for any project whose GitHub repository (the folder's `origin`) the Pacific GitHub App
reaches. Picked, the composer drops the checkout menu (the machine clones the picked branch
fresh), and the model menu offers only the agents Cloud has an active account for. A session started there runs in its own sandbox — which clones the repository, sleeps
when the session is idle and wakes when the thread is sent to — instead of on the computer the
project lives on, which may then be offline. Cloud has its own providers: a provider works there
only once an account has been connected *for Cloud* (Settings → Providers, with Cloud picked in
the device switcher). Cloud is listed there as one entry, never its session machines; no other
device list shows it.

- Providers on Cloud: every built-in agent — Claude Code, Codex, Cursor, Devin, Grok, Hermes,
  fx, Pi, OpenCode, Antigravity and Muse Code — each on the vault credentials listed in
  "Providers" (agents added from the ACP registry stay on the devices that added them). A
  machine installs an agent's CLI the first time a session runs it.
- Repositories on Cloud: **GitHub repositories** the user installed the Pacific GitHub App on.
  Each session sandbox clones its project's repository from the branch picked in the composer;
  agents get the user's own GitHub token, narrowed to that repository, for `git push` and
  `gh pr create`, so pushes and pull requests are the user's (see "GitHub").
- **Spaces and delegation.** Each new Cloud thread gets a dedicated Boat machine,
  including coordinators, members of Spaces, side threads and nested subagents. A Space can
  start with a GitHub project or a private home directory. Its threads default to its machine
  type. Choosing a particular computer runs the new thread there.
- Opt-in. Nothing is provisioned, and no credential leaves a device, until the user enables
  Cloud in Settings → Cloud. Local login stays the default everywhere.

## Topology

```
laptop engine ─┐                      ┌─ pacific-vault Worker (service binding only)
               │  WorkOS JWT          │    VaultAccount DO  per (user, provider)
               ├──────────────► edge ─┤    VaultDevices DO  per user (keys, parents, revokes)
session engine ┘  runner JWT   Worker │    secret KEK (rotatable), daily canary cron
 (one sandbox                         │
  per session)                        ├─ CloudAccount DO per (org, user): account,
                                      │    sessions (repo + sandbox + lifecycle each), metering
                                      ├─ ProjectBakery DO per user (`bakery1/{orgId}/{userId}`):
                                      │    saved per-repo/branch snapshot metadata & baking
                                      ├─ CloudIndex DO: every Cloud user & `bakery_accounts` (cron, orphan scan)
                                      └─ Workflows per session: provision / wake / sleep / delete
```

Each **session device** is an ordinary Pacific engine (`pacific headless`) running as a systemd
service inside one sandbox ([Boat](https://docs.boat.dev) today). It hosts its own DeviceRoom
and its thread, so transcripts, diffs, terminals, file browsing and side threads work unchanged. We
do not use Boat's integrated agents (`POST /prompt`): they would bypass the session doc, the
command plane and every existing UI surface. Every sandbox is created `noEnv: true` (nothing of
Pacific's Boat account reaches it).

### Devices and ids

| Device | Id | Registry row | Engine |
| --- | --- | --- | --- |
| Logical Cloud device | `cloud-{uuid}`, minted at enable | none — it is the vault parent provider connections are authorized for, and the runner JWT's `cld` | none — never dialed or forwarded to |
| Session device | `cloud-{uuid}`, minted per session | written by its engine: `platform: "cloud"`, capability `cloud-session` | `pacific headless` in the session's sandbox |

Projects stay where they are: a space on the computer whose folder it is, whose owner stamps
`githubRepo` (`owner/name` of the folder's `origin`) next to `gitDetected`, so every device can
offer Cloud without asking that computer. A Cloud session's thread row is `{spaceId: <the
project>, deviceId: <session device>, cwd: /home/user/{repo}}`. Device lists hide session
devices. Catalog requests aimed at a Cloud device (`ListHarnesses`, `ListModels`; the picker
aims at the logical device while Cloud is picked) are answered by the asking engine from its own
catalog restricted to all 11 built-in Cloud agents (`CLOUD_AGENTS` in `edge/src/cloud/models.ts`:
Claude Code, Codex, Cursor, Devin, Grok, Hermes, fx, Pi, OpenCode, Antigravity and Muse Code),
so opening a composer never wakes a sandbox.

### Session lifecycle

1. **Create.** When a thread is created with Cloud picked (`createChat {cloud: true}`), the
   creating engine looks the project's `githubRepo` up in the repositories Cloud reaches and
   calls `POST /cloud/{org}/sessions {chatId, spaceId, repo, branch?}` (idempotent per thread),
   which mints the session device id, claims its device room for the user and starts the
   ProvisionWorkflow; the thread row is written with that device as host and the machine's
   checkout as cwd. The first send queues in the thread doc as usual and is executed once the
   engine is up.
2. **Provision.** Sandbox created with the enrollment and the project
   (`PACIFIC_CLOUD_ACCOUNT`, `PACIFIC_CLOUD_CHAT`, `PACIFIC_CLOUD_REPO`, `PACIFIC_CLOUD_PATH`,
   `PACIFIC_CLOUD_BRANCH`) in its per-sandbox env; the engine installs, enrolls, clones the
   repository with its GitHub grant (public repositories need none) and only then drains the
   thread's commands. With `CLOUD_TEMPLATE` set, sandboxes start from that named snapshot (engine
   pre-installed, no identity) instead of installing.
3. **Sleep.** After `CLOUD_IDLE_MINUTES` without activity (no turn running, no one doing anything on it)
   the session's sandbox is stopped. Archiving a thread lets it sleep.
4. **Wake.** A send to the thread nudges its host device; a nudge to a sleeping session device
   wakes it, and the queued command runs once the engine reconnects. A send also recovers a
   session in `error` that still has a sandbox, unless the failure is one a retry can't fix
   ("Machine sizes"). Merely viewing a sleeping thread (or its sidebar row) does not wake it:
   client dials to a sleeping session device get the ordinary offline answer, and the UI offers
   an explicit Wake for files, terminals and diffs.
5. **Delete.** Deleting the thread (or Cloud) runs the DeleteWorkflow: revoke the
   session device, stop, capture final usage, delete the sandbox. The transcript stays.

At most `CLOUD_MAX_AWAKE` (default 5) sessions per user are awake at once; waking another puts
the least recently active idle session to sleep first, and fails with a clear error when every
awake session is busy.

## Edge: Cloud control plane (main Worker)

### CloudAccount DO — `cloud1/{orgId}/{userId}`

Single source of truth for one user's Cloud: account state and logical device id; sessions
(`chatId → {deviceId, spaceId, repo {fullName, cloneUrl, defaultBranch, path}, baseBranch?,
sandbox {provider, id}, state, enrollHash, runnerKey, lastTokenTs, activeRuns, lastActiveAt,
error, failedAction, generation}`); the lifecycle ledger and metering rows. Nothing is written
to the registry: Cloud is not a device.

### Runner identity — `POST /runner/enroll`, `POST /runner/token`

Each session machine's engine is its own device and never sees a WorkOS session (WorkOS
refresh tokens are single-use; sharing a laptop's `session.json` would race). Instead:

1. Provisioning passes `PACIFIC_RUNNER_ENROLL={orgId}.{userId}.{deviceId}.{code}` as per-sandbox
   env. On first boot the engine generates an Ed25519 key (`{data_dir}/runner-key`, 0600) and
   calls `POST /runner/enroll {orgId, userId, deviceId, code, publicKey}`. The DO checks the
   code hash, stores the key, and clears the code (single use). It also enrolls the same key
   with the vault as device kind `cloud`, with the account's logical device as `parentId`, so
   providers authorized for Cloud cover every session machine.
2. Every token refresh is `POST /runner/token {orgId, userId, deviceId, ts, sig}` with
   `sig = Ed25519("pacific-runner-token\n{orgId}\n{userId}\n{deviceId}\n{ts}")`, `ts` in Unix
   milliseconds within ±120 s and strictly greater than the last accepted `ts`. The Worker
   answers with a **runner JWT** (ES256, `RUNNER_JWT_PRIVATE_KEY` secret, 1 h lifetime):
   `{iss: "pacific-edge", sub: userId, org_id, dev: deviceId, cld: accountDeviceId, kind: "runner"}`.
3. `authenticate()` accepts runner JWTs alongside WorkOS JWTs. `Verified` gains
   `deviceId?` and `kind: "user" | "runner"`. Runner tokens are refused on `/auth/*`,
   `/cloud/*` and the vault upload/admin routes, and may host only their own DeviceRoom
   (`/device/{dev}/ws?role=host`).

Deleting a session's machine (or turning Cloud off, or a vault revoke) clears its key, so the
next token refresh fails and that engine goes dark within one token lifetime.

#### Trust boundary

The sandbox runs full-access agents on arbitrary repository code, so anything that can read
`runner-key` can mint runner tokens. A runner token therefore acts as **its session's device**
(the JWT's verified `dev` claim), never as the whole user. What else it reaches is its
session's **reach**, which only the person sets:

- **`devices`** (the default). Like any of the person's devices, it reaches their other
  devices and every one of their threads: a Cloud thread's agent lists and messages threads on the
  laptop, starts threads there, and runs commands on any online device (`run_command`), as an
  agent on the laptop can. Through a client link to one of their computers that is that
  computer's whole remote interface, so a compromised session can act as the person while
  one of their computers is online.
- **`isolated`**. Its own machine, and the delegates it starts (below): it sees no other
  thread, touches none, and reaches no other device's room.

The account's default is `PUT /cloud/{org}/reach {reach}` (Settings → Cloud); a session takes
it at creation unless the composer picks one (`POST /cloud/{org}/sessions {…, reach}`), and
`POST /cloud/{org}/sessions/{chatId}/reach {reach}` changes one session's (the composer's
place menu). A delegate always takes its parent's reach, whatever it asks. Runner bearers are
refused on all three (no `/cloud/*` but delegation; `CloudAccount` refuses any machine
caller too), and on the engine they are local-only methods (`CloudSetReach`,
`CloudSessionSetReach`): neither an agent's token nor another device (a Cloud machine among
them) may call them, and a reach named in an agent's `CreateThread` is ignored.

The reach is enforced where it is kept, in the user's registry (`RegistryRoom`, meta
`runnerReach:{device}`, absent = `devices`); `CloudAccount` tells it first and records it
once it holds. Enforced at the edge:

- **Paths** (`edge/src/runner-policy.ts`, 403): no `/auth/*` org routes, no `/cloud/*`, no
  `/vault/*` except `POST /vault/{org}/grant` for its own device. `/device/{id}/*` fully for
  its own id; for any other device a client socket (`ws`, role client — that device's RPC
  surface: threads, terminals, files) and the command nudge as its reach allows (below), and
  `GET /device/{id}/status` — never the host role or that device's sidecars. No legacy loro
  rooms (`/session`, `/tail`, `/stats`, `/diff`, `/snapshot`, `/append`, `/workspace`). On
  `/registry/{org}` only row sync (`ws`, `GET rows`, `POST push`) — no `stats`,
  `push-target` (APNs titles) or `reset`.
- **Other threads and devices** (`edge/src/runner-access.ts`, asking the registry's
  `/runner-admit`): in either reach, the threads it hosts and its delegates' (a subagent's doc
  by the thread that spawned it), and its delegates' Cloud machines. With `devices`, also any
  live thread and any of the person's devices; such an admission carries the runner's
  revocation epoch, and the room is recorded. Only admissions that hold in every reach are
  cached (per isolate, 5 minutes); the rest are asked each time, so a change takes effect at
  once. Covers `/chat2/{chatId}/*`, `/blob/{chatId}/*`, attachment blobs, and another
  device's `ws`/`nudge`.
- **Revocation** (`edge/src/runner-revocation.ts`): isolating a session bumps its epoch and
  sends each recorded room a drop; a `ThreadRoom` or `DeviceRoom` closes the runner's sockets
  admitted at an older epoch (4403) and remembers the epoch, refusing a dial admitted before
  the change that arrives after it. Its registry sockets close too (1012), and its next
  state is `full`, so what it held of other devices' rows goes. A room whose drop fails stays
  recorded, and the change answers 503 until a retry closes it.
- **Registry** (`edge/src/registry-runner.ts`; the Worker stamps `x-pacific-runner-device`
  on runner forwards and strips any inbound value). Writes, either reach: `devices` only its
  own row; `chats`, `spaces`, `sessions` when the existing live row is hosted by the runner
  AND the row after the op still is (no claiming, handing away or ownerless rows); a
  delegate's thread and session rows may be deleted; deletes otherwise need a live owned row;
  tombstones are never revived; every other kind (`preferences`, `sidebarPins`, anything
  new) is refused. With `devices`, a thread hosted elsewhere may have any field set but its
  host (`deviceId`: a thread is never re-homed), and a new thread row may be hosted by any device
  (a thread it starts there); isolated, a delegate may only be renamed or archived. Another
  device's `spaces` and `sessions` rows stay its own. Refused ops are skipped individually
  (an `{t:"error", code:"not_owner"}` frame each, plus `rejected` in the ack); the rest of
  the batch applies. Reads (hello/backfill, live `rows` broadcasts, `GET /rows`): with
  `devices`, every `devices`, `chats`, `spaces` and `sessions` row; isolated, every
  `devices` row, the rows it hosts, the projects of the threads it hosts, its delegates and
  their session rows, and tombstones; never the user's own kinds. A machine whose view
  changed (a reach changed, or one that synced while it saw only its own rows) holds a
  cursor that doesn't match what it now sees, so its next state is `full`
  (`RegistryRoom.runnerBehind`, recorded per device as the seq it was sent at; sent again,
  at most three times, until the machine's cursor passes that seq).
  Presence is unfiltered, but a runner socket's presence/attribution device is pinned to its
  verified id.
- **Waking**: a Cloud machine's send (`POST /device/{id}/nudge`) wakes any of the person's
  sleeping sessions while its reach is `devices`, as their other devices' sends do; isolated,
  only its delegates (`CloudAccount.autoWake`).
- **Engine** (`crates/engine/src/rpc/agent_gate.rs`): what an agent may do is the same on
  Cloud as on a computer. It runs commands (`RunCommand`, `ReadCommandOutput`, `StopCommand`,
  `ListBackgroundCommands`, here or on another device) only from a thread with full access (what every
  harness already runs unconfined). A command running on a Cloud machine counts as background work in its heartbeat,
  so the machine stays awake for it.

User bearers are unaffected by all of the above.

#### Delegation

A Space is a thread with `role: "coordinator"`. Its first turn uses the ordinary
`opening` flag and optional `goal`. A member has `coordinatorId` and stays visible in the
Space. Side threads and subagents have `parentChatId` and `childKind`. These two
relationships are mutually exclusive. The registry's isolated view and room admission
recognize both relationships. The session record tracks the immediate provisioning
parent for lifecycle operations, completion wakeups and GitHub grants.

The user or the runner hosting the owner can call `POST /cloud/{org}/sessions` with
`chatId`, exactly one of `coordinatorId` or `parentChatId`, and optional `branch`, `config`,
`placement`, `forkFromParent`, `maxDepth`, `treePath`, `labels` and `stackedOn`. Only a parented thread takes
`childKind`. The runner must own the specified session. A coordinator must also have
a live coordinator row. The edge inherits the project, repository and reach and validates
the harness against `CLOUD_AGENTS`. It publishes the correct relationship and the new
host in a generation 2 thread row. The engine registers and queues work for the returned
device. A member starts its own delegation tree. For nested subagents the harness
derives depth and the root policy. The edge checks depth against `maxDepth` (default 3,
range 1–8), returning `409 depth_limit` when exceeded. A nested caller can lower the
inherited limit. It cannot raise it.

Runner lifecycle calls (`DELETE /cloud/{org}/sessions/{chatId}` and `POST …/{wake|sleep}`)
are limited to machines started by the caller's thread. They never transfer ownership.
Retry, session listing, projects, billing and account changes stay with the user.

A stolen runner key therefore reaches what any of the person's devices reaches. Directly, at
the edge: their threads (reading them, messaging them, starting threads on their devices) and
starting machines on the repository its session already has (bounded by credits and the awake
limit); the edge still refuses it the account (`/auth/*`, `/cloud/*`), the vault beyond its own
grant, hosting another device's room, and the person's preferences. But through a client link
to one of their online computers it reaches that computer's whole RPC surface, which acts with
that computer's own session: running commands and opening terminals there, its files, and the
calls that computer makes for the person (account, vault, Cloud and billing). So in practice a
compromised session machine can act as the person while any of their computers is online —
the trade-off accepted for Cloud threads working with every device as a computer's threads do.

### Workflows (Cloudflare Workflows)

Every provider call is a `step.do` with retries; provider configuration errors (e.g. an API
key lacking `sandbox.resume`) fail the step immediately with an operator-facing
`CloudStatus.error`. Secrets never appear in step outputs. Instance ids are deterministic per
(DO, generation), so a double click cannot run two provisions. Each state change is reported
back to the DO, which also re-checks state before and after every wait, so a lost workflow
event costs at most that wait's timeout.

All four run per session (one instance per session lifecycle, ids from the session device +
its generation).

**ProvisionWorkflow** — `create` (`Idempotency-Key: {sessionDeviceId}-g{generation}`,
`noEnv`, `ttlSeconds: CLOUD_TTL_SECONDS`, `machine: CLOUD_MACHINE`, `from: CLOUD_TEMPLATE` when
set, per-sandbox env `PACIFIC_RUNNER_ENROLL`, `PACIFIC_EDGE_URL`, `PACIFIC_DEVICE_NAME="Cloud
session"`, `PACIFIC_DEVICE_PLATFORM=cloud`, `PACIFIC_CLOUD_{ACCOUNT,THREAD,REPO,PATH,BRANCH}`) → poll
until ready → `exec` the install script → `waitForEvent("enrolled", 10 min)` (sent by `/runner/enroll`) → `ready`. The
install script (`edge/src/cloud/install-script.ts`) is idempotent POSIX `sh`: it downloads the
Linux release from `{edge}/releases/`, writes `~/.pacific/env` (0600) from the per-sandbox env
(systemd services don't see it), and enables a **system** unit `pacific-cloud.service` running
`pacific headless` as the exec user with `Restart=always`. Enabled units restart on resume
(verified on Boat: a resumed sandbox lands on a new machine in ~4 s with the service up).

**WakeWorkflow** — one step (`edge/src/cloud/wake.ts`, `fastWake`): `resume`, then at once
`pacific wake || systemctl start --no-block pacific-cloud`: a warm machine's parked engine picks up
where it was, a cold one's is started (Boat holds a command until the machine can run it,
so this races the machine's own start of its enabled units), polling the state every 250 ms,
then easing off (no Workflow sleep: those cost whole seconds). A resume during a stop is taken
(it keeps the machine); a refused one falls back to the slow poll. A wake onto another size stops
the machine first, so that never applies to it. A resume refused for good comes back typed, as
"A wake refused for want of disk" says. Then
`waitForEvent("online", 90 s)` (the runner's first token after resume); on timeout it runs one
idempotent `sudo systemctl restart pacific-cloud` and waits 5 more minutes before failing. None of
this gates the queued message: the engine drains it as soon as it joins its room, so the
workflow only decides when the session reads `ready`.

**SleepWorkflow** — `pacific quiesce` (parks the engine) → `stop` → poll until stopped, the
`sandbox-archived` webhook ending the wait early. A refused stop is retried (the provider bills
nothing while a stop is refused); it is never forced.
- *Park* (headless IPC `QuiesceForSleep`): the engine starts no new work from here on, so a send
  arriving now waits in its thread for the woken machine instead of starting a turn the stop would
  cut off ("A killed turn"). A turn in flight or a message already waiting makes it exit 75: the
  sleep is declined and the session stays `ready` (idle sleep retries a full idle window later).
  Accepted, it drops its edge connections, so a send's nudge queues in the device room until the
  woken engine joins, then flushes and checkpoints its store.
- *The stop never comes*: the workflow runs `pacific wake --abort-sleep`. Failing that too, a parked
  engine unparks itself after 20 minutes.
- *An engine that can't park* (gone, or not answering) doesn't block the sleep: its unit is stopped
  (`sudo systemctl stop pacific-cloud`) so nothing writes past the snapshot, and the next wake
  starts it afresh.

**DeleteWorkflow** — revoke the runner and its vault enrollment → `stop` → wait until stopped →
read and persist final usage (it must report `running: false`; usage is unreadable after
deletion) → `delete` → `off`. A refused stop leaves `error` + `failedAction: "delete"`; a
second DELETE resumes — and so does the DO on its own: a failed delete retries after 1, 5 and 15
minutes, then hourly (`deleteRetryAt`), and one stuck mid-way (a lost workflow) resumes after 5
minutes. Every 10 minutes the DO also checks each machine against its thread (`sweepOrphans`, via the
registry's `/chat-host`): a machine whose thread row is gone — deleted on any device, the client's
follow-up DELETE lost, or a row that never landed — is deleted once its session is 15 minutes old.
A registry it can't read skips the pass; it never deletes on doubt. The finished delete tombstones the session's device row in its user's
registry: no device lists it, and the dial gate (`WorkspaceHost::peer_liveness`) reads a deleted
device as dark, so nothing dials it again.

Idle policy: the runner posts `POST /runner/heartbeat {activeRuns, clients, backgroundRuns,
waitingRuns, diskUsedBytes, diskTotalBytes}` every 60 s, where
`clients` counts interactive relay requests it served since the previous heartbeat — sends, terminal
input, file writes, actions — never requests that only look (lists, reads, searches, watches, status:
`runner::passive`), and never open links or streams, so an app merely displaying a Cloud thread
doesn't keep its machine awake.
The DO alarm puts the device to sleep after `CLOUD_IDLE_MINUTES` (default 5) without activity.
When the provider requires auto-stop (Boat trial: ≤2 h), the DO re-extends the TTL while runs
are active, and a provider-initiated stop is detected and recorded as sleep.

### Machine sizes

The sizes live in one place, `MACHINES` in `edge/src/cloud/policy.ts`, and clients read them from
`CloudStatus.machines`. `diskGiB` is what a size *holds*, the limit a resume is refused against. It
counts what the machine added, not the base image `df` also counts (about 20.5 GiB on Boat,
`SandboxCapabilities.diskOverheadGiB`): a `default` machine reading 62 GiB in `df` fits, and one
reading 72.4 doesn't.

| Size | vCPU | Memory | Holds | Credits | Source |
| --- | --- | --- | --- | --- | --- |
| `small` | 2 | 4 GB | 51.2 GiB | 0.5× | Refused at the same figure as `default` on a shrink |
| `default` | 4 | 8 GB | 51.2 GiB | 1× | Boat's refusal text (its table says 51) |
| `large` | 8 | 16 GB | 111.8 GiB | 2× | Boat's refusal text (its table says 111) |
| `xlarge` | 16 | 32 GB | 251 GiB | 5.56× (50/9) | Boat's table (rounded down) |

A session's size starts as the account's default (`PUT /cloud/{org}/machine`, or the operator's
`POST /admin/cloud/machine`, whichever came last, over `CLOUD_MACHINE`), and only a wake changes
it: a provider changes size only on a resume, so a sandbox already up is stopped first. A size is
always the user's call, and never a machine's: runner bearers can't pick one.

**A wake refused for want of disk.** The provider module turns its refusal into a typed
`SandboxFailure` (`disk_too_small`, with `neededGiB` when it gave a figure); nothing above
`providers/boat.ts` reads Boat's wording. It is never retried, and never upsized on its own, since
credits change. The session reads `error` with `wakeBlocked: {reason: "disk_too_small", neededGiB}`
and a send leaves it alone. A wake on a size smaller than `neededGiB` is refused up front
(`409 machine_too_small`, with `machine`, `neededGiB` and `capacityGiB`); a bigger one clears the
block. A refused *shrink* leaves the machine stopped and wakeable on its own size: the session reads
`sleeping`, with `wakeBlocked` saying what the smaller size couldn't take.

Boat refuses in two ways, both seen on real machines:

- **A resume on the size it's on** is accepted (`202`). The sandbox then reads `error`, with "needs
  51.8 GiB of disk but the largest 'default' machine holds 51.2 GiB" on it. Asking again on the same
  size right away answers `409 resume_failed`. A resume on a bigger type gets it out, so a wake
  resumes a sandbox in the provider's error state rather than giving up on it.
- **A resume to a smaller type** is refused outright: `400 type_too_small`, "uses 77.7 GB of disk,
  which does not fit a 'default' machine (76.0 GB)". That's decimal GB with the base image in, and
  the same machine read "needs 51.8 GiB" above.

**Metering across a resize.** Credits come from the provider's billable seconds, which carry the
multiplier of the size that was running, so nothing here splits a stretch by size. The sandbox row
records the size it is on, which is what the live estimate between meter reads spends at, and a
resize schedules a reconcile. A day's `sandboxType` shows its last size.

### Disk

The heartbeat reports the machine's disk as `df` reads it. The edge takes off the base image and
judges the rest against what the size holds, `warn` from 80% and `critical` from 90%, so a machine
warns before it can no longer fit its size. The heartbeat's reply carries `diskCapacityGiB` for the
engine's cleanup, in `df`'s terms (what the size holds, plus the base image).

**Lazy hydration.** A resumed disk copies its files in on demand, so `df` under-reads until that's
done (seen: 26 GiB right after a resume Boat said needed 118.9). The edge therefore keeps a
high-water mark: a higher reading always counts; a lower one counts only once the disk is all
there. From a wake on, `diskHydrating` holds it. A lower reading asks the provider at most every 5
minutes (`SandboxInfo.hydrated`, Boat's `hydrated`), and the flag clears on `true`, or on a provider
that doesn't say. A refused resume's `neededGiB` also raises the mark, since it's the provider's own
figure.

**Idle cleanup** (`crates/engine/src/cloud_disk.rs`): with nothing running and the disk at the warning
level or over, at most every 15 minutes, for up to 25 s. It never holds up a sleep: `~/.boatignore`
already keeps these caches out of the snapshot. It deletes from an allow-list: always
Codex's own downloads in the managed `CODEX_HOME` (`cache/`, about 60 MB of plugin catalog, and
`plugins/cache/`, about 30 MB of the account's plugin bundles), which every wake would otherwise copy
back in while the engine starts, and which Codex fetches again itself, in the background, once it
runs (never its `auth.json`, sessions, databases or settings); always `target/*/incremental`; then, only while the disk is still over the warning level and asking again
before each, `target/*/deps` and named package-manager download caches in the home directory. A
`target` counts only if Cargo marked it as its own (`.rustc_info.json` and a `CACHEDIR.TAG` with
Cargo's signature) and git tracks nothing in it, which also rules out anything outside a repository.
Symlinks are never followed. A cache is renamed before it is deleted, so running out of time leaves
nothing half-emptied for a build to trust, and the next cleanup finishes it. It touches no login
(`~/.claude`, where a parked Claude child may hold `.oauth_refresh.lock`), and kills no process. A
failure is only logged. Right after a wake the disk reads low, so only the
always-safe first tier runs.

### Data expiry

A provider may delete a stopped sandbox's disk (Boat: 14 days after it stopped, reported as
`dataExpiredAt`; `SandboxCapabilities.stoppedRetentionMs`). `CloudSession.expiresAt` says when,
while it sleeps.

**A scheduled resume and stop keeps it.** A resume restarts the provider's clock, so a machine 12
days into its sleep comes up on its own size and goes straight back to sleep (`refreshing`,
ledger `refresh`). Its idle age doesn't change, a send meanwhile keeps it up, a failed attempt goes
back to sleep unseen, and it retries hourly. It never evicts anyone: it waits for a free slot. It's
skipped for a session blocked on disk (the user must pick a size, and `expiresAt` says by when) and
at zero credits.

Cost: machine seconds only, about a minute per machine per 12 days. That's $0.0006 on `default` and
$0.0033 on `xlarge`, billed to the user as usual (about 1 credit on `default`, 6 on `xlarge`). A
resume counts as a start, but starts are a rate limit (200 a day on Boat's $20 plan) before they are
a charge. The alternative, a saved snapshot, is $0.056 a day past the included count ($1.68 for 30
days, 10 included per $20 of plan), and restoring one means a new sandbox and re-enrollment.

**When it's gone anyway** (no credits, a user who didn't act, or the provider's refusal
`snapshot_data_expired`), the session reads `data_expired`. A send or a wake starts
nothing: an empty machine must be asked for. `POST …/retry {machine?}` starts a fresh one: the same session
device, thread, repository and base branch, a new sandbox and a newly enrolled key. The clone checks
out the session's branch from `origin` if it was pushed, so only unpushed work is lost. The
transcript lives in the thread's room, regardless.

### A killed turn

The engine marks a command handled before running it, so the command plane never runs it twice.
What follows a machine dying mid-turn is a resume or a clear failure, never silence:

- **Consumed, never resolved** (killed between the ledger write and the outcome): the drain's dead
  command sweep rejects it, and the sender sees "Not delivered".
- **Running, journal open** (the usual case): boot recovery (`SessionsEngine::recover_stale`) stamps
  the streaming reply and re-dispatches the turn, resuming the provider's session, if it is under
  12 hours old and has revivals left. That happens during assembly, ahead of the credential broker,
  so the run waits for the broker (`HarnessRegistry::expect_run_environment`): without it the agent
  has no login and can't find its own conversation.
- **Running, but it can't resume** (stale, out of revivals, nothing to run it with): the note goes
  on the reply. A kill before the reply reached disk leaves no reply to stamp, so the note gets an
  entry of its own, as does a revival that fails to start.
- **A disk older than the room** (a machine that died can return to its last snapshot): recovery
  sees no open journal. Once the room has caught up, a reply still streaming from this device with
  no run behind it, or a `Run` marked applied that this disk's ledger has never seen, gets a note
  (`DocHost::settle_rolled_back_turn`, Cloud machines only). A message still pending just runs.
- **Nobody around to boot it**: a machine that goes silent with a turn in flight would stay stuck
  until the next send. Once its heartbeats are 3 minutes late and it last reported work, the edge
  stops it and wakes it straight back, so boot recovery runs. A machine the provider lost ends in
  `error`.

### Engine updates on Cloud

A Cloud machine runs a *system* unit, `pacific-cloud.service`, not the user unit installs elsewhere
use. `pacific_update::service_unit()` knows it from `PACIFIC_DEVICE_PLATFORM=cloud` (written by the
installer on every machine), and `ServiceScope::of(unit)` picks the manager: `sudo -n systemctl` to
act, plain `systemctl` to read.

**A wake answers first and updates after** (`crates/engine/src/wake_update.rs`). The engine looks for a
release (`manifest.json`, within 5 s) before it starts any work, and leaves a normal one to the
background updater, so a queued prompt never waits for a download. Only a release that says this
version is too old for Cloud (`minCloudVersion`) is installed first (120 s): the engine restarts, and
the update trial below holds work until the new version is proven.

The message always gets answered. A check that hangs or fails, a failed or slow download, a refused
restart and a restart that never comes all lift the hold on the version already running, and the
background updater tries again once it's idle. It can't loop: a release it went back from or failed
to install isn't tried again from a boot, and one that merely failed to download waits 6 hours
(`update-boot-skip.json`). A new version that fails its trial gives way to the old one, which finds
the rollback, doesn't try again, and answers. One that hangs gives way after 5 minutes, not the 10 an
update nobody is waiting on gets.

Nothing running is cut off. Nothing starts a turn while work is held, and a terminal someone opened
ends the attempt. Past the wake, an update arriving mid-turn goes to the background path, which
waits until no run or terminal is live and, on Cloud, no message is waiting.

**Only the running version stays.** Each release is a folder of its own (`~/.pacific/app/<version>`,
about 270 MB), and a resume copies the whole disk back in, all at once, while the engine starts:
every old version kept was read in beside the one starting, and on staging a machine three updates
in answered in about 39 s instead of 18 (send to first output, n=8 each), its release check alone
taking 7 to 23 s. So once an update settles (committed, or given up), and on every start after,
`prune_installed_versions` removes the older versions and the one an update gave up on. A Cloud
machine (`PACIFIC_DEVICE_PLATFORM=cloud`) keeps none of them: going back there is a reinstall, which
downloads anyway. Other Linux installs keep the newest older one, to go back to by hand. Never
`current`, the running executable's folder, or a newer version (an update being staged).

A Cloud machine keeps the release's `pacific-engine` (78 MB). From 2026-11-07 to 2026-11-15 the
installer, the updater and the tidy left it out, when the unit's `pacific headless` linked the engine;
since 0.3.0 the release's `pacific` is the zgx app, whose `pacific headless` runs that `pacific-engine`, so
a machine without it exited at once and never enrolled. The installer keeps it now, and a repair
(`~/.pacific/repair-engine`, the unit's `ExecStartPre=-`, installed at provision/install time rather
than on hot wake) puts it back before each start if an older updater left it out
(`edge/src/cloud/install-script.ts`).

A longer wake reads as updating: the engine says so (`POST /runner/wake-stage`), `CloudSession.stage`
is `updating` while it lasts (a stage nobody clears stops showing after 10 minutes), the desktop's
waiting word follows it, and the answer's setup steps include "Updated Pacific to X".

### Waking

What a wake is made of, in order, and who owns each part. The target is a send to a running
agent in under 5 s; today's floor is below.

| Stage | Owner | What keeps it short |
| --- | --- | --- |
| Send → nudge → `autoWake` → workflow | us | sender polls its durable job every 100 ms; the rest is a Worker and a DO |
| Resume accepted, machine `ready` | Boat | "a few seconds"; every resume lands on a new machine and is a reboot (no memory, no processes) |
| Engine started | us | `pacific-cloud-boot.service` (active through the snapshot, so it starts on any resume) races the exec; the unit no longer waits on `network-online.target` |
| Binary loads | Boat's lazy disk | `~/.pacific/app` isn't in the base image, so it downloads on every resume; Boat's playbook (`~/.ascii/playbook.json`) fetches what we opened first, first; everything else on the disk downloads at the same time, so old engine versions are removed ("Engine updates on Cloud") |
| First token, room joined | us | connect timeout 3 s and 250 ms retries (a restored machine often loses its first connection) |
| Release check | us | one small request beside the rest of the boot; a newer release is installed first ("Engine updates on Cloud") |
| Command → agent running | us | grants and git identity primed at boot; for 2 minutes after boot no agent CLI check (its install would hold the run) |

`STOP_ENGINE_COMMAND` runs `sudo systemctl stop ${CLOUD_UNIT_NAME}` (without unit rewrites or
`repair-engine` injection on hot sleep).

**Measuring.** Every wake writes a `wake_timing` ledger entry (detail: JSON, `WakeTiming` in
`wake.ts`) and a `cloud.wake_timing` log line: when the machine is up, and again once the engine
reports its side (`POST /runner/wake-timing`, once per wake, at the run's first output).
`GET /admin/cloud/wakes?orgId&userId` (`ADMIN_TOKEN`) lists one user's. `at` is each stage in ms
after the wake was requested (`sent` is negative and on the sender's clock); `spans` has the
totals; `asleepMs` says whether a longer idle window would have caught it. A wake with no `sent`
had no send behind it (an explicit wake, or a dark machine brought back to recover its turn); a
refresh writes no timeline. `updateResult` says how its look for a release ended (`current`, `updated`,
`wentBack`, `installFailed`...), `version` which version answered, and `spans.updateStartedToReleased`
what an update added.

### Portability

Boat is one implementation of a provider-neutral `SandboxProvider` interface
(`edge/src/cloud/sandbox-provider.ts`): create (idempotent, with per-sandbox env), get
(normalized state), stop, resume, delete, extend TTL, exec, usage, list, saved snapshots, fork, host
a port. Only
`edge/src/cloud/providers/boat.ts` knows Boat's API; `SANDBOX_PROVIDER` selects the
implementation. Everything above it (workflows, the CloudAccount DO, metering) and everything
inside the sandbox (a POSIX install script, a systemd unit, a `pacific headless` runner configured
purely by `PACIFIC_*` env) is provider-neutral. Sandbox references are stored as
`{provider, sandboxId}`, so a user can hold sandboxes on two providers during a migration and
billing stays exact.

Optional for a provider: `failure` on a refusal a retry can't fix, and `SandboxInfo.{stoppedAt,
hydrated}`. A provider must guarantee: a stopped machine that resumes with its memory for a while
(`warmResumeWindowMs`), saved snapshots, forks, hosted preview ports, idempotent create, a disk that persists across stop/resume,
enabled systemd units restarting on resume, per-sandbox env visible to exec, and usage readable
until deletion. Moving users needs no migration step: new sessions start on the new provider,
existing ones keep theirs until deleted; transcripts live in sync rooms and repositories on
GitHub, so only unpushed work in an old session's machine is tied to the old provider.

### Metering

Cloud machine time is billed to Pacific by Boat and will be charged on to users, so every
second is attributed to a user and reconciled against Boat's own meter rather than estimated
from our lifecycle events.

- **Authoritative numbers** come from Boat's `GET /sandboxes/{id}/usage?since&until`
  (billable seconds with the machine-type multiplier applied, stopped time excluded, period
  boundaries split pro rata).
- The CloudAccount DO keeps the user's **sandbox history** (one sandbox per session, each
  tagged with its thread), an append-only **lifecycle ledger** (create / ready / wake / sleep / stop /
  delete / TTL extensions / errors — the audit trail that explains a bill), and **monthly
  usage rows** per sandbox.
- Rows are reconciled hourly while anything is unclosed and on every lifecycle transition.
  After a UTC month ends, one last reconciliation bounded at the month end marks the row
  `closed`; closed rows never change. Explicit deletion captures final usage *before* the
  sandbox is deleted. Reconciliation failures never block lifecycle actions.
- A `CloudIndex` DO lists every Cloud user so an hourly cron can reconcile all of them, and a
  daily scan of Boat's sandbox list reports **orphans** (sandboxes no user owns, usually a
  crashed provision) — those are Pacific's cost, not a user's.
- Rows are per **UTC day** and sandbox (a month is the sum of its days), so users see credits
  per day: Settings → Cloud → Usage, a range (last 7/30/90 days, this or last month) and a bar
  per day (`GET /cloud/{orgId}/usage?from&to`). Operators bill from
  `GET /admin/cloud/usage?month=YYYY-MM[&format=csv]` (`ADMIN_TOKEN`), and each closed month
  is written to R2 at `usage/{YYYY-MM}.json`.
- **Credits.** One credit is one minute of a small machine: 30 of Boat's billable seconds
  (which already carry the machine-size multiplier, so a minute costs 2 credits on a standard
  machine, 4 on large and about 11 on xlarge). Balances are worked out from the raw seconds, so
  the rate goes by the UTC day the usage fell on: days before `CLOUD_CREDIT_RATE_FROM` stay at 60
  seconds a credit, and from that day on it's `CLOUD_CREDIT_SECONDS`. Without a real day in
  `CLOUD_CREDIT_RATE_FROM`, every day stays at 60. Set it to a whole UTC day after the deploy, and
  don't move it once that day has come: that would re-price the days in between.
  The balance is credits granted (a one-time `CLOUD_STARTING_CREDITS` on first enable; operator
  grants via `POST /admin/cloud/credits {orgId, userId, credits, reason}`) minus credits used,
  less awake machines' time since their meters were last read. At zero or below, new sessions
  and wakes are refused (`402 no_credits`), the composer holds Cloud sends, and the account's
  reconcile — every 5 minutes while a machine is awake (awake machines only; everything
  hourly) — puts awake machines to sleep. `CloudStatus.credits` carries the balance.

## Credential vault — `pacific-vault` Worker

A separate Worker (`edge/vault/`), with no routes, no `workers_dev`, and a minimal
dependency list (none at runtime; WebCrypto only). The only way in is the `VAULT` service
binding from the main Worker, which passes the **verified** identity. It has its own deploy job and CODEOWNERS entry.

### Durable Objects

- **VaultDevices** `dev1/{userId}` — enrolled device keys `{deviceId, kind: laptop|cloud,
  publicKey, enrolledAt, revokedAt?}`, an append-only audit log, and the per-user disable flag.
- **VaultAccount** `acct1/{userId}/{provider}` — the provider's accounts (up to 20 encrypted
  credentials, one row per slot), each with its `authorizedDevices`, `generation`, `status`
  (`connected` · `needs_reconnect`) and refresh bookkeeping, and which one is **active**.
  **Single-threaded per id, and refreshes are single-flighted per slot, so at most one refresh
  is ever in flight per account.** That is the property that fixes refresh-token races.

### Multiple accounts

A provider holds several accounts. Agent logins and API keys work this way (GitHub's are all in
use at once: see "GitHub"): grants always come from the active one, and every Cloud
machine uses it from its next turn (the engine re-checks a cached grant older than 30 s before
a run). Uploading the same login again replaces its own account instead of adding one —
identity is never secret material: Claude's profile `email|organization` (sent beside the
blob), Codex's `id_token` email + `account_id`, an API key's key id (a hash), GitHub's login. A
new upload becomes active. Forgetting the active account leaves none active (grants answer
`no {provider} account is active`); the generation counter is per provider, so AADs stay
unique across accounts. The daily canary refreshes every account.

Settings → Providers shows Cloud's Claude Code and Codex cards like any device's: each card's
accounts are its subscription logins plus its API keys (`anthropic-key` / `openai-key`), one of
them active. The engine answers account calls aimed at `targetDeviceId: "cloud"` from the vault
(`cloud_accounts`); activating a key clears the active subscription login, since machines
prefer a subscription. Usage meters come from the vault, which alone holds the tokens: it calls
the provider's usage endpoint (Claude `api.anthropic.com/api/oauth/usage`, Codex
`chatgpt.com/backend-api/wham/usage`) and returns the body for the engine to parse; a 401/403
there never marks the account.

### Encryption

Records are AES-256-GCM encrypted under a KEK held as a secret on the vault Worker
(`VAULT_KEK`, 32 random bytes). Worker secrets are stored apart from Durable Object storage, so
a leaked storage dump alone decrypts nothing; a compromise of the Cloudflare account itself
could reach both (the trade-off for not running a separate key service). AAD =
`{userId}|{provider}|{generation}` binds a ciphertext to its slot and generation.

Envelopes carry the id of the key that sealed them (`v2.{kid}.{iv}.{ct}`, `kid` = a SHA-256
prefix of the key). Rotation: set a new `VAULT_KEK` and move the old one to
`VAULT_KEK_PREVIOUS`; records sealed under the previous key are re-sealed under the new one the
next time they are opened. Removing `VAULT_KEK_PREVIOUS` makes any record not yet migrated
unreadable (that user reconnects), which doubles as the emergency response to a leaked key.
The key source is pluggable (`KekProvider`), so an external key manager can replace the
secret later without touching records' format.

### Providers

| Provider id | Material | Refresh |
| --- | --- | --- |
| `codex` | ChatGPT OAuth token set from `codex login` (`id_token`, `access_token`, `refresh_token`, `account_id`) | `POST https://auth.openai.com/oauth/token` (`grant_type=refresh_token`, Codex public client id) |
| `claude` | Claude Code credential blob from a sign-in through Claude's own OAuth flow (`claudeAiOauth`), or a long-lived `claude setup-token` token | `POST https://platform.claude.com/v1/oauth/token` (`grant_type=refresh_token`, Claude Code client id); setup tokens never refresh |
| `github` | GitHub App user token + refresh token (never granted; see "GitHub") | `POST https://github.com/login/oauth/access_token` with `GITHUB_APP_CLIENT_ID/SECRET` (vault secrets) |
| `grok` | The xAI OIDC token set `grok login --device-auth` writes to `auth.json` (`{grokAuth: entry, scope: "{issuer}::{client_id}"}`) | `POST {oidc_issuer}/oauth2/token` (form, `grant_type=refresh_token`, the entry's own `oidc_client_id`); the issuer must be an `https` `x.ai` host |
| `xai-oauth` | Hermes' `providers["xai-oauth"]` record (`{xaiOauth}`: an xAI OAuth token set with Hermes' API scopes) | `POST {token_endpoint}` (default `https://auth.x.ai/oauth2/token`, an `x.ai` host only; Hermes' public client); kept ≥ 2 h (or half its life) from expiry, since Hermes refreshes an hour ahead itself |
| `nous` | Hermes' `providers.nous` record (`{nousAuth}`) | `POST {portal}/api/oauth/token` (form `grant_type=refresh_token`, `client_id=hermes-cli`; refresh token in the `x-nous-refresh-token` header); portal an `https` `nousresearch.com` host. Single-use refresh tokens: reuse revokes the session |
| `antigravity` | Antigravity's `acp_token.json` (`{antigravityToken}`: `client_id`, `client_secret`, `refresh_token`, `scopes`, `project_id`; no access token) | `POST https://oauth2.googleapis.com/token`; Google refresh tokens don't rotate; refreshed once < 50 min remain |
| `muse` | Muse's whole `auth.json` (`{museAuth}`), its `providers.meta` login | none: Muse mints its model keys from the access token, which lasts until `expires_at`; then `needs_reconnect` |
| `copilot` | `{copilotToken, login}`: the GitHub token of Copilot's editor app (device flow), which agents exchange for Copilot sessions themselves | none (does not expire; revoked on GitHub) |
| `devin` | `{devinCredentials}`: Devin's `credentials.toml` as a table (`windsurf_api_key` and its server urls), written by Devin's own browser sign-in | none (long-lived) |
| `cursor-key` | `{key, expiresAt?}`: a Cursor user API key, minted by Cursor's browser sign-in (named, expiring) or pasted | none; an expiring one turns `needs_reconnect` at its expiry |
| `anthropic-key`, `openai-key`, `openrouter-key`, `gemini-key`, `xai-key`, `deepseek-key`, `ai-gateway-key`, `meta-key` | `{key}`: the user's own API key for that vendor | none (static) |

Every sign-in an agent offers on a computer, it offers on Cloud (`cloud_login_options` =
`login_options`). Logins and keys are per account, not per agent: one ChatGPT sign-in runs
Codex, Pi, OpenCode and Hermes on Cloud; one Claude sign-in runs Claude Code and Pi; one Copilot
sign-in runs Pi and OpenCode; one OpenRouter key serves every agent that reaches OpenRouter.
Which agent runs on which credential is one table, `pacific_proto::providers::cloud_credentials`:

| Agent | Cloud credentials (preference order within a group) | How the machine hands them over |
| --- | --- | --- |
| Claude Code | `claude`, else `anthropic-key` | credential file (empty refresh token), else `ANTHROPIC_API_KEY` |
| Codex | `codex`, else `openai-key` | managed `CODEX_HOME/auth.json` |
| Cursor | `cursor-key` | `CURSOR_API_KEY` |
| Devin | `devin` | `$XDG_DATA_HOME/devin/credentials.toml` (0600) |
| Grok | `grok`, else `xai-key` | `~/.grok/auth.json` entry (empty refresh token, rewritten ahead of expiry), else `XAI_API_KEY` |
| Pi | `codex`, `claude`, `copilot`, every vendor key | `auth.json` `openai-codex` / `anthropic` entries (empty refresh token, under Pi's lock); `COPILOT_GITHUB_TOKEN`; vendor env vars |
| OpenCode | `codex`, `copilot`, vendor keys | the logins through OpenCode's own credential API (`/api/credential`) when its server starts; keys as env vars |
| Hermes | `codex`, `nous`, `xai-oauth`, vendor keys | `$HERMES_HOME/auth.json` `providers.*` records (empty refresh token, fresh `last_refresh`, under `auth.lock`); keys as env vars |
| fx | `ai-gateway-key`, `openai-key`, `anthropic-key` | `AI_GATEWAY_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` |
| Antigravity | `antigravity`, else `gemini-key` | `acp_token.json` (access token, empty refresh token; a runtime is replaced before its token runs out), else `GEMINI_API_KEY`; `settings.json` `auth.type` to match |
| Muse Code | `muse`, else `meta-key` | its `auth.json` (refresh tokens emptied), else `META_API_KEY` |

Saving a key in Cloud's "API keys" list never signs a login out (a login is shared by several
agents); within one card's group a machine runs the login first, and activating the key on that
card is how to prefer it.

**Claude subscriptions.** Anthropic's published Claude Code terms restrict third parties from
storing or intermediating Claude.ai credentials "unless we've mutually agreed otherwise".
Pacific holds Claude logins in the vault under its arrangement with Anthropic for running
Claude Code on users' Cloud devices (confirmed by Wing, 2026-10-01; keep the written
confirmation on file next to this doc). Claude grants are delivered only to the user's own
Cloud machines: to the unmodified Claude Code CLI, and — by Wing's decision of 2026-11-18 — to
Pi's Claude provider, which signs in with the same Claude client; sign-in always completes
through Claude's own OAuth flow. Alternatives that need no
vault: the CLI's own `claude auth login` inside the Cloud device, or the user's own Anthropic
API key (`anthropic-key`).

### Sign-in stays on the device

- **Codex**: the laptop runs `codex login` into a throwaway `CODEX_HOME` (the existing account
  flow), reads `auth.json`, uploads it, and deletes the temp home. The laptop's own login is
  untouched, so there is exactly one refresher (the vault) for the uploaded grant.
- **Claude**: the laptop runs the existing Claude sign-in (Claude's own OAuth flow) in a
  capture-only mode that never activates the result locally, and uploads the credential blob.
  Again one refresher.
- **GitHub**: device flow. The laptop asks the edge to start it; the user approves on
  github.com; the *vault* polls GitHub and stores the result, so the token never transits a
  device. Separately, the user installs the App on the accounts / repositories Cloud may reach
  (`githubInstallUrl` in the vault status → `github.com/apps/{slug}/installations/new`).
- **Grok**: `grok login --device-auth` into a throwaway `GROK_HOME`; its `auth.json` entry is
  uploaded and the home shredded.
- **Cursor**: Cursor's own browser sign-in (the SDK's PKCE flow) mints a named user API key into
  a throwaway store; the key and its expiry are uploaded.
- **Devin**: Devin's own browser sign-in (ACP `authenticate`) into a throwaway
  `XDG_DATA_HOME`; its `credentials.toml` is uploaded.
- **GitHub Copilot** (Pi): GitHub's device flow with Copilot's editor app, run by the laptop's
  engine; the token is uploaded with its login.
- **ChatGPT for Pi, OpenCode and Hermes**: the Codex capture above (one `codex` login); Claude
  for Pi: the Claude capture (one `claude` login); Copilot for OpenCode: the Copilot capture.
- **Hermes' Nous Portal and xAI**: `hermes auth add <provider>` (device code) into a throwaway
  `HERMES_HOME`; its `providers.<id>` record is uploaded.
- **Antigravity**: its ACP `authenticate` into a throwaway `GEMINI_HOME` with file storage
  forced (`AGY_ACP_FORCE_FILE_STORAGE=1`); `acp_token.json` is uploaded.
- **Muse**: its own sign-in into a throwaway config root, file-backed; `auth.json` is uploaded.
- **API keys**: pasted on the laptop, uploaded once.

The vault only refreshes. It owns each refresh token from upload on.

### Grants

`POST /vault/{orgId}/grant {provider, deviceId, ts, sig}` (sig by the device key, same scheme
as runner tokens with prefix `pacific-vault-grant`) → `{provider, accessToken, expiresAt,
accountId?, generation}`. A grant requires: the device is enrolled and not revoked, the device
is in the credential's `authorizedDevices`, the user is not disabled, and the global kill switch
(`VAULT_DISABLED=1`) is off. Grants are the provider's own access token, refreshed by the vault
when within 10 minutes of expiry (Codex: when `last_refresh` is older than 7 days or the JWT has
<1 h left). The consumer caches a grant until expiry (offline fallback) and never sees a
refresh token.

An agent that runs on several credentials (Pi) asks for them in one round trip: `POST
/vault/{orgId}/grants {providers, deviceId, ts, sig}` signs `pacific-vault-grant\n{userId}\n
{deviceId}\n{providers joined by ","}\n{ts}` (the providers sorted and distinct; `github` is
never batched, it needs its repository) and answers `{grants, missing: [{provider, error,
message}]}`. One signature spends one `ts`. A machine whose edge predates the route (404) asks
one provider at a time.

Failure semantics: a refresh that returns `invalid_grant` marks the account `needs_reconnect`
and stops issuing grants. An ambiguous failure (timeout/5xx) keeps the current generation and
retries on the next grant; the DO persists a new generation before returning it.

### GitHub

The standard GitHub App model: sessions act as the App, never as the user.

- Each **user token** (device flow) stays in the vault. It lists the user's repositories for
  the device menu's Cloud row and proves which App installations the user can reach.
- A `github` grant names the session repository (`repo: "owner/name"`, required). The vault
  lists `/user/installations` with the user token, picks the installation on `owner` (not
  suspended), reads the repository with the user token, and narrows it with
  `POST /applications/{client_id}/token/scoped` (Basic auth, the App's client id and secret): the
  user's token for that one repository, read-only when the login can't push. It lasts as long as
  the token it came from (eight hours at most). Narrowed tokens are cached sealed per repository
  and access level and reused while more than 15 minutes remain; both checks run on every grant,
  so a user who loses access stops getting tokens at once.
- Because installations are found through the user's own token, a caller can never name an
  installation it doesn't belong to (the GitHub-documented check; an `installation_id` from a
  setup redirect is never trusted).
- No installation on `owner` → `not_found` with a `github_app_not_installed:` message carrying
  the install link, aimed at `owner` when GitHub names its id. A 401 on the lookup →
  `needs_reconnect`. A 401/403 on narrowing is our App's credentials, never the user's:
  `unavailable`, the connection stays connected.
- Commits are the session's login's (its name and GitHub noreply address, in the run's
  environment), and so are the pushes and pull requests, with the App shown beside them. Each
  commit names Pacific as co-author and links back to its thread: `Pacific-Session:
  https://…/open/chat/{id}?workspace=…`, a page (`edge/src/open-thread.ts`) that opens the thread in
  the app for whoever owns it. The daily canary also checks the App credentials (`GET /app`).

#### Several logins

A user connects up to 10 GitHub logins, each through its own device flow (a work and a personal
one, say). They are all in use at once; connecting never removes one. The same login again
replaces itself (`alreadyConnected` in the poll: GitHub approves as whoever the browser is signed
in as, so the app says to switch accounts there).

**Logins and installations are separate records.** A login is a person's identity: who a session
acts for, who authors its commits, what they may reach. An installation of the App is repository
access, and belongs to no login. The github `VaultAccount` keeps `accounts` (logins),
`github_installations`, and `github_login_installations` (which login reaches which), and each
session's `github_sessions` row records both its login and its installation. Reply shapes keep
them apart too: a repository names its `installationId` and the logins that reach it (`account`,
`accounts`), and `GET github/repos` lists `installations` with `reachedBy`. Nothing requires an
installation to be reached through one person, which is what leaves room for an organization to
hold them later. (Nothing shares them yet: all of this is per user.)

Rules:

- **Repositories** merge across logins, deduplicated by name; each names the login a new session
  would use. One login failing leaves the others' repositories and appears in `unavailable`
  (`needs_reconnect` or `upstream`); the listing fails only when no login answered.
- **A new session** takes the first login that can push, else the first that can read, in this
  order: the active one (the most recently connected, unless the user picked another with
  `POST accounts/github/active`), then the others, most recently connected first. A login that
  can push always beats one that can only read. A read-only pick isn't kept while another login
  couldn't answer, since that one might push.
- **A session keeps its login and installation** from its first grant, whatever is connected or
  chosen later. The vault holds this per device and repository. A delegate
  (`create_child_session`) takes its parent's: the main Worker names the parent's device
  (`inheritFrom`, runners only, never from a request's body) at its first grant.
- **A dead login** (`needs_reconnect`) refuses its sessions' grants by name
  (`github_account_needs_reconnect:`). They never move to another login that reaches the
  repository, since that would change who authors the commits. Refreshes are single-flighted per
  login, so one login's rotation can't touch another's.
- **Disconnecting one** (`DELETE accounts/github/{slot}`) deletes its token and revokes its
  tokens with GitHub at once: its user token (`DELETE /applications/{client_id}/token`, with the
  App's client id and secret) and every narrowed token made for its sessions
  (the same way), so a token already on a machine stops
  working mid-turn. Narrowed tokens are recorded with the login they came from
  (`github_tokens`, kept until they expire) and never shared between logins, so this never
  touches another login's sessions. The disconnect succeeds whether or not GitHub answers: what
  it didn't revoke waits in `github_revocations` and is retried on the object's alarm (1, 2,
  4… minutes, at most an hour apart) until GitHub answers, or until the token would have expired
  anyway. A token GitHub no longer knows counts as revoked. One minted while its login was being
  disconnected is revoked and never handed out. The sessions stay on the login: the next grant
  refuses with `github_account_disconnected:` and how to reconnect, and the engine ends the run
  there saying so, removing the git credentials. The same login connected again resumes them, as
  sessions hold its identity rather than its row. New sessions use whichever logins are left.
  `DELETE credentials/github` still wipes every login, revoking all of theirs.
- **A session's login that lost the repository** refuses with `github_account_no_access:`, again
  without moving.
- **Installing the App**: `githubInstallUrl` is GitHub's chooser for the browser's account; a
  repository whose owner has no installation links straight to that owner
  (`/installations/new/permissions?suggested_target_id=`). `installations[].manageUrl` is where an
  installation's repositories are chosen.

A login stored before identities existed takes one from its name when the object starts, and rows
that doubled up that way merge, keeping the newest. A login GitHub wouldn't name at connect time
learns its name at first use, its sessions with it. Old clients read the same shapes with fields
added, and an old engine's "Disconnect" still means all of GitHub.

### Admin

| Route (WorkOS bearer only) | Effect |
| --- | --- |
| `GET /vault/{orgId}` | Providers `{provider, status, authorizedDevices, updatedAt, account?}` + devices |
| `PUT /vault/{orgId}/credentials/{provider}` | Upload `{material, authorizedDevices}` |
| `PATCH /vault/{orgId}/credentials/{provider}` | Change `authorizedDevices` |
| `DELETE /vault/{orgId}/credentials/{provider}` | Disconnect (wipe every account) |
| `GET /vault/{orgId}/accounts/{provider}` | `{accounts}`: slot, status, active, kind, identity fields, devices |
| `POST /vault/{orgId}/accounts/{provider}/active` | `{slot \| null}` → pick the active account (null: none) |
| `DELETE /vault/{orgId}/accounts/{provider}/{slot}` | Forget one account |
| `GET /vault/{orgId}/accounts/{provider}/{slot}/usage` | `{body, fetchedAt}`: the provider's usage reply |
| `POST /vault/{orgId}/devices/enroll` | Enroll the caller's device key (laptops) |
| `POST /vault/{orgId}/devices/{deviceId}/revoke` | Per-device revoke |
| `POST /vault/{orgId}/github/device` | Start GitHub device flow → `{userCode, verificationUri, interval, flowId}` |
| `POST /vault/{orgId}/github/device/{flowId}` | Poll; on success the vault stores the token (`alreadyConnected` when that login was connected) |
| `GET /vault/{orgId}/github/repos?q=` | `{repos, installations, unavailable?}`: every login's repositories, merged |
| `GET /vault/{orgId}/github/branches?repo=` | Branch names, through the first login that sees the repository |

Kill switches: per device (revoke), per user (`POST /vault/{orgId}/disable`), and global
(`VAULT_DISABLED` var; or drop a leaked key via rotation).

### Daily canary

A cron trigger (`0 6 * * *`) refreshes one canary credential per refreshable provider (codex,
claude, github — the connections of the dedicated Pacific account named by `CANARY_USER_ID`) and
checks the GitHub App's own credentials, records `{provider, ok, status, at}` in a `canary` table and logs a
structured `vault.canary` line (Workers observability alert on `ok=false`). A provider whose
refresh contract changes is caught within a day, before users' grants start failing.

## Engine changes

- **Runner mode** (`PACIFIC_RUNNER_ENROLL` or an existing `{data_dir}/runner.json`): `Auth`
  gains a runner token source (enroll once, then signed `/runner/token`); scope is `Synced`
  for the runner's `{orgId, userId}`. Platform comes from `PACIFIC_DEVICE_PLATFORM` (`cloud`).
  The runner posts heartbeats and registers the built-in agents only (`CLOUD_HARNESSES`): no
  agent from the ACP registry.
- **Session machines** (`PACIFIC_CLOUD_*`, persisted to `cloud-session.json`): the device row
  carries `cloud-session`; at boot the engine clones the project into `PACIFIC_CLOUD_PATH` (with
  the GitHub grant's credential store; retried with backoff) and checks out
  `pacific/cloud-{12 alphanumerics of the thread id}` — one branch per session, so neighbours on one
  repository never push the same branch. A run dispatched meanwhile starts its harness only
  once the checkout is ready. A wake or restart keeps the existing checkout. A Cloud machine
  writes no viewport rows (sidebar pins) and no legacy diff sidecar. Every boot also schedules
  a reconcile of the threads it hosts (`DocHost::enqueue_wakeup("*")`): a machine stopped without
  warning (provider auto-stop, crash) after accepting a send still finds the message in its
  thread's room.
- **Setup steps, live**: the boot's steps ("Started a machine" / "Woke the machine", "Cloning
  owner/repo" → "Cloned owner/repo", "Checking out pacific/cloud-…") open the first answer after
  it as tool chips (`ToolCall::Unknown` tagged `cloudSetup`; the start/wake chip says how long
  the message waited), each spinning until its step finishes, grouped as "Set up the Cloud
  machine" / "Woke the Cloud machine". Before the machine can write anything, the sender shows
  the first chip itself ("Starting a Cloud machine" / "Waking the Cloud machine", an optimistic
  echo); the machine's entry (`{messageId}.cloud-setup`, chip `{messageId}.cloud-machine`)
  replaces it in place. The send is not "Not delivered" while the session is provisioning,
  starting or asleep.
- **No keychain on Cloud**: a Cloud device never calls macOS `security` (Providers-page
  account code), and git's helper list for github.com starts with an empty entry, so no system
  helper (Apple git's `osxkeychain`, libsecret) also stores the App token.
- **No login, no run**: a Cloud run of Codex or Claude Code with no credential at all (no
  vault grant, no API key, no login of the sandbox's own) fails at once with where to sign in,
  instead of the CLI retrying unauthenticated.
- **Credential broker** (runner only): before a harness spawn, the host resolves credentials:
  Codex from a vault grant (managed `CODEX_HOME` with the access token, empty refresh token;
  re-granted before expiry), Claude from a vault grant (Claude Code's credential file with the
  access token and an empty refresh token, rewritten before expiry), else the native sandbox
  login, else `anthropic-key`. Every other agent runs on what `cloud_credentials` lists for it
  (see "Providers"): its grants are drawn in one batched call, keys become its environment
  variables, and its logins go where the agent reads them (Grok's `auth.json` entry, Devin's
  `credentials.toml`, Pi's `openai-codex` / `anthropic` entries, Hermes' `providers.*` records
  under its `auth.lock`, Antigravity's `acp_token.json` and `settings.json` auth type, Muse's
  `auth.json`, OpenCode's `/api/credential` through its harness), always with an empty refresh
  token and rewritten ahead of expiry. A login the sandbox made itself (a real refresh
  token) is left alone. The first run of an agent whose CLI the machine lacks installs it (once;
  a failed install is retried after ten minutes). GitHub grants (the login's token narrowed to the session
  repository, requested with `repo`) are kept fresh in a git credential store file (`{data_dir}/cloud/git-credentials`, 0600,
  wired as git's `credential.https://github.com.helper`) and `gh`'s `hosts.yml`, so `git`
  keeps working in sessions that outlive the spawn-time `GH_TOKEN`. Secrets ride a
  `#[serde(skip)]` field on `RunRequest`, so they are never persisted in the session doc, the
  journal or logs. On platform `cloud` only the built-in agents are registered: nothing else
  is probed, update-checked or installable (some providers' images install a harness the first
  time its binary is invoked).
- **Projects' GitHub repositories**: SpacesSync stamps `githubRepo` (the `origin` remote's
  `owner/name`) on the spaces this device owns, with `gitDetected`. `ListGithubRepos` lists the
  repositories Cloud reaches through the edge (the vault calls GitHub with the user token:
  installed repositories only; a session machine lists its narrowed token's
  repository); the UI keeps that list and offers Cloud for a project whose `githubRepo` is in
  it. `CloneRepo` on a session machine is credentialed and idempotent for an existing clone of
  the same remote.
- **Threads run on Cloud**: `createChat {cloud: true}` asks the edge for a session (`POST
  /cloud/{org}/sessions {chatId, spaceId, repo {fullName, cloneUrl, defaultBranch}, branch?}`,
  idempotent per thread; `branch` = the base branch picked in the composer, else the repository's
  default) and writes the thread with the returned session device as host and its checkout as
  cwd (the reply carries both). It refuses a project without a GitHub origin or whose
  repository Cloud doesn't reach. The edge claims the session device's room for the user when it
  mints the device, so the first send's nudge queues while the machine boots instead of
  404ing. `ListCloudBranches {repo, defaultBranch?}` lists the branches a session can start from
  (GitHub's, default first; `GET /vault/{org}/github/branches?repo=`). A side thread
  (`parentChatId`) of a Cloud session gets a dedicated machine unless explicitly targeted locally. `ListHarnesses` / `ListModels` aimed at any Cloud
  device are answered by the asking engine (every built-in agent; models from the edge's list
  where it has one, else the asking device's own catalog), and anything else aimed at the
  logical device fails fast — it has no engine. The edge's list is Claude Code's and Codex's
  kept by hand, and every other agent's as a Cloud machine last discovered it: after a run
  prepares its credentials, the machine hands the agent's credential variables to its model
  discovery (`pacific_harness::catalog_env`, part of the catalog's cache key), discovers, and
  sends the catalog with the run's credential fingerprint (`POST /runner/models`; once per
  agent and fingerprint per 10 minutes, at once for a new fingerprint). The account keeps the
  last one per agent, so pickers list it while every machine sleeps.
- **Laptop side**: `CloudStatus` / `CloudEnable` / `CloudDelete` / `CloudUsage`,
  `CloudSessions` / `CloudSessionWake` / `CloudSessionSleep` / `CloudSessionDelete`,
  `ListCloudBranches`, `VaultStatus`, `VaultConnectCodex` / `VaultConnectClaude`, `VaultPutApiKey`,
  `VaultAuthorize`, `VaultDisconnect`, `VaultRevokeDevice`, `GithubConnectStart` /
  `GithubConnectPoll` — RPCs that call the edge with the user's bearer and are never routed by
  `targetDeviceId`. The two sign-ins reply `AgentLoginStart` immediately and are driven with
  the existing `PollAgentLogin` / `CompleteAgentLogin` / `CancelAgentLogin`. The account calls
  (`ListAgentAccounts`, `ActivateAgentAccount`, `ForgetAgentAccount`, `StartAgentLogin` and the
  login trio) aimed at `targetDeviceId: "cloud"` are answered from the vault the same way.

## HTTP contract (main Worker)

JSON bodies; errors are `{error: <code>, message}` with the HTTP status. `{orgId}` must equal
the bearer's `org_id`.

| Route | Bearer | Body → reply |
| --- | --- | --- |
| `GET /cloud/{orgId}/models` | user | → `{models: {harness: Model[]}}`: Claude Code's and Codex's kept by hand, every other agent's as a machine last published it |
| `GET /cloud/{orgId}` | user | → `CloudStatus` (account), with `machines: [{id, name, vcpu, memoryGB, diskGiB, creditMultiplier}]` and `machine` (the default) |
| `POST /cloud/{orgId}/enable` | user | `{}` → `CloudStatus` (instant; mints the logical device id) |
| `DELETE /cloud/{orgId}` | user | → `CloudStatus` (`deleting` → `off`; deletes every session sandbox after capturing usage) |
| `GET /cloud/{orgId}/sessions` | user | → `{sessions: CloudSession[]}`, each with `machine`, and when known `disk: {usedGiB, capacityGiB, level}`, `wakeBlocked: {reason, neededGiB}`, `expiresAt` (Unix ms) |
| `POST /cloud/{orgId}/sessions` | user | `{chatId, spaceId, repo {fullName, cloneUrl, defaultBranch}, branch?, reach?}` or `{chatId, projectless: true, reach?}` → `CloudSession` |
| `POST /cloud/{orgId}/sessions` | user or hosting runner | `{chatId, coordinatorId, config?}` or `{chatId, parentChatId, childKind?, config?, maxDepth?}` → `CloudSession`. See [Delegation](#delegation) for additional fields and ownership checks. |
| `PUT /cloud/{orgId}/machine` | user | `{machine}` → `CloudStatus` (the size new sessions start on) |
| `POST /cloud/{orgId}/sessions/{chatId}/wake` | user | `{machine?, wake?}` → `CloudSession`. `wake: false` only records the size for its next wake. `409`: `machine_too_small` {`machine`, `neededGiB`, `capacityGiB`}, `machine_awake`, `data_expired` |
| `POST /cloud/{orgId}/sessions/{chatId}/sleep` | user | → `CloudSession` |
| `POST /cloud/{orgId}/sessions/{chatId}/retry` | user | `{machine?}` → `CloudSession`: a failed lifecycle again; a fresh machine once `data_expired` |
| `DELETE /cloud/{orgId}/sessions/{chatId}` | user | → `CloudSession` (`deleting` → removed) |
| `GET /vault/{orgId}/github/repos?q=` | user | → `{repos: GithubRepo[]}` (the vault calls GitHub) |
| `POST /runner/enroll` | none | `{orgId, userId, deviceId, code, publicKey}` → `{ok: true}` |
| `POST /runner/token` | none | `{orgId, userId, deviceId, ts, sig}` → `{accessToken, expiresAt}` |
| `POST /runner/wake-timing` | runner | `{sent?, token?, firstOutput?, version?, updateResult?, …}` (`EngineTiming`, `wake.ts`) → `{ok: true}`: its side of the wake, counted once |
| `POST /runner/wake-stage` | runner | `{stage: "updating" \| null}` → `{ok: true}`: shown as `CloudSession.stage` |
| `POST /runner/models` | runner | `{harness, models, credential}` → `{ok: true}`: the agent's catalog as this machine discovered it (≤ 400 models, unparseable ones dropped; never `claude-code`/`codex`'s, which stay hand-kept) |
| `POST /runner/heartbeat` | runner | `{activeRuns, clients, backgroundRuns?, waitingRuns?, diskUsedBytes?, diskTotalBytes?}` → `{ok: true, diskCapacityGiB?}` (per session device) |
| `GET /vault/{orgId}` | user | → `VaultStatusView` |
| `PUT /vault/{orgId}/credentials/{provider}` | user | `PutCredentialRequest` → `VaultStatusView` |
| `PATCH /vault/{orgId}/credentials/{provider}` | user | `{authorizedDevices}` → `VaultStatusView` |
| `DELETE /vault/{orgId}/credentials/{provider}` | user | → `VaultStatusView` |
| `POST /vault/{orgId}/devices/enroll` | user | `EnrollDeviceRequest` → `VaultStatusView` |
| `POST /vault/{orgId}/devices/{deviceId}/revoke` | user | → `VaultStatusView` |
| `POST /vault/{orgId}/disable` | user | `{disabled}` → `VaultStatusView` |
| `POST /vault/{orgId}/grant` | user or runner | `GrantRequest` → `Grant` |
| `POST /vault/{orgId}/grants` | user or runner | `GrantManyRequest` `{providers, deviceId, ts, sig}` → `{grants, missing}` |
| `POST /vault/{orgId}/github/device` | user | `{authorizedDevices}` → `GithubDeviceStart` |
| `POST /vault/{orgId}/github/device/{flowId}` | user | → `GithubDevicePoll` |

Types are in `edge/vault/src/api.ts` (TypeScript) and `crates/proto/src/cloud.rs` (Rust).
Signatures are base64url (no padding) Ed25519 over UTF-8:

- runner token: `pacific-runner-token\n{orgId}\n{userId}\n{deviceId}\n{ts}`
- vault grant: `pacific-vault-grant\n{userId}\n{deviceId}\n{provider}\n{ts}` (a batch: the sorted
  providers joined by `,` in place of `{provider}`)

`PACIFIC_RUNNER_ENROLL` = `{orgId}.{userId}.{deviceId}.{code}` (`code` is 32 random bytes,
base64url). After enrollment the engine persists `{data_dir}/runner.json`
(`{orgId, userId, deviceId, edgeUrl}`) and `{data_dir}/runner-key` (PKCS#8 Ed25519, 0600);
`runner.json` wins over the env var from then on.

### Metering

| Route | Auth | Reply |
| --- | --- | --- |
| `GET /cloud/{orgId}/usage?from=YYYY-MM-DD&to=YYYY-MM-DD` | user (own usage only; runner refused); default the last 30 days, at most 366 | `CloudUsage`: `{from, to, days: [{day, credits}], credits, balance, available: true}` — every day of the range |
| `POST /admin/cloud/credits` | `Authorization: Bearer $ADMIN_TOKEN` | `{orgId, userId, credits, reason}` (negative corrects) → `{balance}` |
| `GET /admin/cloud/usage?month=YYYY-MM[&format=csv]` | `Authorization: Bearer $ADMIN_TOKEN` (header only; constant-time compare; the route is `404` when the secret is unset) | `{month, generatedAt, closed, totals: {seconds, dollars, users, orphans}, users: [{orgId, userId, deviceId, month, seconds, dollars, closed, errors, sandboxes}], orphans: [{provider, sandboxId, state, firstSeenAt, lastSeenAt}]}`; CSV: `kind,month,orgId,userId,deviceId,provider,sandboxId,sandboxType,seconds,dollars,running,reconciledAt,closed,note`, one line per (user, sandbox) and per orphan |

`seconds` are the provider's billable seconds (machine-size multiplier applied), `dollars` its
list price, `reconciledAt` Unix ms. A month is `closed` once it has ended (plus a one-hour
grace for the provider's meter) and every day of every sandbox that existed in it has a closed row; closed
figures never change and are the billable ones. Each closed month is also written once to R2
`BLOBS` at `usage/{YYYY-MM}.json` (same JSON as the admin export) by the hourly cron
(`17 * * * *`), which also pokes every user's reconcile and, at 00:17 UTC, scans each
provider for orphan sandboxes (logged as `{"event":"cloud.orphan", provider, sandboxId, state}`).

## Prerequisites before real users store tokens

1. **Localhost IPC (P1, local-process vector).** The engine's IPC port accepted any local
   process. It now requires a per-install bearer (`{data_dir}/ipc-token`, 0600, rotated on each
   engine start) on the WebSocket handshake. Viewports, the CLI and `pacific mcp` read it at
   dial time; the engine passes the file's path (`PACIFIC_IPC_TOKEN_FILE`, never the token —
   Claude gets MCP env on its argv) to the MCP servers it injects. See `docs/mcp.md`.
2. **Claude injected-token expiry probe.** The Cloud engine writes vault-granted Claude access
   tokens (never refresh tokens) into Claude Code's credential file and rewrites it before
   expiry. Confirm with `scripts/probe-claude-injected-token.sh` that a long-running Claude
   Code session picks up the rewritten file after its injected token expires (and the
   `CLAUDE_CODE_OAUTH_TOKEN` variant), before any real user's login is stored.
3. Vault infrastructure secrets set (`VAULT_KEK`, GitHub App), canary
   credentials stored, and the vault deploy job approved.

## Operations

| Secret / var | Where | Purpose |
| --- | --- | --- |
| `BOAT_API_KEY` | main Worker | Boat API. Scoped key with `sandbox.create`, `.read`, `.update`, `.stop`, `.resume`, `.delete` and `exec` |
| `SANDBOX_PROVIDER` | main Worker var | provider for new sandboxes (`boat`; `fake` for local dev) |
| `CLOUD_TTL_SECONDS` | main Worker var | unset on a paid plan (no auto-stop); `7200` on a Boat trial |
| `CLOUD_IDLE_MINUTES` | main Worker var | idle sleep threshold (default 5) |
| `RUNNER_JWT_PRIVATE_KEY` / `RUNNER_JWT_PUBLIC_KEY` | main Worker | ES256 runner tokens (JWK JSON; add a `kid` to rotate) |
| `ADMIN_TOKEN` | main Worker | operator usage export (`/admin/cloud/usage`); route 404s when unset |
| `VAULT_KEK` / `VAULT_KEK_PREVIOUS` | vault | record-encryption key (base64, 32 bytes) and the one being rotated out; keep an offline backup — secrets can't be read back |
| `GITHUB_APP_CLIENT_ID` / `GITHUB_APP_CLIENT_SECRET` | vault | GitHub App user tokens (device flow enabled on the app); the client id is also the App JWT's `iss` |
| `GITHUB_APP_PRIVATE_KEY` | vault | the App's private key (PEM as downloaded): signs App JWTs (the daily canary's check) |
| `GITHUB_APP_SLUG` | vault | `github.com/apps/{slug}` — the install link in Settings and the project picker |
| `CANARY_USER_ID` | vault | the dedicated account whose connections the daily canary refreshes |
| `VAULT_DISABLED` | vault | `1` = global kill switch |

Deploy order: the vault Worker before the main Worker (service binding); `deploy.yml` gates the
vault job on the `vault-production` GitHub environment (required reviewers), and the Cloudflare
API token also needs Workflows edit permission.

## Machines, snapshots and moving threads

### Parking and warm resumes

- **Park (`pacific quiesce`)**: On idle sleep the sleep workflow parks the engine instead of stopping
  it. The engine takes no new work, drops its edge connections, checkpoints its store, and marks
  itself parked (`is_parked()`). On a `warm` resume Boat gives the machine back with its memory, and
  `pacific wake` reconnects the same process. A sleep called off runs `pacific wake --abort-sleep`.
- **10-minute warm window (`warmUntil`)**: Stopping a Boat sandbox records `warmUntil` for 10
  minutes after stop. Waking while `now < warmUntil` (and without changing machine size) is
  classified as `wakeKind: "warm"` for instant resume; the UI surfaces `"Warm · instant resume"`
  and refreshes on a 60-second reactive tick.
- **Boat-native sandbox files** (`edge/src/cloud/install-script.ts`):
  - `~/.boat/pre-stop` (mode `0755`): runs `"$HOME/.pacific/app/current/pacific" quiesce --force-checkpoint || true`
    before Boat captures a snapshot or stops the VM (even when Boat stops a sandbox outside our
    sleep workflow).
  - `~/.boatignore` (mode `0644`): excludes rebuildable caches from Boat snapshots.
  - `~/.ascii/playbook.json` (mode `0644`): seeded once on install so Boat's lazy disk hydrates the
    Pacific binary and critical files first on cold resume.
- **Cold resumes**: Past the warm window, or onto another machine size, the machine comes back
  without its memory and the wake starts the engine from disk.

### Boat signed webhooks

`edge/src/cloud/webhooks.ts` verifies signed Boat lifecycle webhooks before dispatching to the
owning `CloudAccount`:

- Authenticates provider webhook signatures (timing-safe verification) and normalizes events into
  `SandboxWebhookEvent`.
- Transitions sessions accurately when Boat stops/archives/updates a sandbox out-of-band (e.g.
  `sandbox.archived` transitions the session to `sleeping`, records `warmUntil`, and writes a
  `"stopped by webhook (sandbox.archived)"` ledger entry), preventing stale `ready` state and
  keeping billing/metering accurate.

### `ProjectBakery` saved snapshots & secret isolation

Each user has a `ProjectBakery` Durable Object (`bakery1/{orgId}/{userId}`, tracked in
`CloudIndex` `bakery_accounts`, `edge/src/cloud/project-bakery.ts`) that caches pre-built base
snapshots keyed by `(repo, baseBranch)`:

- **Automatic baking**: Repositories with an executable `.agents/setup` script can have a base
  snapshot baked (`pproj-*`) storing `bakedSha`, `setupHash`, `baseTemplate`, `status`
  (`ready` / `building` / `failed`), `builtAt`, `lastUsedAt`, `lastError`, and `buildLogTail`.
  New sessions boot from the ready snapshot and pass `PACIFIC_CLOUD_SNAPSHOT_SHA` in session env.
- **Secret isolation (two-step `fetch-repo` + `run-setup`)**: Bake sandboxes run with
  `noEnv: true` and strict prewarm isolation — no user vault credentials or personal API keys are
  persisted into `ProjectBakery` snapshots. Baking splits repository fetch and setup execution into
  two isolated steps: `fetch-repo` uses a short-lived clone token that is shredded before exit, and
  `run-setup` executes untrusted `.agents/setup` with zero token in the script, environment, or
  process tree. Only repo dependencies and `.agents/setup` outputs are baked.
- **Management & UI**: `CloudSnapshotStatus` and `CloudRebuildSnapshot` RPCs power **Settings →
  Cloud → Project snapshots**, displaying status badges, commit SHA, build age, last error, and
  manual rebuild. `load_snapshots` failures surface a retryable error callout.

### Zero-config `.agents/setup` & `.agents/resume` hooks

`crates/engine/src/cloud_hooks.rs` discovers and runs executable repository hooks automatically
with zero extra config files:

- `.agents/setup`: runs on initial checkout / fresh environment provisioning (and during snapshot
  baking with `PACIFIC_CLOUD_PREWARM=1`, which is stripped on normal runs and resumes).
- `.agents/resume`: runs when resuming an existing workspace (including after wake or handoff).
- **Environment contract**: Hooks strictly receive `PACIFIC_CLOUD=1` (and `PACIFIC_CHAT_ID` when
  scoped to a thread). No `AMP_ORB` aliases are set.
- **Rerun & logs**: Users can rerun `.agents/setup` from the composer branch/Cloud menu
  (`CloudRunSetupAgain`), returning `{ ok, outcome, exitCode?, timedOut?, logPath?, durationMs? }`
  where `outcome` is `"succeeded" | "skipped" | "failed" | "backgrounded"`. Failures and timeouts
  surface an error toast with exit code/timeout and log path. Hook stdout/stderr logs are viewable
  in-app via `CloudReadHookLog { chatId, hook: "setup" | "resume" }` in a thread-scoped dialog
  that closes automatically when switching threads.

### 1-click bidirectional Cloud ↔ Local switching

Users can move an active thread between Cloud and any online local computer (`MoveChatHost`,
`edge/src/cloud/handoff.ts`) with a single click from the composer menu:

- **`hostEpoch` CAS**: Every thread tracks a monotonically increasing `hostEpoch` in its sync/doc
  metadata. Moves perform compare-and-swap on `hostEpoch` so concurrent moves or stale hosts cannot
  double-own a thread.
- **R2 handoff bundles**: Uncommitted working-tree changes, branch metadata, and unpushed commits
  are packaged into a handoff bundle stored in R2 (with oversized untracked files `> 5 MiB`
  reported in `skippedFiles` and surfaced in both a warning toast and the transcript move divider).
- **Dormant VMs**: Moving a thread off Cloud parks/sleeps the old Cloud VM instead of destroying it
  immediately, allowing fast rollback or later inspection while avoiding idle compute spend.
- **Native session continuity**:
  - **Tier B (all 11 harnesses)**: transcript, git branch, worktree, and handoff summary transfer
    seamlessly across Cloud and local machines.
  - **Tier A (Claude Code & Codex JSONL)**: native session JSONL logs are transferred when moving
    between hosts so `nativeSessionTransferred: true` preserves native CLI resume state.
- **UI**: The composer offers `"Continue on Cloud"` (when local) or `"Continue on {device}"` (using
  the local device's real name, or `"Continue on This device"` fallback) and appends `"(Stop turn
  & move)"` when a turn is active (`stopActiveTurn: true`). Transcript move dividers format branch,
  unpushed commits, modified files, and skipped files via the shared `ds/move_divider.luau` helper.

### Boat HTTPS previews

Cloud sandboxes expose dev servers over signed Boat HTTPS preview URLs
(`https://<id>-<port>.on.boat.dev?_token=...`):

- `crates/preview/src/catalog.rs` and `cloud_host.rs` validate (`https://`, length ≤ 1024) and
  preserve `publicUrl` across local catalog refreshes.
- `apps/zgx/src/previews.rs` validates (`https://`, no credentials/whitespace/control chars, no
  `localhost` or IP literals, subdomain under `.on.boat.dev`, length ≤ 1024) and exposes
  `public_url` on preview entries bridged from `WatchPreviews` to Luau, setting `url` to prefer
  `public_url` when valid and falling back to the local proxy URL `http://{hostname}:{proxy_port}`
  (or `http://localhost:{port}`).
- In-panel preview rows (including `pacific-v2`) and browser autocomplete suggestions
  (`browser_suggest.luau`) open `sv.url`, while displayed hosts, tooltips, and autocomplete
  fill/title/detail strings strip query tokens and fragments (`[?#].*`).

### Keep Awake (4h)

Users can temporarily suppress idle sleep for a Cloud session (`CloudKeepAwake { chatId, hours }`,
0–4 hours max):

- Clicking **Keep awake 4h** in the composer menu calls `keep_awake(4)` and sets `keepAwakeUntil`.
- While active, the item displays `"Awake · {time} left — Turn off"` driven by a 60-second reactive
  minute tick (shared with the 10-minute `warmUntil` countdown). Clicking it again calls
  `keep_awake(0)` to clear `keepAwakeUntil` and resume normal idle sleep.

### Shared terminals & health alerts

- Cloud sessions expose ordinary engine PTY terminals over the session's DeviceRoom, allowing
  multiple connected viewports to share live terminal sessions with the same auth/reach boundary as
  other session RPCs.
- Structured `healthCode` values (`host_disk_full`, `agent_silent`, `tunnel_blocked`) surface
  dismissable alerts in the composer deck. Dismissals stay suppressed across `settle` ticks while
  `health_code` is unchanged, clear when resolved, and re-surface immediately if `health_code`
  changes to a different code.

### Cloud hosting APIs

`Mutate` accepts `{op: "createChat", chatId, cloud: true, role: "coordinator", goal?, spaceId?, config?}`.
Here `spaceId` identifies the project. The resulting coordinator's `chatId` identifies the
Space. `deviceId` can name a computer or the logical Cloud device. A Cloud project,
`cloud: true` or `isolation: "cloud"` also requests Cloud. A delegate inherits its owner's
host when no destination is supplied. A local owner can request Cloud. Its engine uses
the user session API and writes the original membership or parent fields. The mutation
returns `{ok, deviceId, cwd}`. Keep the returned session device for the first send.

Rust clients can await `Client::create_cloud_space(project_id, config, title, goal)`.
The synchronous `Client::create_space(NewSpace)` also routes Cloud projects and
projectless Cloud devices to the provisioning endpoint. Use a background thread for it.
Both return the coordinator ID. Local project and scratch creation stay local.

For a projectless root, send `{chatId, projectless: true, reach?}` to
`POST /cloud/{org}/sessions` with a user bearer. Omit repository, project and branch.
The session view uses empty `spaceId` and `repo` strings for compatibility. The registry
omits project membership. The runner works in `/home/user` and skips repository setup.
Project-backed roots use the existing repository, branch and snapshot flow.

Creation is idempotent by thread ID. The legacy `placement: "shared"` spelling is accepted
as `fresh`. Historical `sharedSandbox` records still follow the original machine's sleep,
wake, retry, attach and deletion lifecycle. A fork is an independent sandbox with its own
runner identity. A transcript fork on Cloud stays directly under the source thread so
its runner can deliver the transcript even with isolated reach. Local sibling forks and
worktrees stay on computers. Moving or resuming an existing
thread continues to use its original host epoch and handoff flow.

Creation can return `402 no_credits`, `409 too_many_awake`, `429 too_many_sessions`
or `503 unavailable`. Surface the failure and keep the user's target. No local fallback or
parent machine is allocated in response to a capacity error.
