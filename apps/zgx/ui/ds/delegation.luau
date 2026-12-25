--!strict

local Badge = require("@self/badge")
local Icon = require("@self/icon")
local FadeText = require("@self/fade_text")
local Mark = require("@self/mark")
local control = require("@self/control")
local locale = require("@self/locale")
local motion = require("@self/motion")
local status = require("@self/status")
local tree_line = require("@self/tree_line")

local M = {}

export type Isolation = "shared" | "worktree" | "cloud"
export type Standing = "working" | "connecting" | "waiting" | "input" | "approval" | "failed" | "stopped" | "done" | "gone" | "draft"
export type Row = {
	id: string,
	title: string,
	agent: Mark.Name?,
	state: Standing,
	detail: string?,
	wordless: boolean?,
	thread: string?,
	depth: number?,
	tree_path: string?,
	isolation: Isolation?,
	progress_note: string?,
	cost_label: string?,
}
export type Props = {
	key: string,
	hook: string?,
	class: string?,
	said: () -> string,
	note: (() -> string?)?,
	rows: () -> { Row },
	on_open: ((thread: string, title: string) -> ())?,
}

local T = tree_line.TREE
local ROW, HEADER, GLYPH = T.row, T.header, T.glyph
local PRESS = T.tip
local INDENT = 12
local MAX_DEPTH = 4
local FOLDED = ui.state("delegation_folded", {} :: { [string]: boolean })
local FOLD = 200
local ENTER: any = { opacity = { 0, 1 }, y = { -6, 0 }, duration = 360, ease = "outExpo" }

local WORDS: { [string]: { key: string, ink: string } } = {
	approval = { key = "ds.transcript.delegated.needs_approval", ink = "$pacific.status.approval" },
	input = { key = "ds.transcript.delegated.asks", ink = "$pacific.status.input" },
	failed = { key = "ds.transcript.delegated.failed", ink = "$pacific.status.failed" },
	stopped = { key = "ds.transcript.delegated.stopped", ink = "$text.tertiary" },
	draft = { key = "ds.transcript.delegated.draft", ink = "$text.tertiary" },
}

local function depth_of(r: Row): number
	local d = r.depth
	if d == nil or not (d > 0) then
		return 0
	end
	return math.min(math.floor(d), MAX_DEPTH)
end

local function row_key(r: Row): string
	return `{r.id}:{r.thread or ""}:{depth_of(r)}`
end

local function has_below(all: { Row }, idx: number, level: number): boolean
	for j = idx + 1, #all do
		local dj = depth_of(all[j])
		if dj < level then
			return false
		elseif dj == level then
			return true
		end
	end
	return false
end

local function detail_of(r: Row): string?
	if r.detail ~= nil and string.match(r.detail, "%S") ~= nil then
		return string.match(r.detail, "^%s*(.-)%s*$")
	end
	if r.progress_note ~= nil and string.match(r.progress_note, "%S") ~= nil then
		return string.match(r.progress_note, "^%s*(.-)%s*$")
	end
	return nil
end

local function has_cost(r: Row): boolean
	return r.cost_label ~= nil and r.cost_label ~= ""
end

local function marked(r: Row): string
	local s = r.state
	if s == "working" or s == "waiting" or s == "connecting" then
		return "working"
	elseif s == "input" or s == "approval" or s == "failed" then
		return s
	elseif s == "stopped" then
		return "stopped"
	elseif s == "draft" then
		return "draft"
	end
	return `by:{r.agent or ""}`
end

