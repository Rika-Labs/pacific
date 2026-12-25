-- A thread's Cloud machine, on its composer's deck: tracked reads and the actions, nothing drawn.

local cloud = require("@account/cloud")
local logic = require("@app/screens/thread/cloud_machine")
local route = require("@app/screens/shell/route")
local Held = require("@app/screens/thread/held")

local M = {}

local PUT_AWAY = ui.persist("cloud_alerts_put_away", {} :: { [string]: { [string]: string } })
local HOUR = ui.state("cloud_alerts_hour", 0)
local MINUTE = ui.state("cloud_alerts_minute", 0)
local SETUP_BUSY = ui.state("cloud_setup_busy", false)
local HOOK_LOG = ui.state("cloud_hook_log", {
	open = false,
	thread = nil :: string?,
	hook = "setup",
	path = nil :: string?,
	content = "",
	exists = false,
	loading = false,
	error = nil :: string?,
})

export type Bind = {
	thread: () -> string?,
	device: () -> string?,
	running: (() -> boolean)?,
	queue: (() -> { any })?,
	waiting: (() -> { any }?)?,
	retry: ((message: string?) -> ())?,
	sending: (() -> boolean)?,
}

function M.bind(c: Bind): any
	local b: any = {}
	cloud.follow(function(): boolean
		return c.thread() ~= nil and cloud.on_device(c.device())
	end)
	function b.session(): any
		return cloud.session_for(c.thread(), c.device())
	end
	local function has_countdown(s: any?): boolean
		return s ~= nil and (type(s.warm_until) == "number" or type(s.keep_awake_until) == "number")
	end
	ui.effect(function()
		if not cloud.on_device(c.device()) then
			return
		end
		HOUR:set(os.time() // 3600)
		local s = b.session()
		if has_countdown(s) then
			MINUTE:set(os.time() // 60)
		end
		ui.every(60000, function()
			local t = os.time()
			local h = t // 3600
			if HOUR:peek() ~= h then
				HOUR:set(h)
			end
			if has_countdown(b.session()) then
				local m = t // 60
				if MINUTE:peek() ~= m then
					MINUTE:set(m)
				end
			end
		end)
	end)
	ui.effect(function()
		local s = b.session()
		if s and HOUR:get() > 0 then
			local settled = logic.settle(PUT_AWAY:peek(), s, HOUR:get() * 3600)
			if settled ~= PUT_AWAY:peek() then
				PUT_AWAY:set(settled)
			end
		end
	end)
	local function owner(): string?
		local s = b.session()
		return s and s.thread
	end
	function b.wake_state(): any
		return cloud.wake_state(owner())
	end
	function b.hold_reason(): string?
		return logic.hold_reason(b.session())
	end
	function b.now(): number
		HOUR:get()
		if has_countdown(b.session()) then
			MINUTE:get()
		end
		return os.time()
	end
	local function waited(list: { any }, at: (any) -> number?): logic.Waiting?
		local now, count, oldest = b.now(), 0, 0
		for _, x in list do
			local t = at(x)
			if t and now - t > logic.LONG_WAIT then
				count += 1
				oldest = math.max(oldest, now - t)
			end
		end
		return if count > 0 then { count = count, age = oldest } else nil
	end
	local sent_failed: () -> { failure: string, message: string? }?
	local function about_to_go(): { any }
		local out = {}
		for _, q in (if c.queue then c.queue() else {}) do
			table.insert(out, q)
		end
		local waiting = logic.waiting_of(if c.waiting then c.waiting() else nil, b.now())
		for _, w in waiting do
			table.insert(out, w)
		end
		return out
	end
	sent_failed = function(): { failure: string, message: string? }?
		local _, failed = logic.waiting_of(if c.waiting then c.waiting() else nil, b.now())
		return failed
	end
	b.alert = ui.computed(function(): logic.Alert?
		local s = b.session()
		if not s then
			return nil
		end
		local put_away = PUT_AWAY:get()
		return logic.alert(s, {
			now = HOUR:get() * 3600,
			failure = b.wake_state().failure,
			send_failed = sent_failed(),
			queued_old = waited(about_to_go(), function(q: any): number?
				return q.at
			end),
			dismissed = function(kind: string, level: string): boolean
				return logic.dismissed(put_away, s.thread, kind, level)
			end,
		})
	end)
	b.picker = ui.computed(function(): logic.Picker?
		local s, a = b.session(), b.alert:get()
		if not s or not a or not a.picks then
			return nil
		end
		return logic.picker(s, cloud.machines(), a, { running = c.running ~= nil and c.running() })
	end)
	b.alerts = ui.computed(function(): { any }
		local a = b.alert:get()
		if not a then
			return {}
		end
		local w = b.wake_state()
		local s = b.session()
		return {
			logic.deck_alert(a, b.picker:get(), {
				failure = w.failure,
				busy = w.busy,
				held = if s then #Held.of(s.thread) else 0,
				reason = logic.hold_reason(s),
			}),
		}
	end)
	function b.cloud_link(intent: boolean?): any
		local s = b.session()
		if not s then
			return nil
		end
		local a = b.alert:get()
		local line = if a and a.kind == "expiring" then nil else logic.line(s, { intent = intent, now = b.now() })
		if line and line.boot and c.sending and c.sending() then
			line = nil
		end
		return { line = line }
	end
	function b.warm(): boolean
		return logic.is_warm(b.session(), b.now())
	end
	function b.warm_label(): string?
		return logic.warm_label(b.session(), b.now())
	end
	function b.keep_awake_active(): boolean
		return logic.keep_awake_remaining(b.session(), b.now()) ~= nil
	end
	function b.keep_awake_label(): string
		return logic.keep_awake_label(b.session(), b.now())
	end
	function b.keep_awake(hours: number?)
		local s = b.session()
		if s then
			cloud.keep_awake(s.thread, hours or 4)
		end
	end
	function b.moving(): cloud.MovingState?
		return cloud.moving_state(c.thread())
	end
	function b.move_chat(target: string, stop_active_turn: boolean?)
		local chat = c.thread()
		if chat then
			cloud.move_chat(chat, target, { stop_active_turn = stop_active_turn })
		end
	end
	b.setup_busy = SETUP_BUSY
	local function show_setup_failed(detail: string?)
		local toast = require("@ds/toast")
		local locale = require("@ds/locale")
		toast.show { title = locale.s("thread.cloud_machine.setup_failed"), body = detail, tone = "danger" }
	end
	function b.run_setup_again()
		local s = b.session()
		if not s or SETUP_BUSY:peek() then
			return
		end
		SETUP_BUSY:set(true)
		cloud.run_setup_again(s.thread):after(function(res: any)
			SETUP_BUSY:set(false)
			if type(res) == "table" and (res.ok == false or res.outcome == "failed" or res.timed_out == true) then
				local detail: string? = nil
				if res.timed_out == true then
					detail = "Timed out."
				elseif type(res.exit_code) == "number" then
					detail = `Exit code {res.exit_code}.`
				end
				if type(res.log_path) == "string" and res.log_path ~= "" then
					detail = if detail then `{detail} Log: {res.log_path}` else `Log: {res.log_path}`
				end
				show_setup_failed(detail)
			end
			cloud.load_sessions(true)
		end, function(e: any)
			SETUP_BUSY:set(false)
			local msg = if type(e) == "table" and type(e.message) == "string" and e.message ~= "failed" then e.message else nil
			show_setup_failed(msg)
		end)
	end
	b.hook_log = HOOK_LOG
	function b.close_hook_log()
		local cur = b.hook_log:peek()
		if cur.open or cur.thread ~= nil or cur.loading then
			b.hook_log:set({
				open = false,
				thread = nil,
				hook = cur.hook,
				path = nil,
				content = "",
				exists = false,
				loading = false,
				error = nil,
			})
		end
	end
	ui.effect(function()
		local active = c.thread()
		local cur = b.hook_log:peek()
		if cur.open and cur.thread ~= nil and cur.thread ~= active then
			b.close_hook_log()
		end
	end)
	function b.open_hook_log(hook: string)
		local s = b.session()
		if not s then
			return
		end
		local owner_thread = s.thread
		b.hook_log:set({
			open = true,
			thread = owner_thread,
			hook = hook,
			path = nil,
			content = "",
			exists = false,
			loading = true,
			error = nil,
		})
		cloud.read_hook_log(owner_thread, hook):after(function(res: any)
			local cur = b.hook_log:peek()
			if not cur.open or cur.hook ~= hook or cur.thread ~= owner_thread then
				return
			end
			b.hook_log:set({
				open = true,
				thread = owner_thread,
				hook = hook,
				path = res and res.path,
				content = (res and res.content) or "",
				exists = res ~= nil and res.exists == true,
				loading = false,
				error = nil,
			})
		end, function(e: any)
			local cur = b.hook_log:peek()
			if not cur.open or cur.hook ~= hook or cur.thread ~= owner_thread then
				return
			end
			local msg = if type(e) == "table" and type(e.message) == "string" then e.message else "failed"
			b.hook_log:set({
				open = true,
				thread = owner_thread,
				hook = hook,
				path = nil,
				content = "",
				exists = false,
				loading = false,
				error = msg,
			})
		end)
	end
	function b.dismiss()
		local s, a = b.session(), b.alert:peek()
		if not s or not a then
			return
		end
		if a.kind == "wake_failed" then
			cloud.clear_failure(s.thread)
		elseif a.level then
			PUT_AWAY:set(logic.dismiss(PUT_AWAY:peek(), s.thread, a.kind, a.level))
		end
	end
	function b.pick(machine: string)
		local s = b.session()
		if not s then
			return
		end
		if s.state == "ready" then
			cloud.resize(s.thread, machine)
		else
			cloud.wake(s.thread, machine)
		end
	end
	function b.wake()
		local thread = owner()
		if thread then
			cloud.wake(thread)
		end
	end
	function b.act(action: string?)
		local s = b.session()
		if not s then
			return
		end
		if action == "fresh" then
			cloud.fresh(s.thread, cloud.machine())
		elseif action == "retry" or action == "wake" then
			cloud.wake(s.thread)
		elseif action == "new_thread" then
			route.new_thread(s.space)
		elseif action == "retry_send" and c.retry then
			local failed = sent_failed()
			c.retry(if failed then failed.message else nil)
		end
	end
	function b.on_alert(id: string)
		local size = logic.size_of(id)
		if size then
			b.pick(size)
			return
		end
		local a = b.alert:peek()
		if a then
			local action = logic.way_on(a, b.picker:peek())
			b.act(action)
		end
	end
	return b
end

return M
