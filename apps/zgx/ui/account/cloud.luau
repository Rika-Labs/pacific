local auth = require("@account/auth")
local locale = require("@ds/locale")
local toast = require("@ds/toast")

local M = {}

export type Status = {
	state: string,
	available: boolean,
	device: string?,
	credits: number?,
	error: string?,
	failed_action: string?,
	awake: number?,
	max_awake: number?,
	machines: { Machine }?,
	machine: string?,
	reach: string?,
}
export type Machine = { id: string, name: string?, vcpu: number, memory_gb: number, disk_gb: number, rate: number }
export type Disk = { used: number, capacity: number, level: string }
export type Session = {
	thread: string,
	device: string,
	state: string,
	space: string?,
	repo: string?,
	error: string?,
	failed_action: string?,
	machine: string?,
	reach: string?,
	stage: string?,
	disk: Disk?,
	wake_blocked: { reason: string?, needed: number? }?,
	expires: number?,
	restored: number?,
	detached: boolean?,
	keep_awake_until: number?,
	warm_until: number?,
	disk_hydrating: boolean?,
	health_code: string?,
	snapshot_name: string?,
	snapshot_sha: string?,
}
export type Snapshot = {
	repo: string,
	base_branch: string,
	snapshot_name: string,
	baked_sha: string?,
	setup_hash: string?,
	base_template: string?,
	status: string,
	built_at: number?,
	last_used_at: number?,
	last_error: string?,
	build_log_tail: string?,
}
export type MoveResult = {
	chat_id: string,
	from_device_id: string,
	to_device_id: string,
	host_epoch: number,
	cwd: string?,
	branch: string?,
	unpushed_commits: number,
	changed_files: number,
	skipped_files: { string },
	created_worktree: boolean,
	native_session_transferred: boolean,
}
export type MovingState = {
	target: string,
	busy: boolean?,
	failure: string?,
	skipped_files: { string }?,
	created_worktree: boolean?,
}
export type SetupRun = {
	ok: boolean?,
	outcome: string?,
	exit_code: number?,
	timed_out: boolean?,
	log_path: string?,
	duration_ms: number?,
}
export type HookLog = { hook: string, path: string, content: string, exists: boolean }
export type Repo = {
	name: string,
	private: boolean,
	branch: string?,
	clone_url: string?,
	pushed: number,
	account: string?,
	accounts: { string }?,
	installation: number?,
}
export type Now = {
	phase: string,
	status: Status?,
	repos: { Repo }?,
	repos_loading: boolean,
	repos_failure: string?,
	failure: string?,
	machine_failure: string?,
	reach_failure: string?,
}

M.now = ui.state("account_cloud", { phase = "unknown", repos_loading = false } :: Now)
do
	local was = M.now:peek()
	if was.phase == "loading" or was.repos_loading then
		local next = table.clone(was) :: any
		next.phase = if was.status then "ready" else "unknown"
		next.repos_loading = false
		M.now:set(next)
	end
end

local function patch(fields: { [string]: any })
	local next = table.clone(M.now:peek()) :: any
	for k, v in fields do
		next[k] = v
	end
	M.now:set(next)
end

M.sessions = ui.state("account_cloud_sessions", {} :: { Session })
M.wakes = ui.state("account_cloud_wakes", {} :: { [string]: { busy: boolean?, failure: string? } })
M.snapshots = ui.state("account_cloud_snapshots", {} :: { Snapshot })
M.snapshots_available = ui.state("account_cloud_snapshots_available", false)
M.snapshots_loading = ui.state("account_cloud_snapshots_loading", false)
M.snapshots_failure = ui.state("account_cloud_snapshots_failure", nil :: string?)
M.moving_chat = ui.state("account_cloud_moving_chat", {} :: { [string]: MovingState })
do
	local was = M.wakes:peek()
	if next(was) ~= nil then
		local next_wakes = {}
		for thread, w in was do
			if w.failure then
				next_wakes[thread] = { failure = w.failure }
			end
		end
		M.wakes:set(next_wakes)
	end
