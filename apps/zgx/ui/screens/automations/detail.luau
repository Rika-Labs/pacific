local ds = require("@ds")
local locale = require("@ds/locale")
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local api = require("@app/screens/automations/api")
local schedule = require("@app/screens/automations/schedule")
local S = ds.Settings

local M = {}
type Props = {
	current: () -> api.Automation,
	busy: State<boolean>,
	runs: State<{ api.Run }>,
	loading: State<boolean>,
	secret: State<string>,
	back: () -> (),
	refresh: () -> (),
	act: (action: string, id: string) -> (),
	edit: (duplicate: boolean) -> (),
	on_open_thread: ((id: string) -> ())?,
}

function M.times(a: api.Automation): string
	return locale.s("automations.times", {
		next = if a.enabled and a.nextRunAt then locale.exact(a.nextRunAt / 1000) else "—",
		last = if a.lastRunAt then locale.exact(a.lastRunAt / 1000) else locale.s("automations.never"),
	})
end

local function cadence(cron: string): string
	local p = schedule.pattern(cron)
	local time = `{p.hour}:{p.minute}`
	if p.frequency == "hourly" then
		return locale.s("automations.hourly_at", { minute = p.minute })
	elseif p.frequency == "daily" then
		return locale.s("automations.daily") .. "  ·  " .. time
	elseif p.frequency == "weekly" then
		return locale.s("time.weekday_short", { d = tostring((tonumber(p.weekday) :: number) + 1) }) .. "  ·  " .. time
	elseif p.frequency == "monthly" then
		return locale.s("automations.monthly_at", { day = p.day }) .. "  ·  " .. time
	end
	return cron
end

function M.summary(a: api.Automation, full: boolean): string
	local parts = {}
	for _, t in a.triggers do
		if t.type == "schedule" and t.cron then
			table.insert(parts, `{cadence(t.cron)}  ·  {t.timezone or "UTC"}`)
		elseif t.type == "manual" or t.type == "webhook" then
			table.insert(parts, locale.s(`automations.{t.type}`))
		end
	end
	return table.concat(parts, if full then "\n" else "  ·  ")
end

local function location(a: api.Automation): string
	local name = a.deviceId or locale.s("automations.default")
	if name == "cloud" then
		name = locale.s("automations.cloud")
	else
		for _, d in sessions.devices:get() do
			if d.id == name then
				name = d.name
				break
			end
		end
	end
	local parts = { name }
	if a.projectId then
		local project = a.projectId
		for _, p in sessions.projects:get() do
			if p.id == a.projectId then
				project = p.name
				break
			end
		end
		table.insert(parts, project)
	end
	if a.spaceId then
		local space = spaces.get(a.spaceId)
		table.insert(parts, if space then space.title else a.spaceId)
	end
	if a.harness then table.insert(parts, a.harness) end
	if a.model then table.insert(parts, a.model) end
	return table.concat(parts, "  ·  ")
end

local function webhook(props: Props): Node
	local secret = props.secret
	local reveal = ui.use_state(false)
	local copied = ui.use_state(false)
	local rotate = ui.use_state(false)
	local function available(): boolean
		return secret:get() ~= ""
	end
	return S.Group {
		S.Row {
			label = ui.t("automations.endpoint"),
			description = function(): string
				return locale.s(if available() then "automations.available" else "automations.unavailable")
			end,
			stacked = true,
			control = ui.column {
				w_full = true, gap = "$space.3",
				ui.show(function(): boolean return reveal:get() and available() end, function(): Node
					return ui.text {
						secret, literal = true, selectable = true, wrap = true, w_full = true,
						color = "$text.primary", text_size = "$font.size.sm", font = "$font.mono",
					}
				end),
				ui.row {
					gap = "$space.2", flex_wrap = true,
					ui.show(available, ds.Button {
						function(): string return locale.s(if reveal:get() then "automations.hide" else "automations.reveal") end,
						tone = "secondary", size = "sm", on_click = function() reveal:toggle() end,
					}),
					ui.show(available, ds.Button {
						function(): string return locale.s(if copied:get() then "automations.copied" else "common.copy") end,
						tone = "secondary", size = "sm", on_click = function()
							ui.clipboard.write(secret:peek())
							copied:set(true)
							ui.after(1400, function() copied:set(false) end)
						end,
					}),
					ds.Button {
						ui.t("automations.rotate"), tone = "ghost", size = "sm", disabled = props.busy,
						on_click = function() rotate:set(true) end,
					},
				},
				ds.Dialog {
					open = rotate, title = ui.t("automations.rotate_title"), body = ui.t("automations.rotate_hint"),
					tone = "danger", confirm = {
						label = ui.t("automations.rotate"),
						on_click = function()
							reveal:set(false)
							copied:set(false)
							props.act("rotate_webhook", props.current().id)
						end,
					},
				},
			},
		},
	}
end

