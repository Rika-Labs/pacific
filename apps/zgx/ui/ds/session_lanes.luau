--!strict

local Badge = require("@self/badge")
local Icon = require("@self/icon")
local material = require("@self/material")
local IconButton = require("@self/icon_button").IconButton
local Mark = require("@self/mark")
local control = require("@self/control")
local status = require("@self/status")
local locale = require("@self/locale")

export type Isolation = "shared" | "worktree" | "cloud"
export type Child = {
	id: string,
	title: string,
	status: string?,
	agent: string?,
	updated: number?,
	depth: number?,
	tree_path: string?,
	isolation: Isolation?,
	draft: boolean?,
	progress_note: string?,
	board_claims: number?,
	artifact_count: number?,
}
export type Sub = {
	ref: string,
	title: string,
	status: string?,
	agent: string?,
	at: number?,
	depth: number?,
	tree_path: string?,
	isolation: Isolation?,
	draft: boolean?,
	progress_note: string?,
	board_claims: number?,
	artifact_count: number?,
}
export type Props = {
	session: () -> string?,
	side: () -> { Child },
	subagents: () -> { Sub },
	on_new: () -> (),
	on_fork: () -> (),
	on_open_side: (child: Child) -> (),
	on_open_subagent: (sub: Sub) -> (),
	on_open_board: (() -> ())?,
	on_open_artifacts: (() -> ())?,
	board_claims: (() -> number)?,
	artifact_count: (() -> number)?,
	w: number?,
}

local FIRST, PAGE = 8, 10
local INDENT = 10
local MAX_DEPTH = 4
local CARD_RADIUS = "$radius.xl"
local INSET = "$space.1"

local function row_radius(): any
	return ui.raw(control.nest(CARD_RADIUS, 1, INSET), "a row's corner, nested in the card's")
end

local function clamp_depth(d: number?): number
	if d == nil or not (d > 0) then
		return 0
	end
	return math.min(math.floor(d), MAX_DEPTH)
end

local function mark(kind: () -> string?, draft: (() -> boolean?)?): Node
	return ui.switch(function(): string
		if draft and draft() then
			return "draft"
		end
		local k = kind()
		return if k == "draft"
			then "draft"
			elseif k == "working" or k == "running"
			then "working"
			elseif k == "done"
			then "done"
			else "dot"
	end, {
		working = status.StatusIcon { kind = "working", size = 14 },
		done = status.StatusIcon { kind = "done", size = 14 },
		draft = ui.div { w = 14, h = 14, items = "center", justify = "center", color = "$text.tertiary", Icon { name = "pen-new-square", size = 14 } },
		dot = ui.row { w = 14, h = 14, items = "center", justify = "center", ui.div { w = 5, h = 5, rounded = "$radius.full", bg = "$text.tertiary" } },
	})
end

