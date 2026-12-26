-- A space's home in the side panel: its name and goal, the month's work as a chart, its threads by where they stand, and the artifacts it has written.

local ds = require("@ds")
local locale = require("@ds/locale")
local Icon = require("@ds/icon")
local IconButton = require("@ds/icon_button").IconButton
local ContextMenu = require("@ds/context_menu")
local MenuAt = require("@ds/menu_at")
local SessionRow = require("@ds/session_row")
local control = require("@ds/control")
local status = require("@ds/status")
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local route = require("@app/screens/shell/route")
local boundary = require("@app/screens/shell/boundary")

local M = {}

local LOOK_EVERY = 60 * 1000
local CHART_H = 48
local LEGEND_W = 88
local FIRST = 5
local LEAD = 18
local ROW_RADIUS = "$radius.lg"

local folds = ui.persist("space_panel_folds", { archived = true } :: { [string]: boolean })
local whole = ui.state("space_panel_whole", {} :: { [string]: boolean })

local function flip(st: State<{ [string]: boolean }>, key: string)
	local now = table.clone(st:peek())
	now[key] = if now[key] then false else true
	st:set(now)
end

local function sidebar(): any
	return boundary.load("@app/screens/shell/sidebar")
end

local function menu_of(id: string): { any }?
	local s = sidebar()
	return if s then s.session_menu(id) else nil
end

local function stored_menu(id: string): { any }
	return {
		{
			label = locale.s("ds.sidebar.unarchive"),
			icon = "inbox",
			on_select = function()
				sessions.unarchive(id)
			end,
		},
	}
end

local function newest(list: { sessions.Thread }, by: (c: any) -> number): { sessions.Thread }
	local out = table.clone(list)
	table.sort(out, function(a: any, b: any): boolean
		local x, y = by(a), by(b)
		if x ~= y then
			return x > y
		end
		return a.id < b.id
	end)
	return out
end

local function status_line(c: any, outcome: spaces.Outcome?, archived: boolean): (string, string)
	local pr = if outcome then outcome.pr else nil
	if archived then
		if pr and pr.state == "merged" then
			return locale.s("spaces.panel.status.merged"), "$text.tertiary"
		elseif outcome and outcome.shipped_at then
			return locale.s("spaces.panel.status.shipped"), "$text.tertiary"
		end
		return locale.s("spaces.panel.status.archived", { ago = locale.ago(os.time() - (c.archived_at or c.updated)) }), "$text.tertiary"
	end
	local s = spaces.status(c)
	if s == "approval" or s == "input" then
		return locale.s(`spaces.panel.status.{s}`), "$warning"
	elseif s == "failed" then
		return locale.s("spaces.panel.status.failed"), "$danger"
	elseif s == "waiting" then
		local on = c.waiting and c.waiting[1]
		if on and on.label ~= "" then
			return locale.s("spaces.panel.status.waiting", { what = on.label }), "$text.tertiary"
		end
		return locale.s("spaces.panel.status.waiting_plain"), "$text.tertiary"
	elseif s == "working" or s == "connecting" then
		if c.working_since then
			return locale.s("spaces.panel.status.working_for", { time = status.elapsed(status.since(c.working_since)) }), "$text.tertiary"
		end
		return locale.s("spaces.panel.status.working"), "$text.tertiary"
	end
	if pr and (pr.state == "open" or pr.state == "draft" or pr.state == "closed") then
		return locale.s(`spaces.panel.status.pr_{pr.state}`), "$text.tertiary"
	elseif pr and pr.state == "merged" then
		return locale.s("spaces.panel.status.merged"), "$text.tertiary"
	elseif outcome and outcome.shipped_at then
		return locale.s("spaces.panel.status.shipped"), "$text.tertiary"
	elseif c.turn == nil then
		return locale.s("spaces.panel.status.starting"), "$text.tertiary"
	end
	return locale.s("spaces.panel.status.finished", { ago = locale.ago(status.since(c.updated)) }), "$text.tertiary"
end