local function mark(now: () -> Row): Node
	return ui.div {
		relative = true,
		w = GLYPH,
		h = GLYPH,
		shrink = 0,
		ui.presence(function(): string
			return marked(now())
		end, function(kind: string): Node
			local inside: Node
			if kind == "stopped" then
				inside = ui.div { color = "$text.tertiary", Icon { name = "close-circle", size = GLYPH } }
			elseif kind == "draft" then
				inside = ui.div { color = "$text.tertiary", Icon { name = "pen-new-square", size = GLYPH } }
			elseif string.sub(kind, 1, 3) == "by:" then
				local name = string.sub(kind, 4)
				inside = ui.div {
					color = "$text.secondary",
					if name ~= "" then Mark { name = name :: any, size = GLYPH, bare = true } else Icon { name = "side-thread", size = GLYPH },
				}
			else
				inside = status.StatusIcon { kind = kind :: any, size = GLYPH }
			end
			return ui.div { absolute = true, left = 0, top = 0, w = GLYPH, h = GLYPH, items = "center", justify = "center", inside }
		end, {
			enter = motion.transition { opacity = { 0, 1 }, scale = { 0.7, 1 }, duration = motion.BASE, ease = "outCubic" },
			exit = motion.transition { opacity = 0, scale = 0.7, duration = motion.FADE, ease = "outCubic" },
		}),
	}
end

local function row(now: () -> Row, below_at: (level: number) -> boolean, on_open: ((thread: string, title: string) -> ())?): Node
	local r = now()
	local depth = depth_of(r)
	local indent = depth * INDENT
	local opens = r.thread ~= nil and on_open ~= nil
	local inside: { [any]: any } = {
		ml = ui.raw(PRESS + indent, "past the tree's branch"),
		grow = 1,
		min_w = 0,
		h = ROW,
		pl = ui.raw(T.glyph_left - PRESS, "its mark where a tool's glyph is"),
		pr = "$space.2",
		gap = "$space.2",
		items = "center",
		rounded = "$radius.md",
		bg = "#00000000",
		overflow = "hidden",
		selectable = false,
		mark(now),
		ui.show(
			function(): boolean
				local p = now().tree_path
				return p ~= nil and p ~= ""
			end,
			Badge.Badge {
				function(): string
					return now().tree_path or ""
				end,
				tone = "neutral",
				size = "sm",
				mono = true,
				tabular = true,
				max_w = 64,
			}
		),
		FadeText {
			function(): string
				return now().title
			end,
			literal = true,
			shrink = 1,
			min_w = 48,
			text_size = "$font.size.sm",
			color = function(): string
				local s = now().state
				return if s == "stopped" or s == "gone" or s == "draft" then "$text.secondary" else "$text.primary"
			end,
		},
		ui.show(
			function(): boolean
				local iso = now().isolation
				return iso == "worktree" or iso == "cloud"
			end,
			Badge.Badge {
				function(): string
					local iso = now().isolation
					if iso == "worktree" then
						return locale.s("ds.transcript.delegated.isolation.worktree")
					elseif iso == "cloud" then
						return locale.s("ds.transcript.delegated.isolation.cloud")
					end
					return ""
				end,
				icon = function(): Icon.Name
					return if now().isolation == "cloud" then "cloud" else "worktree"
				end,
				tone = "neutral",
				size = "sm",
			}
		),
		ui.show(
			function(): boolean
				return WORDS[now().state] ~= nil and not now().wordless
			end,
			ui.text {
				function(): string
					local word = WORDS[now().state]
					return if word then locale.s(word.key) else ""
				end,
				shrink = 0,
				text_size = "$font.size.sm",
				color = function(): string
					local word = WORDS[now().state]
					return if word then word.ink else "$text.tertiary"
				end,
			}
		),
		ui.show(
			function(): boolean
				return detail_of(now()) ~= nil
			end,
			FadeText {
				function(): string
					return detail_of(now()) or ""
				end,
				literal = true,
				grow = 1,
				basis = 0,
				min_w = 0,
				text_size = "$font.size.sm",
				color = "$text.tertiary",
			}
		),
		ui.show(
			function(): boolean
				return detail_of(now()) == nil and has_cost(now())
			end,
			ui.div { grow = 1 }
		),
		ui.show(
			function(): boolean
				return has_cost(now())
			end,
			Badge.Badge {
				function(): string
					return now().cost_label or ""
				end,
				tone = "neutral",
				size = "sm",
				mono = true,
				tabular = true,
			}
		),
	}
	if opens then
		inside.label = function(): string
			return locale.s("ds.transcript.delegated.open_thread", { title = now().title })
		end
		inside.hover = { bg = "$hover" }
		inside.active = { bg = "$pressed" }
		inside.focus = control.ring
		inside.cursor = "pointer"
		inside.on_click = function()
			local n = now()
			if n.thread and on_open then
				on_open(n.thread, n.title)
			end
		end
	end
	return ui.row {
		w_full = true,
		relative = true,
		h = ROW,
		items = "center",
		ui.canvas {
			absolute = true,
			left = 0,
			top = 0,
			bottom = 0,
			w = indent + T.tip + 1,
			pointer_events = "none",
			draw = function(c: any, _: number, h: number)
				for level = 0, depth - 1 do
					if below_at(level) then
						c:fill(tree_line.trunk(T.trunk + level * INDENT, h), "$pacific.tree")
					end
				end
				c:fill(tree_line.branch { x = T.trunk + indent, mid = ROW / 2, tip = T.tip + indent, h = h, bend = T.bend, on = below_at(depth) }, "$pacific.tree")
			end,
		},
		if opens then ui.button(inside) else ui.row(inside),
	}
