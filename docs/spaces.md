# Spaces

A space is a thread that runs other threads. It has instructions of its own, a goal, and an overview that shows where its
threads stand. Everything else about it is an ordinary thread.

In code a project folder is already called `Space` (`spaceId`), so code says **coordinator** where the interface says
**space**.

Code: `ThreadRole`, `Coordination` and `ThreadArtifact` (`crates/proto/src/entities.rs`), `crates/engine/src/delegation.rs`
(starting, waking, stopping), `crates/engine/src/coordination.rs` (artifacts, what shipped),
`crates/mcp/src/coordinator.rs` (instructions), `apps/zgx/ui/account/spaces.luau` and `apps/zgx/ui/screens/spaces/`.

## When a Space delegates

A Space can answer from the conversation, existing decisions and results it has already received. Its system
instructions direct it to delegate fresh research, planning, implementation and verification, even a single lookup.
The coordinator checks `task_status` first. It can continue with the thread that owns the work through
`send_message`, or start independent threads together with `create_threads`. Planning requests use `plan: true`.

This behavior comes from the [coordinator instructions](../crates/mcp/src/coordinator.rs) and the
[Spaces guide](../crates/mcp/skills/pacific-spaces/SKILL.md). It adds no tool restrictions. When diagnosing a
missed delegation, check the role and placement supplied on the current turn, including provider resume, and
look for an existing thread that received the follow-up.

## How a space talks

The person sees only what a space posts with its `reply` tool (along with any visuals, images, or errors) and any emoji reactions it adds with its `react` tool. Several replies in a turn are fine. `stay_silent` ends a turn without one, leaving nothing in the transcript. Model thinking, working notes, tool calls, and the streaming thinking/combobulating indicator are hidden from the space's conversation view on desktop and mobile. Only a space has `reply`, `react`, and `stay_silent`.

The engine (`crates/engine/src/space_turn.rs`) and clients work together:

- **Reply** adds a text part whose id starts with `reply:` to the current message.
- **React** adds (or removes) any Unicode emoji reaction on a message (`messageId`, defaulting to the person's latest message) stored directly in the session CRDT (`SessionMessageEntry.reactions`) and shown as reaction pills on desktop and mobile. Reacting satisfies a user's message without promoting working notes into a text reply, and lets a space quietly acknowledge short remarks ("nice", "thanks", "ok") or signal it's on a request without a thinking spinner.
- **Notes & tools.** A space's non-reply text is stored as reasoning, and clients hide all reasoning, tool parts, and thinking/working words in a space's transcript so only replies (plus visuals, images, errors, and reactions) appear.
- **Notes stay private.** Even after a direct question, a turn that ends without `reply` leaves its working notes hidden.
- **A turn woken by its threads** that ends without `reply` is silent.
- **A silent turn is no news.** It leaves `lastCompletedTurn`, the preview and the place in the list as they were, so
  nothing rings and nothing turns unread. A question, an approval or an error still does.

## A space speaks first

A new space's row has `opening: true`. The engine on its device (`crates/engine/src/opening.rs`) sees that and starts a
turn with a hidden note asking for one short opening message. The note is a wake with `opening: true`, so clients that
hide wakes hide it, and `read_thread` and titles skip it. Its message id is `opening-<thread>`, which keeps it to one,
also after a restart. The marker goes once the space has opened, or as soon as anyone has written in it. When the agent
can't start, the space is still made and shows the usual error. It isn't tried again.

## The rows

On a thread's registry row:

- a space has `role: "coordinator"` and may have a `goal`. Its name, project and model are the thread's own title,
  `spaceId` and `config`;
- a thread in a space has `coordinatorId`. It has no `parentChatId`, so it's a full thread that can delegate to subagents;
- either can have `artifacts` (id, title, date);
- `archivedAt` is when a thread was archived.

Older clients that do not recognize these fields show both as ordinary threads.

## The threads of a space

A new thread inherits the Space's host, harness and model unless the person requests a different target.
Local Git projects use a worktree by default. Local work runs directly on the selected machine without a VM.

Each new Cloud Space and each new Cloud thread gets its own machine, including children of a local Space that
explicitly request Cloud. A repository-backed Cloud machine checks out the project. Projectless machines start
in `/home/user`. If Cloud capacity runs out, the request reports the failure and keeps the selected destination.
Existing shared sessions can still resume. See [Cloud devices](design/cloud-device.md).

They use background delegation ([`delegation.md`](delegation.md)), with these differences:

- **Status.** A space whose turn ended reads finished, not Waiting, while its threads work. Their results still wake it.
- **Stop** on a space ends its own reply only. "Stop its threads" in its menu stops those.
- **Archive** takes the threads along and stops the working ones, after asking. A thread archived by itself stops too.
- **Delete** leaves its threads where they are, in no space.
- **Reach.** A space acts on its threads without `peer: true`.
- **Notifications.** A thread's end is the space's to report, so only its approvals ring.
- **Auto-archive** skips spaces and threads.

A thread whose worktree can't be made never starts. The space is told why, as its result.

## Artifacts

`save_artifact` saves Markdown to the owner's private Drive and keeps a local copy. New files use
`Projects/<project>/spaces/<space>/` for the Space, its `threads/` subfolder for delegated threads, and
`Projects/<project>/threads/` for ordinary threads. The thread keeps the artifact ID for edits. A successful
sync supplies the stable Drive file ID for links. Offline writes retry on reconnect. If the file changed
elsewhere, read the latest revision and merge before saving again.

Public plans can be saved automatically. Only an explicit Space reply can supply a plan. Incoming reports,
wake messages and private notes remain available for coordination and stay out of the public feed.

## The overview

On the default desktop layout, opening a member from the Space adds or selects its thread tab alongside Overview.
The Space owns the tab strip. The selected thread owns its editor, approvals and terminal. Closing the tab returns
to the previous tab and leaves the thread running. The iPhone app provides a thread picker in the Space and a
return button in each member thread.

A space's Overview tab (`screens/spaces/panel.luau`) stands beside its conversation, and the split button puts it away:

- name, menu and goal;
- the last 30 days: threads shipped, threads archived, and how many were open;
- threads, in Needs you, Working, Open and Archived;
- artifacts, each of which opens in a tab.

A thread **shipped** when its branch's pull request merged, or a commit on the default branch names it in its
`Pacific-Session` line. `ThreadOutcomes` works that out on the space's device.

On mobile (iOS and Android), the phone app opens directly to a calm New Thread canvas with a slide-over Threads & Spaces drawer (and left-edge swipe) that keeps Spaces and Threads in separate sections, supports creating new Spaces, and keeps Space-owned threads out of the regular Threads list.

## Not built

- Phones lack the 30-day Space overview chart. On iPhone, open synced artifacts in Drive.
- An existing thread can't be moved into a space.
