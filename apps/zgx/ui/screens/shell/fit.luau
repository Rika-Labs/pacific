-- Which of the sidebar, the thread and the tabs beside it the window has room for, and which gives way: the thread's least, then the sides', the one opened longest ago hiding first.

local groups = require("@app/screens/panel/groups")
local route = require("@app/screens/shell/route")
local state = require("@app/screens/panel/state")
local view = require("@app/screens/shell/view")

local M = {}

local policy = require("@app/screens/shell/fit_policy")
M.SIDEBAR_MIN, M.SIDEBAR_MAX, M.SIDEBAR_DEFAULT = policy.SIDEBAR_MIN, policy.SIDEBAR_MAX, policy.SIDEBAR_DEFAULT
M.FILES_PANEL_MIN, M.FILES_PANEL_DEFAULT, M.FILES_PANEL_MAX = policy.FILES_PANEL_MIN, policy.FILES_PANEL_DEFAULT, policy.FILES_PANEL_MAX
M.RIGHT_PANE_MIN, M.RIGHT_PANE_DEFAULT = policy.RIGHT_PANE_MIN, policy.RIGHT_PANE_DEFAULT
M.THREAD_PANEL_MIN = policy.THREAD_PANEL_MIN
M.panels = policy.panels
M.floor_of = policy.page_floor
M.panel_room = policy.panel_room
M.content_split = policy.content_split
M.right_pane_max_width = policy.right_pane_max_width
M.right_pane_takeover_width = policy.right_pane_takeover_width
export type Column = policy.Column
export type Fit = policy.Fit

local sequence = ui.persist("shell_panel_sequence", 1)
M.sidebar_at = ui.persist("shell_sidebar_opened_at", 1)
M.panel_at = ui.persist("shell_panel_opened_at", {} :: { [string]: number })
local function session(): string?
	local c = route.thread:peek()
	if c.name == "plugin" then
		return `page:{c.plugin}/{c.page}`
	end
	if c.name == "home" then
		return "home"
	end
	return if c.name == "session" then c.session else nil
end
local function stamp(): number
	local n = sequence:peek() + 1
	sequence:set(n)
	return n
end
function M.record(column: "sidebar" | "right")
	if column == "sidebar" then
		M.sidebar_at:set(stamp())
	else
		local id = session()
		if id then
			M.panel_at:set_key(id, stamp())
		end
	end
end

M.viewport = view.viewport
function M.set_viewport(w: number)
	if math.abs(M.viewport:peek() - w) > 0.5 then
		M.viewport:set(w)
	end
end
local preferred: (() -> number)? = nil
local registered = ui.state("shell_fit_sidebar_registered", 0)
function M.sidebar_width(read: () -> number)
	preferred = read
	registered:set(registered:peek() + 1)
end
local page_floor_of: (() -> number)? = nil
function M.page_holds(read: () -> number)
	page_floor_of = read
	registered:set(registered:peek() + 1)
end
M.page_floor = ui.computed(function(): number
	registered:get()
	return if page_floor_of then page_floor_of() else M.THREAD_PANEL_MIN
end)
local sidebar_kept = ui.state("shell_fit_sidebar_kept", nil :: number?)
M.current = ui.computed(function(): Fit
	local vw = M.viewport:get()
	registered:get()
	local open_sidebar = not view.collapsed:get()
	local width = if preferred then preferred() else M.SIDEBAR_DEFAULT
	local c = route.thread:get()
	local id = if c.name == "session" then c.session elseif c.name == "plugin" then `page:{c.plugin}/{c.page}` elseif c.name == "home" then "home" else nil
	local on_session = c.name == "session"
	local on_page = c.name == "plugin"
	local on_home = c.name == "home"
	local open_panel = (on_session or on_page or on_home) and view.shows_files()
	if vw <= 0 then
		return { sidebar = open_sidebar, right = open_panel, files = false, sidebar_limit = width }
	end
	if open_panel and view.shows_expanded() then
		local room = vw - M.RIGHT_PANE_MIN
		local sidebar = open_sidebar and room >= M.SIDEBAR_MIN
		return { sidebar = sidebar, right = true, files = false, sidebar_limit = if sidebar then math.min(room, width) else 0 }
	end
	local floor = M.page_floor:get()
	local panel_at = if id then M.panel_at:get()[id] or 0 else 0
	if
		open_sidebar
		and floor > M.THREAD_PANEL_MIN
		and not policy.panes_fit(vw, policy.page_comfort(floor), width, if open_panel then M.RIGHT_PANE_MIN else 0)
	then
		local kept = sidebar_kept:get()
		local keep = kept ~= nil and vw >= kept
		local sidebar_last = M.sidebar_at:get() > panel_at
		if open_panel and sidebar_last and (keep or policy.panes_fit(vw, policy.page_comfort(floor), width, 0)) then
			open_panel = false
		elseif not keep or open_panel then
			open_sidebar = false
		end
	end
	return M.panels(
		vw,
		width,
		{ open = open_sidebar, at = M.sidebar_at:get() },
		{ open = open_panel, at = panel_at },
		{ open = false, at = -math.huge },
		false
	)
end)