end

M.Delegation = ui.component(function(props: Props): Node
	local key = props.key
	local rows = ui.computed(props.rows)
	local row_indices = ui.computed(function(): { [string]: number }
		local map: { [string]: number } = {}
		for j, item in rows:get() do
			map[row_key(item)] = j
		end
		return map
	end)
	local open = ui.computed(function(): boolean
		return FOLDED:get()[key] ~= true
	end)
	local mounted = ui.use_state(open:peek())
	local folding: (() -> ())? = nil
	ui.effect(function()
		local on = open:get()
		if folding then
			folding()
			folding = nil
		end
		if on then
			mounted:set(true)
		elseif mounted:peek() then
			folding = ui.after(FOLD, function()
				folding = nil
				mounted:set(false)
			end)
		end
	end)
	local function line(): string
		local note = if props.note then props.note() else nil
		return if note then `{props.said()} · {note}` else props.said()
	end
	return ui.column {
		hook = props.hook,
		class = props.class,
		w_full = true,
		ui.button {
			label = line,
			expanded = open,
			selectable = false,
			h = HEADER,
			p = 0,
			w_full = true,
			items = "center",
			bg = "#00000000",
			color = "$text.secondary",
			hover = { color = "$text.primary", bg = "#00000000" },
			active = { bg = "#00000000" },
			focus = { border = 0 },
			cursor = "pointer",
			on_click = function()
				local all = table.clone(FOLDED:peek())
				if open:peek() then
					all[key] = true
				else
					all[key] = nil
				end
				FOLDED:set(all)
			end,
			on_press = function() end,
			on_release = function() end,
			FadeText { line, roll = true, glide = false, grow = 1, text_size = "$font.size.sm" },
		},
		ui.column {
			w_full = true,
			overflow = "hidden",
			layout = "height",
			layout_clip = true,
			layout_duration = FOLD,
			layout_ease = "outQuart",
			max_h = function(): number
				return if open:get() then 1e6 else 0
			end,
			ui.show(
				mounted,
				ui.column {
					w_full = true,
					ui.each(rows, function(_r: Row, _i: number, row_state: State<Row>): Node
						local function now(): Row
							return row_state:get()
						end
						return row(now, function(level: number): boolean
							local all = rows:get()
							local idx = row_indices:get()[row_key(row_state:get())]
							if idx == nil then
								return false
							end
							return has_below(all, idx, level)
						end, props.on_open)
					end, {
						key = row_key,
						enter = motion.transition(ENTER),
					}),
				}
			),
		},
	}
end)

return M