end

function M.is_on(s: Status?): boolean
	return s ~= nil and s.available and s.device ~= nil and s.state ~= "off" and s.state ~= "deleting"
end

function M.offered(): boolean
	local s = M.now:get().status
	return auth.state:get() == "signed_in" and s ~= nil and s.available
end

function M.on(): boolean
	return M.offered() and M.is_on(M.now:get().status)
end

function M.reaches(name: string?): Repo?
	if not name or not M.on() then
		return nil
	end
	local wanted = string.lower(name)
	for _, r in M.now:get().repos or {} do
		if string.lower(r.name) == wanted then
			return r
		end
	end
	return nil
end

function M.take(s: Status)
	local was_on = M.is_on(M.now:peek().status)
	patch { phase = "ready", status = s, failure = nil :: any }
	if M.is_on(s) then
		if not was_on or M.now:peek().repos == nil then
			M.load_repos()
		end
	elseif M.now:peek().repos ~= nil then
		patch { repos = nil :: any }
	end
end

function M.load()
	if M.now:peek().phase == "unknown" or M.now:peek().phase == "failed" then
		patch { phase = "loading" }
	end
	ui.call("cloud.status", nil):after(function(s: any)
		M.take(s)
	end, function(e: any)
		if M.now:peek().status then
			patch { failure = e.message }
		else
			patch { phase = "failed", failure = e.message }
		end
	end)
end

function M.load_repos(done: (() -> ())?)
	patch { repos_loading = true }
	ui.call("cloud.repos", nil):after(function(list: any)
		patch { repos = list or {}, repos_loading = false, repos_failure = nil :: any }
		if done then
			done()
		end
	end, function(e: any)
		local word = if type(e) == "table" and type(e.message) == "string" then e.message else "failed"
		if word == "github_not_connected" then
			patch { repos = {}, repos_loading = false, repos_failure = word }
		else
			patch { repos_loading = false, repos_failure = word }
		end
		if done then
			done()
		end
	end)
end

function M.ask_sessions(): any
	return ui.call("cloud.sessions", nil)
end
function M.ask_wake(args: { [string]: any }): any
	return ui.call("cloud.wake", args)
end
function M.ask_sleep(args: { [string]: any }): any
	return ui.call("cloud.sleep", args)
end
function M.ask_retry(args: { [string]: any }): any
	return ui.call("cloud.retry", args)
end
function M.ask_set_machine(machine: string): any
	return ui.call("cloud.set_machine", { machine = machine })
end
function M.ask_set_reach(reach: string): any
	return ui.call("cloud.set_reach", { reach = reach })
end
function M.ask_set_session_reach(thread: string, reach: string): any
	return ui.call("cloud.set_session_reach", { thread = thread, reach = reach })
end
function M.ask_move_chat(args: { [string]: any }): any
	return ui.call("cloud.move_chat", args)
end
function M.ask_keep_awake(chat: string, hours: number): any
	return ui.call("cloud.keep_awake", { chat = chat, hours = hours })
end
function M.ask_run_setup_again(chat: string): any
	return ui.call("cloud.run_setup_again", { chat = chat })
end
function M.ask_read_hook_log(chat: string, hook: string): any
	return ui.call("cloud.read_hook_log", { chat = chat, hook = hook })
end
function M.ask_snapshots(): any
	return ui.call("cloud.snapshots", nil)
end
function M.ask_rebuild_snapshot(args: { [string]: any }): any
	return ui.call("cloud.rebuild_snapshot", args)
end

function M.reach(): string?
	local s = M.now:get().status
	return s and s.reach
end

function M.machines(): { Machine }
	local s = M.now:get().status
	return (s and s.machines) or {}
end

function M.machine(): string?
	local s = M.now:get().status
	return s and s.machine
end

function M.on_device(device: string?): boolean
	return device ~= nil and string.sub(device, 1, 6) == "cloud-"
end