type Line = { id: string, thread: any, outcome: spaces.Outcome?, archived: boolean }

local function thread_row(space: string, now: () -> Line): Node
	local id = now().id
	local function said(): (string, string)
		local l = now()
		return status_line(l.thread, l.outcome, l.archived)
	end
	local function kind(): string
		local l = now()
		if l.archived then
			return "agent"
		end
		local s = spaces.status(l.thread)
		return if s == "working" or s == "waiting" or s == "connecting" or s == "approval" or s == "input" or s == "failed" then s :: string else "agent"
	end
	local function open()
		route.open_thread_link(id, space)
	end
	local box: { [any]: any } = {
		class = "space-thread",
		role = "button",
		label = function(): string
			local l = now()
			return `{l.thread.title}, {(said())}`
		end,
		focusable = true,
		w_full = true,
		shrink = 0,
		px = "$space.2",
		py = "$space.2",
		gap = "$space.3",
		items = "start",
		rounded = ROW_RADIUS,
		cursor = "pointer",
		hover = { bg = "$hover" },
		focus = control.ring,
		on_click = open,
		on_key = function(e: any): boolean?
			if (e.key == "Enter" or e.key == " ") and not (e.cmd or e.ctrl or e.alt) then
				open()
				return true
			end
			return nil
		end,
		ui.row {
			w = LEAD,
			h = LEAD,
			shrink = 0,
			items = "center",
			justify = "center",
			color = "$text.secondary",
			ui.presence(kind, function(k: string): Node
				if k == "agent" then
					return SessionRow.mark(function(): any
						return now().thread
					end, function(): boolean
						return not now().archived
					end)
				end
				return ui.div { color = `$pacific.status.{k}`, status.StatusIcon { kind = k :: any, size = 16 } }
			end),
		},
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$pacific.space.hair",
			ui.text {
				function(): string
					local title = now().thread.title
					return if title ~= "" then title else locale.s("shell.sidebar.session.new_session")
				end,
				literal = true,
				w_full = true,
				truncate = true,
				text_size = "$font.size.md",
				line_height = 18,
				color = function(): string
					return if now().archived then "$text.secondary" else "$text.primary"
				end,
			},
			ui.text {
				function(): string
					return (said())
				end,
				literal = true,
				w_full = true,
				truncate = true,
				text_size = "$font.size.sm",
				line_height = 16,
				color = function(): string
					local _, ink = said()
					return ink
				end,
			},
		},
		ui.presence(function(): string?
			local l = now()
			local pr = if l.outcome then l.outcome.pr else nil
			return if pr then `{pr.number}/{pr.state}` else nil
		end, function(): Node
			local pr = (now().outcome :: any).pr
			return ui.div {
				h = LEAD,
				justify = "center",
				cursor = "pointer",
				on_click = function(): boolean
					ui.invoke("open_url", pr.url)
					return true
				end,
				SessionRow.pr_badge({ number = pr.number, state = pr.state }),
			}
		end, { shrink = 0 }),
	}
	return ContextMenu {
		label = ui.t("ds.sidebar.session_actions"),
		ring = ROW_RADIUS,
		w_full = true,
		shrink = 0,
		items = function(): { any }?
			return if now().archived then stored_menu(id) else menu_of(id)
		end,
		ui.row(box),
	}
end