local STATUS = { queued = true, running = true, completed = true, failed = true, cancelled = true }
local function history(props: Props): Node
	local function row(initial: api.Run, _: number, state: State<any>): Node
		local function run(): api.Run
			return state:get() or initial
		end
		return S.Row {
			lead = ui.div {
				shrink = 0,
				color = function(): string
					local status = run().status
					if status == "failed" then return "$pacific.tone.danger.ink" end
					if status == "completed" then return "$pacific.tone.success.ink" end
					return "$text.tertiary"
				end,
				ds.Icon {
					size = 16, name = function(): any
						local status = run().status
						if status == "failed" then return "status-failed" end
						if status == "completed" then return "check-circle" end
						if status == "cancelled" then return "close-circle" end
						return "clock-circle"
					end,
				},
			},
			label = function(): string
				local status = run().status
				return if STATUS[status] then locale.s(`automations.{status}`) else status
			end,
			description = function(): string
				local r = run()
				local at = locale.exact(r.createdAt / 1000)
				local kind = r.trigger
				if kind == "manual" or kind == "webhook" or kind == "schedule" then
					return at .. "  ·  " .. locale.s(`automations.{kind}`)
				end
				return at
			end,
			detail = function(): string? return run().error end,
			control = ui.row {
				gap = "$space.1", flex_wrap = true, justify = "end",
				ui.show(function(): boolean return run().threadId ~= nil and props.on_open_thread ~= nil end,
					ds.Button {
						ui.t("automations.thread_link"), size = "sm", tone = "secondary",
						on_click = function()
							local id = run().threadId
							if id and props.on_open_thread then props.on_open_thread(id) end
						end,
					}),
				ui.show(function(): boolean return run().status == "queued" or run().status == "running" end,
					ds.Button {
						ui.t("automations.cancel_run"), size = "sm", tone = "ghost", disabled = props.busy,
						on_click = function() props.act("cancel", run().id) end,
					}),
			},
		}
	end
	return S.Section {
		title = ui.t("automations.history"),
		trail = ds.Button {
			ui.t("common.reload"), size = "sm", tone = "ghost", on_click = props.refresh,
			disabled = function(): boolean return props.busy:get() or props.loading:get() end,
		},
		ui.show(function(): boolean return #props.runs:get() == 0 end, S.Group {
			S.Row { label = function(): string
				return locale.s(if props.loading:get() then "common.loading" else "automations.nothing")
			end },
		}),
		S.Each(props.runs, row, { key = function(run: api.Run): string return run.id end }),
	}
end

M.Page = ui.component(function(props: Props): Node
	local current = props.current
	local deleting = ui.use_state(false)
	return S.Page {
		title = function(): string return current().name end,
		description = function(): string return M.times(current()) end,
		trail = ui.row {
			items = "center", flex_wrap = true, gap = "$space.2",
			ds.Button { ui.t("common.back"), tone = "ghost", disabled = props.busy, on_click = props.back },
			ds.Button { ui.t("common.edit"), tone = "secondary", disabled = props.busy, on_click = function() props.edit(false) end },
			ds.Button {
				ui.t("automations.run"), disabled = function(): boolean return props.busy:get() or not current().enabled end,
				on_click = function() props.act("run", current().id) end,
			},
		},
		ui.show(function(): boolean return api.has(current(), "webhook") end, function(): Node return webhook(props) end),
		S.Group {
			S.Row {
				label = function(): string return locale.s(if current().enabled then "automations.active" else "automations.paused") end,
				description = function(): string return M.summary(current(), true) end,
				control = ds.Button {
					function(): string return locale.s(if current().enabled then "automations.pause" else "automations.resume") end,
					tone = "secondary", size = "sm", disabled = props.busy,
					on_click = function() props.act(if current().enabled then "pause" else "resume", current().id) end,
				},
			},
			S.Row { label = ui.t("automations.prompt"), description = function(): string return current().prompt end },
			S.Row {
				label = function(): string return locale.s(`automations.{current().threadMode}`) end,
				description = function(): string return location(current()) end,
				control = ui.show(function(): boolean return current().threadId ~= nil and props.on_open_thread ~= nil end,
					ds.Button {
						ui.t("automations.thread_link"), size = "sm", tone = "secondary",
						on_click = function()
							local id = current().threadId
							if id and props.on_open_thread then props.on_open_thread(id) end
						end,
					}),
			},
		},
		history(props),
		ui.row {
			px = S.inset(), gap = "$space.2", flex_wrap = true,
			ds.Button {
				ui.t("automations.duplicate"), tone = "secondary", size = "sm", disabled = props.busy,
				on_click = function() props.edit(true) end,
			},
			ds.Button {
				ui.t("common.delete"), tone = "ghost", size = "sm", disabled = props.busy,
				on_click = function() deleting:set(true) end,
			},
			ds.Dialog {
				open = deleting, title = ui.t("automations.delete"), tone = "danger",
				body = function(): string return locale.s("automations.delete_hint", { name = current().name }) end,
				confirm = { label = ui.t("common.delete"), on_click = function() props.act("delete", current().id) end },
			},
		},
	}
end)

return M