function M.session_for(thread: string?, device: string?): Session?
	local list = M.sessions:get()
	if thread then
		for _, s in list do
			if s.thread == thread then
				return s
			end
		end
	end
	if device then
		for _, s in list do
			if s.device == device then
				return s
			end
		end
	end
	return nil
end

local function same(a: any, b: any): boolean
	if type(a) ~= "table" or type(b) ~= "table" then
		return a == b
	end
	for k, v in a do
		if not same(v, b[k]) then
			return false
		end
	end
	for k in b do
		if a[k] == nil then
			return false
		end
	end
	return true
end

local READ_GAP_MS = 1500
local reading = false
local read_at = -READ_GAP_MS

local SETTLING = { provisioning = true, starting = true, stopping = true, deleting = true }
local SETTLING_EVERY, RESTING_EVERY = 3000, 60000
local function holds(s: Session): boolean
	return SETTLING[s.state] == true
		or s.stage == "updating"
		or s.stage == "slow"
		or s.stage == "setup"
		or s.stage == "resume"
		or s.stage == "handoff"
end

local WATCH = 60
local held_at = -math.huge
local sends_seen: { [string]: boolean } = {}
local WATCH_TICK = ui.state("account_cloud_watch", 0)

local function note_holding(list: { Session })
	for _, s in list do
		if holds(s) then
			held_at = os.time()
			return
		end
	end
end

function M.load_sessions(force: boolean?)
	if reading or (not force and ui.now() - read_at < READ_GAP_MS) then
		return
	end
	reading, read_at = true, ui.now()
	M.ask_sessions():after(function(list: any)
		reading = false
		local next_list = list or {}
		note_holding(next_list)
		if not same(M.sessions:peek(), next_list) then
			M.sessions:set(next_list)
		end
	end, function()
		reading = false
	end)
end

local function take_session(s: Session)
	note_holding({ s })
	local list = table.clone(M.sessions:peek())
	for i, was in list do
		if was.thread == s.thread then
			list[i] = s
			M.sessions:set(list)
			return
		end
	end
	table.insert(list, s)
	M.sessions:set(list)
end

function M.sending(id: string)
	if sends_seen[id] then
		return
	end
	sends_seen[id] = true
	held_at = math.max(held_at, os.time())
	ui.after(0, function()
		WATCH_TICK:set(WATCH_TICK:peek() + 1)
	end)
end

function M.follow(on: () -> boolean)
	local settling = ui.computed(function(): boolean
		for _, s in M.sessions:get() do
			if holds(s) then
				return true
			end
		end
		return false
	end)
	ui.effect(function()
		if not on() then
			return
		end
		if M.now:peek().status == nil then
			M.load()
		end
		M.load_sessions()
		WATCH_TICK:get()
		local close = settling:get()
		local left = held_at + WATCH - os.time()
		if not close and left >= 0 then
			close = true
			ui.after(left * 1000 + 100, function()
				WATCH_TICK:set(WATCH_TICK:peek() + 1)
			end)
		end
		ui.every(if close then SETTLING_EVERY else RESTING_EVERY, function()
			M.load_sessions()
		end)
	end)
end

function M.wake_state(thread: string?): { busy: boolean?, failure: string? }
	return (thread and M.wakes:get()[thread]) or {}
end

local function set_wake(thread: string, w: { busy: boolean?, failure: string? }?)
	M.wakes:set_key(thread, w :: any)
end

function M.clear_failure(thread: string)
	if M.wakes:peek()[thread] then
		set_wake(thread, nil)
	end
end

local function word_of(e: any): string
	return if type(e) == "table" and type(e.message) == "string" then e.message else "failed"
end

local function act(thread: string, ask: () -> any)
	set_wake(thread, { busy = true })
	ask():after(function(s: any)
		set_wake(thread, nil)
		if s then
			take_session(s)
		end
		M.load_sessions(true)
	end, function(e: any)
		set_wake(thread, { failure = word_of(e) })
		M.load_sessions(true)
	end)
end

local function is_busy(thread: string): boolean
	local w = M.wakes:peek()[thread]
	return w ~= nil and w.busy == true