local function lane(props: {
	label: () -> string,
	name: () -> string,
	kind: () -> string?,
	agent: () -> string?,
	at: () -> number?,
	depth: (() -> number?)?,
	tree_path: (() -> string?)?,
	isolation: (() -> Isolation?)?,
	draft: (() -> boolean?)?,
	progress_note: (() -> string?)?,
	fallback_icon: Icon.Name,
	on_click: () -> (),
}): Node
	local hovered = ui.use_state(false)
	local function is_draft(): boolean
		return (props.draft ~= nil and props.draft() == true) or props.kind() == "draft"
	end
	local function note_text(): string?
		if not props.progress_note then
			return nil
		end
		local n = props.progress_note()
		if n == nil or string.match(n, "%S") == nil then
			return nil
		end
		return string.match(n, "^%s*(.-)%s*$")
	end
	local function isolation_label(): string
		local iso = if props.isolation then props.isolation() else nil
		if iso == "cloud" then
			return locale.s("ds.session_lanes.isolation.cloud")
		elseif iso == "worktree" then
			return locale.s("ds.session_lanes.isolation.worktree")
		end
		return ""
	end
	return ui.button {
		label = props.label,
		relative = true,
		w_full = true,
		min_h = 30,
		pl = function(): any
			local d = if props.depth then clamp_depth(props.depth()) else 0
			return if d > 0 then ui.raw(8 + d * INDENT, "nested lane indent") else "$space.2"
		end,
		pr = "$space.2",
		py = function(): any
			return if note_text() then "$space.1" else 0
		end,
		gap = "$space.2",
		items = "center",
		rounded = row_radius(),
		bg = function(): string
			return if hovered:get() then "$hover" else "#00000000"
		end,
		hover = {},
		active = {},
		on_hover = function(inside: boolean)
			hovered:set(inside)
		end,
		on_click = props.on_click,
		ui.show(function(): boolean
			if not props.depth then
				return false
			end
			return clamp_depth(props.depth()) > 0
		end, ui.div {
			absolute = true,
			left = function(): number
				local d = if props.depth then clamp_depth(props.depth()) else 0
				return math.max(4, d * INDENT + 1)
			end,
			top = 4,
			bottom = 4,
			w = 1,
			bg = "$pacific.tree",
			pointer_events = "none",
		}),
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$pacific.space.hair",
			ui.row {
				w_full = true,
				min_w = 0,
				gap = "$space.2",
				items = "center",
				mark(props.kind, props.draft),
				ui.show(function(): boolean
					if not props.tree_path then
						return false
					end
					local p = props.tree_path()
					return p ~= nil and p ~= ""
				end, Badge.Badge {
					function(): string
						return if props.tree_path then props.tree_path() or "" else ""
					end,
					tone = "neutral",
					size = "sm",
					mono = true,
					tabular = true,
					max_w = 56,
				}),
				ui.switch(function(): string
					return if props.agent() then "mark" else "icon"
				end, {
					mark = Mark {
						name = function(): any
							return props.agent() or "claude"
						end,
						size = 14,
						bare = true,
					},
					icon = ui.div { color = "$text.tertiary", Icon { name = props.fallback_icon, size = 14 } },
				}),
				ui.text {
					props.name,
					literal = true,
					grow = 1,
					min_w = 0,
					truncate = true,
					text_size = "$font.size.sm",
					color = function(): string
						return if is_draft() then "$text.secondary" else "$text.primary"
					end,
				},
				ui.show(function(): boolean
					if not props.isolation then
						return false
					end
					local iso = props.isolation()
					return iso == "worktree" or iso == "cloud"
				end, Badge.Badge {
					icon = function(): Icon.Name
						local iso = if props.isolation then props.isolation() else nil
						return if iso == "cloud" then "cloud" else "worktree"
					end,
					tooltip = isolation_label,
					label = isolation_label,
					tone = "neutral",
					size = "sm",
				}),
				ui.text {
					function(): string
						if is_draft() then
							return locale.s("ds.session_lanes.draft")
						end
						local at = props.at()
						return if at then status.ago(status.since(at)) else ""
					end,
					shrink = 0,
					tabular = true,
					text_size = "$font.size.xs",
					color = "$text.tertiary",
				},
			},
			ui.show(function(): boolean
				return note_text() ~= nil
			end, ui.text {
				function(): string
					return note_text() or ""
				end,
				literal = true,
				pl = ui.raw(22, "aligned under the lane title"),
				w_full = true,
				truncate = true,
				text_size = "$font.size.xs",
				color = "$text.tertiary",
			}),
		},
	}
end

local function quick_action(icon: Icon.Name, words: Message, label: Message, count: () -> number, on_click: () -> ()): Node
	local hovered = ui.use_state(false)
	return ui.button {
		label = label,
		grow = 1,
		basis = 0,
		min_w = 0,
		h = 26,
		px = "$space.2",
		gap = "$space.1",
		items = "center",
		justify = "center",
		rounded = row_radius(),
		color = "$text.secondary",
		bg = function(): string
			return if hovered:get() then "$hover" else "#00000000"
		end,
		hover = {},
		active = {},
		on_hover = function(inside: boolean)
			hovered:set(inside)
		end,
		on_click = on_click,
		Icon { name = icon, size = 13 },
		ui.text { words, truncate = true, text_size = "$font.size.xs", weight = "$font.weight.medium" },
		ui.show(function(): boolean
			return count() > 0
		end, Badge.Badge {
			function(): string
				return tostring(count())
			end,
			tone = "neutral",
			size = "sm",
			shape = "pill",
			tabular = true,
		}),
	}
end

local function action(icon: Icon.Name, words: Message, on_click: () -> ()): Node
	local hovered = ui.use_state(false)
	return ui.button {
		label = words,
		w_full = true,
		h = 30,
		px = "$space.2",
		gap = "$space.2",
		items = "center",
		rounded = row_radius(),
		color = "$text.secondary",
		bg = function(): string
			return if hovered:get() then "$hover" else "#00000000"
		end,
		hover = {},
		active = {},
		on_hover = function(inside: boolean)
			hovered:set(inside)
		end,
		on_click = on_click,
		Icon { name = icon, size = 14 },
		ui.text { words, text_size = "$font.size.sm" },
	}
end

local function heading(words: Message, trail: Node?): Node
	local items: { any } = {
		w_full = true,
		h = 28,
		px = "$space.2",
		items = "center",
		ui.text { words, grow = 1, text_size = "$font.size.xs", weight = "$font.weight.medium", color = "$text.tertiary" },
	}
	if trail then
		table.insert(items, trail)
	end
	return ui.row(items)