M.EDGE, M.SIDEBAR_GAP = 5, 5
M.GAP = (ui.theme.get("pacific.inset.gap") :: number?) or 4
M.PANE_LEAST = 300
function M.sidebar_settled(): number
	local f = M.current:get()
	return if f.sidebar and not view.collapsed:get() then f.sidebar_limit else 0
end
M.room = ui.computed(function(): number
	local side = M.sidebar_settled()
	local before = if side > 0 then side + M.SIDEBAR_GAP + M.GAP else M.EDGE
	return math.max(M.viewport:get() - before - M.EDGE, 0)
end)

local first_shown: { [string]: string } = {}
M.panes = ui.computed(function(): { string }
	local key = view.key:get()
	local ids = view.wanted:get()
	if #ids < 2 then
		return ids
	end
	local at = state.of(key).active or state.THREAD
	if not M.current:get().right then
		return { at }
	end
	local needs: { groups.Need } = {}
	for _, id in ids do
		table.insert(needs, { id = id, least = if #ids == 2 and id ~= state.THREAD then M.RIGHT_PANE_MIN else M.PANE_LEAST, share = 1 })
	end
	local slack = 2 * M.EDGE + M.SIDEBAR_GAP + 2 * M.GAP
	local out = groups.fitting(needs, M.room:get() + (if #ids == 2 then slack else 0), M.GAP, at, first_shown[key])
	first_shown[key] = out[1]
	return out
end)

local held_room: number? = nil
M.sidebar_room = ui.computed(function(): number
	local f = M.current:get()
	if f.sidebar then
		held_room = f.sidebar_limit
		return f.sidebar_limit
	end
	return held_room or (if preferred then preferred() else M.SIDEBAR_DEFAULT)
end)

ui.effect(function()
	local kept = sidebar_kept:get()
	if kept == nil then
		return
	end
	local width = if preferred then preferred() else M.SIDEBAR_DEFAULT
	if policy.panes_fit(M.viewport:get(), policy.page_comfort(M.page_floor:get()), width, if view.files:get() then M.RIGHT_PANE_MIN else 0) then
		sidebar_kept:set(nil)
	end
end)

local function promote(column: "sidebar" | "right"): boolean
	local shown = function(): boolean
		local f = M.current:peek()
		return if column == "sidebar" then f.sidebar else f.right
	end
	if shown() then
		return false
	end
	local was_seq, was_at = sequence:peek(), if column == "sidebar" then M.sidebar_at:peek() else nil
	local id = session()
	local was_panel = if id then M.panel_at:peek()[id] else nil
	M.record(column)
	if shown() then
		return true
	end
	sequence:set(was_seq)
	if column == "sidebar" then
		M.sidebar_at:set(was_at :: number)
	elseif id then
		M.panel_at:set_key(id, was_panel)
	end
	return false
end

function M.panel_opened(was_open: boolean)
	if was_open and M.current:peek().right then
		return
	end
	sidebar_kept:set(nil)
	promote("right")
end

function M.toggle_sidebar()
	if not view.collapsed:peek() then
		if not M.current:peek().sidebar and M.page_floor:peek() > M.THREAD_PANEL_MIN and not view.expanded:peek() then
			M.record("sidebar")
			sidebar_kept:set(M.viewport:peek())
			return
		end
		if promote("sidebar") then
			return
		end
	end
	local open = view.collapsed:peek()
	view.collapsed:set(not open)
	if open then
		M.record("sidebar")
		sidebar_kept:set(M.viewport:peek())
	end
end

function M.toggle_split()
	if view.is_open() and promote("right") then
		sidebar_kept:set(nil)
		return
	end
	view.toggle_split()
	if view.is_open() then
		M.record("right")
	end
end

return M