local function heading(key: string, count: () -> number): Node
	local function folded(): boolean
		return folds:get()[key] == true
	end
	local ink = if key == "needs" then "$warning" else "$text.secondary"
	return ui.row {
		class = "space-group",
		role = "button",
		expanded = function(): boolean
			return not folded()
		end,
		label = function(): string
			return `{locale.s(`spaces.panel.groups.{key}`)}, {count()}`
		end,
		focusable = true,
		w_full = true,
		h = 28,
		shrink = 0,
		px = "$space.2",
		gap = "$space.2",
		items = "center",
		rounded = ROW_RADIUS,
		color = ink,
		cursor = "pointer",
		focus = control.ring,
		on_click = function()
			flip(folds, key)
		end,
		on_key = function(e: any): boolean?
			if e.key == "Enter" or e.key == " " then
				flip(folds, key)
				return true
			end
			return nil
		end,
		ui.text { ui.t(`spaces.panel.groups.{key}`), shrink = 0, text_size = "$font.size.sm", weight = "$font.weight.medium" },
		ui.div {
			shrink = 0,
			color = "$text.tertiary",
			rotate = ui.tween(ui.computed(function(): number
				return if folded() then -90 else 0
			end), { duration = 160, ease = "out(3)" }),
			Icon { name = "alt-arrow-down", size = 12 },
		},
		ui.div { grow = 1, h = 1, bg = "$border.subtle" },
		ui.text {
			function(): string
				return tostring(count())
			end,
			literal = true,
			shrink = 0,
			text_size = "$font.size.sm",
			color = "$text.tertiary",
			tabular = true,
		},
	}
end

local function show_all(key: string, n: () -> number): Node
	local function all(): boolean
		return whole:get()[key] == true
	end
	return ui.show(function(): boolean
		return n() > FIRST
	end, ui.row {
		class = "space-show-all",
		role = "button",
		focusable = true,
		label = function(): string
			return if all() then locale.s("spaces.panel.show_less") else locale.s("spaces.panel.show_all", { n = n() })
		end,
		w_full = true,
		h = 28,
		shrink = 0,
		px = "$space.2",
		gap = "$space.3",
		items = "center",
		rounded = ROW_RADIUS,
		cursor = "pointer",
		color = "$text.tertiary",
		hover = { bg = "$hover", color = "$text.primary" },
		focus = control.ring,
		on_click = function()
			flip(whole, key)
		end,
		ui.div { w = LEAD, shrink = 0 },
		ui.text {
			function(): string
				return if all() then locale.s("spaces.panel.show_less") else locale.s("spaces.panel.show_all", { n = n() })
			end,
			literal = true,
			text_size = "$font.size.sm",
		},
	})
end

local function firsts(list: { any }, all: boolean): { any }
	return if all or #list <= FIRST then list else { table.unpack(list, 1, FIRST) }
end

local function group(id: string, key: spaces.Group, lines: () -> { Line }): Node
	local slot = `{id}/{key}`
	local function count(): number
		return #lines()
	end
	return ui.show(function(): boolean
		return count() > 0
	end, ui.column {
		id = `space-{key}`,
		role = "group",
		w_full = true,
		gap = "$space.1",
		heading(key, count),
		ui.show(function(): boolean
			return folds:get()[key] ~= true
		end, ui.column {
			w_full = true,
			ui.each(ui.computed(function(): { Line }
				return firsts(lines(), whole:get()[slot] == true)
			end), function(_: Line, _i: number, now: State<Line>): Node
				return thread_row(id, function(): Line
					return now:get()
				end)
			end, {
				key = function(l: Line): string
					return l.id
				end,
				w_full = true,
			}),
			show_all(slot, count),
		}),
	})
end