end

function M.wake(thread: string, machine: string?)
	if not is_busy(thread) then
		act(thread, function(): any
			return M.ask_wake({ thread = thread, machine = machine })
		end)
	end
end

function M.fresh(thread: string, machine: string?)
	if not is_busy(thread) then
		act(thread, function(): any
			return M.ask_retry({ thread = thread, machine = machine })
		end)
	end
end

function M.resize(thread: string, machine: string)
	if is_busy(thread) then
		return
	end
	set_wake(thread, { busy = true })
	M.ask_sleep({ thread = thread }):after(function()
		set_wake(thread, nil)
		M.wake(thread, machine)
	end, function(e: any)
		set_wake(thread, { failure = word_of(e) })
	end)
end

function M.set_machine(id: string)
	local status = M.now:peek().status
	if not status or status.machine == id then
		return
	end
	local was = status.machine
	local shown = table.clone(status) :: any
	shown.machine = id
	patch { status = shown, machine_failure = nil :: any }
	M.ask_set_machine(id):after(function(s: any)
		if s then
			M.take(s)
		end
	end, function(e: any)
		local back = table.clone(M.now:peek().status or status) :: any
		back.machine = was
		patch { status = back, machine_failure = word_of(e) }
	end)
end

function M.set_reach(reach: string)
	local status = M.now:peek().status
	if not status or status.reach == nil or status.reach == reach then
		return
	end
	local was = status.reach
	local shown = table.clone(status) :: any
	shown.reach = reach
	patch { status = shown, reach_failure = nil :: any }
	M.ask_set_reach(reach):after(function(s: any)
		if s then
			M.take(s)
		end
	end, function(e: any)
		local back = table.clone(M.now:peek().status or status) :: any
		back.reach = was
		patch { status = back, reach_failure = word_of(e) }
	end)
end

function M.set_session_reach(thread: string, reach: string)
	local s = M.session_for(thread, nil)
	if not s or s.reach == reach then
		return
	end
	local was = s.reach
	local shown = table.clone(s) :: any
	shown.reach = reach
	take_session(shown)
	M.ask_set_session_reach(thread, reach):after(function(answer: any)
		if answer then
			take_session(answer)
		end
	end, function(e: any)
		local now = M.session_for(thread, nil)
		if now then
			local back = table.clone(now) :: any
			back.reach = was
			take_session(back)
		end
		toast.show {
			title = locale.s("account.cloud.reach_not_changed"),
			body = if word_of(e) ~= "failed" then word_of(e) else nil,
			tone = "danger",
		}
		M.load_sessions(true)
	end)
end

function M.usage(from: string, to: string): any
	return ui.call("cloud.usage", { from = from, to = to })
end

function M.branches(repo: string, default: string?): any
	return ui.call("cloud.branches", { repo = repo, default = default })
end

function M.device(): string?
	local s = M.now:get().status
	return if M.on() and s then s.device else nil
end

local SNAP_GAP_MS = 10000
local snap_reading = false
local snap_read_at = -SNAP_GAP_MS

function M.load_snapshots(force: boolean?)
	if snap_reading or (not force and ui.now() - snap_read_at < SNAP_GAP_MS) then
		return
	end
	snap_reading, snap_read_at = true, ui.now()
	M.snapshots_loading:set(true)
	M.ask_snapshots():after(function(reply: any)
		snap_reading = false
		M.snapshots_loading:set(false)
		M.snapshots_failure:set(nil)
		local available = reply ~= nil and reply.available == true
		M.snapshots_available:set(available)
		local list = (reply and reply.snapshots) or {}
		if not same(M.snapshots:peek(), list) then
			M.snapshots:set(list)
		end
	end, function(e: any)
		snap_reading = false
		M.snapshots_loading:set(false)
		M.snapshots_failure:set(word_of(e))
	end)
end

