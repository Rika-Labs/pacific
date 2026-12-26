-- How the main window is laid out, as chosen: the sidebar collapsed away (kept across launches), and which tabs share the screen for the thread open.

local policy = require("@app/screens/shell/fit_policy")
local route = require("@app/screens/shell/route")
local spaces = require("@account/spaces")
local state = require("@app/screens/panel/state")

local M = {}

M.rail = false

M.collapsed = ui.persist("shell_collapsed", false)

local THREAD = "^thread:(.*)$"

function state.starts_with_overview(key: string, tracked: boolean): boolean
	local id = string.match(key, THREAD)
	if not id then
		return false
	end
	return spaces.is(if tracked then spaces.get(id) else spaces.known(id))
end

M.viewport = ui.state("shell_viewport_w", 0)
M.cramped = ui.computed(function(): boolean
	local w = M.viewport:get()
	return w > 0 and w < policy.THREAD_PANEL_MIN + policy.RIGHT_PANE_MIN
end)

local split_grouped = ui.shared("split.grouped", {} :: { string })

local function own(): string
	local c = route.thread:get()
	if c.name == "plugin" then
		return `page:{c.plugin}/{c.page}`
	elseif c.name == "session" then
		return `thread:{c.session}`
	end
	local p = route.project:get()
	return if p then `project:{p.id}` else state.NO_PROJECT
end

local function has_thread(ids: { string }): boolean
	return table.find(ids, state.THREAD) ~= nil
end

local function key(): string
	local mine = own()
	local members = split_grouped:get()
	local alone = not state.of(mine).active and #state.beside(mine) == 1
	if alone and #members > 1 and table.find(members, string.match(mine, THREAD) or "") then
		for _, member in members do
			local ids = state.beside(`thread:{member}`)
			if #ids > 1 and has_thread(ids) then
				return `thread:{member}`
			end
		end
	end
	return mine
end

M.own = ui.computed(own)
M.key = ui.computed(key)
M.session = route.session_by(function(): string?
	return string.match(key(), THREAD)
end)
-- Space threads borrow the full page while their own tab stays selected.
M.page_id = ui.computed(function(): string
	local tab = state.space_tab(key())
	return if tab then tab.id else state.THREAD
end)
local function wanted(): { string }
	local k = key()
	return if M.cramped:get() then { state.of(k).active or state.THREAD } else state.beside(k)
end
local function files(): boolean
	local ids = wanted()
	return #ids > 1 or ids[1] ~= M.page_id:get()
end
local function expanded(): boolean
	return table.find(wanted(), M.page_id:get()) == nil
end

M.wanted = ui.computed(wanted)
M.files = ui.computed(files)
M.expanded = ui.computed(expanded)
M.split = ui.computed(function(): boolean
	return #wanted() > 1
end)
M.shows_files, M.shows_expanded = files, expanded

function M.is_open(): boolean
	return M.files:peek()
end

function M.can_split(): boolean
	local k = key()
	return string.match(k, THREAD) ~= nil or #state.of(k).tabs > 0
end

function M.show_thread()
	state.show_thread(M.key:peek())
end
route.again = M.show_thread

local put_by: { [string]: state.Group } = {}

local function split_with_last(k: string)
	if #state.of(k).tabs > 0 then
		state.pair(k)
		return
	end
	state.open(k, "overview")
	state.place(k, "overview", state.THREAD, "right")
	state.show_thread(k)
end

function M.set_files(on: boolean, as_it_was: boolean?)
	if on and route.current:peek().name == "settings" then
		route.leave_settings()
	end
	local k = M.key:peek()
	local open = M.files:peek()
	if on then
		local was = put_by[k]
		put_by[k] = nil
		if not state.showing(k) and not open then
			split_with_last(k)
		elseif was and as_it_was and table.find(was.ids, state.of(k).active or "") then
			state.restore(k, was)
		end
		require("@app/screens/shell/fit").panel_opened(open)
		return
	end
	if not open then
		return
	end
	local owner = state.tool_owner(k)
	local page = if owner then state.tab_for_thread(k, owner) or state.THREAD else state.THREAD
	for _, g in state.groups(k) do
		if table.find(g.ids, page) and #wanted() > 1 then
			put_by[k] = g
			state.unsplit(k, page)
		end
	end
	state.focus(k, page)
end

function M.toggle_split()
	local k = M.key:peek()
	if #state.beside(k) > 1 then
		state.unsplit(k, state.of(k).active or state.THREAD)
	else
		split_with_last(k)
	end
end

M.sidebar_shown = ui.state("shell_sidebar_shown", 0)
M.seam_reset = ui.state("shell_seam_reset", 0)
M.palette = ui.state("shell_palette_open", false)
M.add_project = ui.state("shell_add_project_open", false)

return M