local function chart(now: () -> spaces.Chart): Node
	local function legend(key: string, ink: string, line: boolean?): Node
		return ui.row {
			gap = "$space.1",
			items = "center",
			h = 16,
			ui.div { w = 8, h = if line then 2 else 8, shrink = 0, rounded = "$radius.sm", bg = ink },
			ui.text {
				function(): string
					return tostring((now() :: any)[key])
				end,
				literal = true,
				text_size = "$font.size.xs",
				weight = "$font.weight.medium",
				color = "$text.primary",
				tabular = true,
			},
			ui.text { ui.t(`spaces.panel.{key}`), text_size = "$font.size.xs", color = "$text.tertiary", truncate = true, min_w = 0 },
		}
	end
	return ui.row {
		id = "space-chart",
		role = "img",
		label = function(): string
			local c = now()
			return locale.s("spaces.panel.chart", { shipped = c.shipped, archived = c.archived, open = c.open })
		end,
		w_full = true,
		px = "$space.2",
		gap = "$space.4",
		items = "center",
		ui.canvas {
			grow = 1,
			min_w = 0,
			h = CHART_H,
			draw = function(c: any, w: number, h: number)
				local days = now().days
				local most_done, most_open = 1, 1
				for _, d in days do
					most_done = math.max(most_done, d.shipped + d.archived)
					most_open = math.max(most_open, d.open)
				end
				local base = h - 1
				local step = w / math.max(#days, 1)
				local bar = math.max(2, math.min(6, step - 2))
				local tall = base - 4
				c:rect(0, base, w, 1, "$border.subtle")
				for i, d in days do
					local x = (i - 0.5) * step - bar / 2
					local shipped = d.shipped / most_done * tall * 0.8
					local archived = d.archived / most_done * tall * 0.8
					if archived > 0 then
						c:rect(x, base - shipped - archived, bar, archived, "$text.disabled", 1)
					end
					if shipped > 0 then
						c:rect(x, base - shipped, bar, shipped, "$success", 1)
					end
				end
				local p = ui.path()
				for i, d in days do
					local x, y = (i - 0.5) * step, base - d.open / most_open * tall
					if i == 1 then
						p:move(x, y)
					else
						p:line(x, y)
					end
				end
				if #days > 1 then
					c:stroke(p, "$text.secondary", 1.5, { join = "round", cap = "round" })
				end
			end,
		},
		ui.column {
			w = LEGEND_W,
			shrink = 0,
			legend("shipped", "$success"),
			legend("archived", "$text.disabled"),
			legend("open", "$text.secondary", true),
		},
	}
end

local function artifacts_of(id: string): { any }
	return newest(spaces.artifacts(id) :: any, function(a: any): number
		return a.at or 0
	end)
end

local function artifact_row(id: string, now: () -> any): Node
	local function open()
		local panel = boundary.load("@app/screens/panel")
		if panel then
			panel.open_artifact(id, now())
		end
	end
	return ui.row {
		class = "space-artifact",
		role = "button",
		label = function(): string
			return now().title
		end,
		focusable = true,
		w_full = true,
		h = 32,
		shrink = 0,
		px = "$space.2",
		gap = "$space.3",
		items = "center",
		rounded = ROW_RADIUS,
		cursor = "pointer",
		hover = { bg = "$hover" },
		focus = control.ring,
		on_click = open,
		on_key = function(e: any): boolean?
			if e.key == "Enter" or e.key == " " then
				open()
				return true
			end
			return nil
		end,
		ui.row { w = LEAD, shrink = 0, justify = "center", color = "$text.tertiary", Icon { name = "document", size = 16 } },
		ui.text {
			function(): string
				return now().title
			end,
			literal = true,
			grow = 1,
			min_w = 0,
			truncate = true,
			text_size = "$font.size.md",
		},
		SessionRow.hint(function(): string
			local at = now().at
			return if at then locale.ago_short(status.since(at)) else ""
		end),
	}
end

local function artifacts(id: string): Node
	local slot = `{id}/artifacts`
	local function count(): number
		return #artifacts_of(id)
	end
	return ui.show(function(): boolean
		return count() > 0
	end, ui.column {
		id = "space-artifacts",
		role = "group",
		w_full = true,
		gap = "$space.1",
		heading("artifacts", count),
		ui.show(function(): boolean
			return folds:get().artifacts ~= true
		end, ui.column {
			w_full = true,
			ui.each(ui.computed(function(): { any }
				return firsts(artifacts_of(id), whole:get()[slot] == true)
			end), function(_: any, _i: number, now: State<any>): Node
				return artifact_row(id, function(): any
					return now:get()
				end)
			end, {
				key = function(a: any): string
					return a.id
				end,
				w_full = true,
			}),
			show_all(slot, count),
		}),
	})
end

local function head(id: string): Node
	local function space(): any
		return spaces.get(id)
	end
	local function goal(): string
		local c = space()
		return (if c then c.goal else nil) or ""
	end
	local dots = ui.ref()
	return ui.column {
		id = "space-head",
		w_full = true,
		px = "$space.2",
		gap = "$space.1",
		ui.row {
			w_full = true,
			gap = "$space.2",
			items = "center",
			ui.text {
				function(): string
					local c = space()
					return if c then c.title else ""
				end,
				literal = true,
				grow = 1,
				min_w = 0,
				truncate = true,
				text_size = "$font.size.lg",
				weight = "$font.weight.semibold",
			},
			ui.div {
				ref = dots,
				shrink = 0,
				IconButton {
					icon = "more-horizontal",
					label = ui.t("spaces.panel.options"),
					tooltip = locale.s("spaces.panel.options"),
					size = "sm",
					tone = "quiet",
					on_click = function()
						local at = dots:peek()
						if at then
							MenuAt.show({ x = at.x or 0, y = (at.y or 0) + (at.height or 0) } :: any, menu_of(id))
						end
					end,
				},
			},
		},
		ui.show(
			function(): boolean
				return goal() ~= ""
			end,
			ui.text { goal, literal = true, w_full = true, wrap = true, selectable = true, text_size = "$font.size.md", line_height = 20, color = "$text.secondary" },
			ds.Link {
				ui.t("spaces.panel.add_goal") :: any,
				tone = "quiet",
				size = "sm",
				on_click = function()
					require("@app/screens/spaces/form").edit_goal(id)
				end,
			}
		),
	}
end

local function threads(id: string): Node
	local function lines(key: spaces.Group): () -> { Line }
		local made = ui.computed(function(): { Line }
			local found = spaces.outcomes(id)
			local out: { Line } = {}
			if key == "archived" then
				for _, c in newest(spaces.stored(id), function(c: any): number
					return c.archived_at or c.updated
				end) do
					table.insert(out, { id = c.id, thread = c, outcome = found[c.id], archived = true })
				end
				return out
			end
			for _, c in newest(spaces.threads(id), function(c: any): number
				return c.updated
			end) do
				if spaces.group(c) == key then
					table.insert(out, { id = c.id, thread = c, outcome = found[c.id], archived = false })
				end
			end
			return out
		end)
		return function(): { Line }
			return made:get()
		end
	end
	local rows: { [any]: any } = { w_full = true, gap = "$space.4" }
	for _, key in spaces.GROUPS do
		table.insert(rows, group(id, key, lines(key)))
	end
	local month = ui.computed(function(): spaces.Chart
		return spaces.chart(spaces.threads(id), spaces.stored(id), spaces.outcomes(id), os.time())
	end)
	return ui.show(
		function(): boolean
			return #spaces.threads(id) + #spaces.stored(id) > 0
		end,
		ui.column {
			w_full = true,
			gap = "$space.5",
			chart(function(): spaces.Chart
				return month:get()
			end),
			ui.column(rows),
		},
		ds.EmptyState {
			title = ui.t("spaces.empty.title") :: any,
			body = ui.t("spaces.empty.body") :: any,
			size = "sm",
		}
	)
end

M.Page = ui.component(function(props: { space: string, showing: () -> boolean, open: Node? }): Node
	local id = props.space
	local asked = ""
	local beat = ui.use_state(0)
	ui.effect(function()
		beat:get()
		if not props.showing() then
			return
		end
		ui.after(LOOK_EVERY, function()
			beat:set(beat:peek() + 1)
		end)
	end)
	ui.effect(function()
		local n = beat:get()
		if not props.showing() then
			return
		end
		local parts: { string } = { tostring(n) }
		for _, list in { spaces.threads(id), spaces.stored(id) } do
			for _, c in list do
				table.insert(parts, `{c.id}:{c.turn or ""}:{c.branch or ""}`)
			end
		end
		local key = table.concat(parts, "|")
		if key ~= asked and #parts > 1 then
			asked = key
			spaces.look(id)
		end
	end)
	return ui.column {
		id = "space-panel",
		role = "group",
		label = ui.t("spaces.panel.label"),
		w_full = true,
		gap = "$space.5",
		head(id),
		threads(id),
		artifacts(id),
		props.open,
	}
end)

return M