function M.snapshot_for(repo: string?, branch: string?): Snapshot?
	if not repo then
		return nil
	end
	local want_repo = string.lower(repo)
	local fallback: Snapshot? = nil
	for _, s in M.snapshots:get() do
		if string.lower(s.repo) == want_repo then
			if not branch or s.base_branch == branch then
				return s
			end
			fallback = fallback or s
		end
	end
	return fallback
end

function M.rebuild_snapshot(repo: string, base_branch: string, force: boolean?)
	M.ask_rebuild_snapshot({ repo = repo, base_branch = base_branch, force = if force == nil then true else force }):after(function(snap: any)
		if snap and snap.repo then
			local list = table.clone(M.snapshots:peek())
			local replaced = false
			for i, existing in list do
				if string.lower(existing.repo) == string.lower(snap.repo) and existing.base_branch == snap.base_branch then
					list[i] = snap
					replaced = true
					break
				end
			end
			if not replaced then
				table.insert(list, snap)
			end
			M.snapshots:set(list)
		end
		M.load_snapshots(true)
	end, function(e: any)
		toast.show {
			title = locale.s("settings.cloud.snapshots.rebuild_failed"),
			body = if word_of(e) ~= "failed" then word_of(e) else nil,
			tone = "danger",
		}
		M.load_snapshots(true)
	end)
end

function M.moving_state(chat: string?): MovingState?
	return if chat then M.moving_chat:get()[chat] else nil
end

function M.clear_move_state(chat: string)
	if M.moving_chat:peek()[chat] then
		M.moving_chat:set_key(chat, nil :: any)
	end
end

function M.move_chat(chat: string, target: string, opts: { target_cwd: string?, target_space_id: string?, stop_active_turn: boolean?, machine: string?, reach: string? }?)
	local current = M.moving_chat:peek()[chat]
	if current and current.busy then
		return
	end
	local o = opts or {}
	M.moving_chat:set_key(chat, { target = target, busy = true })
	M.ask_move_chat({
		chat = chat,
		target = target,
		target_cwd = o.target_cwd,
		target_space_id = o.target_space_id,
		stop_active_turn = o.stop_active_turn == true,
		machine = o.machine,
		reach = o.reach,
	}):after(function(res: any)
		local skipped = if res and type(res.skipped_files) == "table" and #res.skipped_files > 0 then res.skipped_files else nil
		if skipped then
			M.moving_chat:set_key(chat, {
				target = target,
				busy = false,
				skipped_files = skipped,
				created_worktree = res.created_worktree == true,
			})
			toast.show {
				title = locale.s("thread.cloud_machine.moved_skipped_notice", {
					n = #skipped,
					files = table.concat(skipped, ", "),
				}),
				tone = "warning",
			}
		else
			M.moving_chat:set_key(chat, nil :: any)
		end
		M.load_sessions(true)
	end, function(e: any)
		local msg = word_of(e)
		M.moving_chat:set_key(chat, { target = target, busy = false, failure = msg })
		toast.show {
			title = locale.s("thread.cloud_machine.move_failed"),
			body = if msg ~= "failed" then msg else nil,
			tone = "danger",
		}
		M.load_sessions(true)
	end)
end

function M.keep_awake(chat: string, hours: number?)
	local h = hours or 4
	M.ask_keep_awake(chat, h):after(function(answer: any)
		if answer then
			take_session(answer)
		end
		M.load_sessions(true)
	end, function(e: any)
		toast.show {
			title = locale.s("thread.cloud_machine.keep_awake_failed"),
			body = if word_of(e) ~= "failed" then word_of(e) else nil,
			tone = "danger",
		}
	end)
end

function M.run_setup_again(chat: string): any
	return M.ask_run_setup_again(chat)
end

function M.read_hook_log(chat: string, hook: string): any
	return M.ask_read_hook_log(chat, hook)
end

function M.forget()
	M.now:set { phase = "unknown", repos_loading = false }
	M.sessions:set({})
	M.wakes:set({})
	M.snapshots:set({})
	M.snapshots_available:set(false)
	M.snapshots_failure:set(nil)
	M.moving_chat:set({})
end

return M