end

return ui.component(function(props: Props): Node
	local side_shown = ui.use_state(FIRST)
	local subs_shown = ui.use_state(FIRST)
	local finished_open = ui.use_state(false)
	ui.effect(function()
		props.session()
		side_shown:set(FIRST)
		subs_shown:set(FIRST)
		finished_open:set(false)
	end)

	local side = ui.computed(function(): { Child }
		local all = props.side()
		local out = {}
		for i = 1, math.min(#all, side_shown:get()) do
			table.insert(out, all[i])
		end
		return out
	end)
	local split = ui.computed(function(): { active: { Sub }, finished: { Sub } }
		local running, quiet, finished = {}, {}, {}
		for _, s in props.subagents() do
			if s.status == "running" then
				table.insert(running, s)
			elseif s.status == "done" or s.status == "failed" then
				table.insert(finished, 1, s)
			else
				table.insert(quiet, s)
			end
		end
		for _, s in quiet do
			table.insert(running, s)
		end
		return { active = running, finished = finished }
	end)
	local active = ui.computed(function(): { Sub }
		local all = split:get().active
		local out = {}
		for i = 1, math.min(#all, subs_shown:get()) do
			table.insert(out, all[i])
		end
		return out
	end)
	local finished = ui.computed(function(): { Sub }
		return if finished_open:get() then split:get().finished else {}
	end)

	-- Fallback when tree-wide totals are not provided: keep active claims scoped
	-- to side chats and active (non-finished) subagents, while keeping artifact
	-- counts cumulative across side chats and all subagents (active + finished).
	local total_claims = ui.computed(function(): number
		if props.board_claims then
			return props.board_claims()
		end
		local total = 0
		for _, c in props.side() do
			total += c.board_claims or 0
		end
		for _, s in split:get().active do
			total += s.board_claims or 0
		end
		return total
	end)
	local total_artifacts = ui.computed(function(): number
		if props.artifact_count then
			return props.artifact_count()
		end
		local total = 0
		for _, c in props.side() do
			total += c.artifact_count or 0
		end
		for _, s in props.subagents() do
			total += s.artifact_count or 0
		end
		return total
	end)

	local function side_row(_c: Child, _i: number, now: State<any>): Node
		return lane {
			label = function(): string
				return locale.s("ds.session_lanes.open_side", { title = now:get().title })
			end,
			name = function(): string
				return now:get().title
			end,
			kind = function(): string?
				return now:get().status
			end,
			agent = function(): string?
				return now:get().agent
			end,
			at = function(): number?
				return now:get().updated
			end,
			depth = function(): number?
				return now:get().depth
			end,
			tree_path = function(): string?
				return now:get().tree_path
			end,
			isolation = function(): Isolation?
				return now:get().isolation
			end,
			draft = function(): boolean?
				return now:get().draft
			end,
			progress_note = function(): string?
				return now:get().progress_note
			end,
			fallback_icon = "side-thread",
			on_click = function()
				props.on_open_side(now:peek())
			end,
		}
	end
	local function sub_row(_s: Sub, _i: number, now: State<any>): Node
		return lane {
			label = function(): string
				return locale.s("ds.session_lanes.open_subagent", { title = now:get().title })
			end,
			name = function(): string
				return now:get().title
			end,
			kind = function(): string?
				return now:get().status
			end,
			agent = function(): string?
				return now:get().agent
			end,
			at = function(): number?
				return now:get().at
			end,
			depth = function(): number?
				return now:get().depth
			end,
			tree_path = function(): string?
				return now:get().tree_path
			end,
			isolation = function(): Isolation?
				return now:get().isolation
			end,
			draft = function(): boolean?
				return now:get().draft
			end,
			progress_note = function(): string?
				return now:get().progress_note
			end,
			fallback_icon = "side-thread",
			on_click = function()
				props.on_open_subagent(now:peek())
			end,
		}
	end
	local function by_id(c: Child): string
		return c.id
	end
	local function by_ref(s: Sub): string
		return s.ref
	end

	local function show_more(shown: State<number>, total: () -> number): Node
		return ui.show(function(): boolean
			return total() > shown:get()
		end, ui.row {
			w_full = true,
			ui.button {
				label = function(): string
					return locale.s("ds.session_lanes.show_more", { n = math.min(total() - shown:get(), PAGE) })
				end,
				w_full = true,
				h = 28,
				px = "$space.2",
				items = "center",
				rounded = row_radius(),
				bg = "#00000000",
				hover = { bg = "$hover" },
				on_click = function()
					shown:set(shown:peek() + PAGE)
				end,
				ui.text {
					function(): string
						return locale.s("ds.session_lanes.show_more", { n = math.min(total() - shown:get(), PAGE) })
					end,
					text_size = "$font.size.sm",
					color = "$text.secondary",
				},
			},
		})
	end

	local on_board = props.on_open_board
	local on_artifacts = props.on_open_artifacts
	local quick_row: Node? = nil
	if on_board or on_artifacts then
		local quick_items: { any } = {
			w_full = true,
			gap = "$space.1",
			items = "center",
		}
		if on_board then
			table.insert(
				quick_items,
				quick_action(
					"checklist",
					locale.t("ds.session_lanes.board"),
					locale.t("ds.session_lanes.open_board"),
					function(): number
						return total_claims:get()
					end,
					on_board
				)
			)
		end
		if on_artifacts then
			table.insert(
				quick_items,
				quick_action(
					"folder-with-files",
					locale.t("ds.session_lanes.artifacts"),
					locale.t("ds.session_lanes.open_artifacts"),
					function(): number
						return total_artifacts:get()
					end,
					on_artifacts
				)
			)
		end
		quick_row = ui.row(quick_items)
	end

	local root: { any } = {
		id = "session-lanes",
		w = props.w or 280,
		p = INSET,
		gap = "$pacific.list.gap",
		rounded = CARD_RADIUS,
		border = 1,
		border_color = "$pacific.settings.edge",
		bg = material.pick("$pacific.menu.tint", "$pacific.settings.card"),
	}
	table.insert(
		root,
		heading(
			locale.t("ds.session_lanes.side_threads"),
			ui.show(function(): boolean
				return #props.side() > 0
			end, ui.row {
				gap = "$pacific.space.hair",
				IconButton { icon = "plus", label = locale.t("ds.session_lanes.new_side"), tooltip = locale.s("ds.session_lanes.new_side"), size = "sm", tone = "quiet", on_click = props.on_new },
				IconButton { icon = "git-branch", label = locale.t("ds.session_lanes.fork"), tooltip = locale.s("ds.session_lanes.fork"), size = "sm", tone = "quiet", on_click = props.on_fork },
			})
		)
	)
	if quick_row then
		table.insert(root, quick_row)
	end
	table.insert(
		root,
		ui.show(function(): boolean
			return #props.side() == 0
		end, ui.column {
			w_full = true,
			gap = "$pacific.list.gap",
			action("plus", locale.t("ds.session_lanes.new_side"), props.on_new),
			action("git-branch", locale.t("ds.session_lanes.fork"), props.on_fork),
		})
	)
	table.insert(root, ui.column { w_full = true, gap = "$pacific.list.gap", ui.each(side, side_row, { key = by_id, w_full = true }) })
	table.insert(
		root,
		show_more(side_shown, function(): number
			return #props.side()
		end)
	)
	table.insert(
		root,
		ui.show(function(): boolean
			local s = split:get()
			return #s.active + #s.finished > 0
		end, ui.column {
			w_full = true,
			gap = "$pacific.list.gap",
			ui.div { w_full = true, h = 1, my = "$space.1", bg = "$pacific.settings.rule" },
			heading(locale.t("ds.session_lanes.subagents")),
			ui.column { w_full = true, gap = "$pacific.list.gap", ui.each(active, sub_row, { key = by_ref, w_full = true }) },
			show_more(subs_shown, function(): number
				return #split:get().active
			end),
			ui.show(function(): boolean
				return #split:get().finished > 0
			end, ui.button {
				label = function(): string
					local n = #split:get().finished
					return locale.s(if finished_open:get() then "ds.session_lanes.collapse_finished" else "ds.session_lanes.expand_finished", { n = n })
				end,
				expanded = function(): boolean
					return finished_open:get()
				end,
				w_full = true,
				h = 28,
				px = "$space.2",
				gap = "$space.2",
				items = "center",
				rounded = row_radius(),
				bg = "#00000000",
				hover = { bg = "$hover" },
				on_click = function()
					finished_open:set(not finished_open:peek())
				end,
				ui.div {
					color = "$text.tertiary",
					rotate = ui.spring(finished_open, { from = 0, to = 90, stiffness = 380, damping = 30 }),
					Icon { name = "alt-arrow-right", size = 14 },
				},
				ui.text {
					function(): string
						return locale.s("ds.session_lanes.finished", { n = #split:get().finished })
					end,
					text_size = "$font.size.sm",
					color = "$text.secondary",
				},
			}),
			ui.column { w_full = true, gap = "$pacific.list.gap", ui.each(finished, sub_row, { key = by_ref, w_full = true }) },
		})
	)
	return ui.column(root)
end)
