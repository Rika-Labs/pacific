-- The tabs beside a thread's own, per thread, kept here (module states, made as the module loads) so they outlive their views: switching threads, a reload of the script

local groups = require("@app/screens/panel/groups")

local M = {}

export type Kind = "overview" | "files" | "terminal" | "plugin" | "browser" | "side_thread" | "subagent" | "artifact" | "space_thread"
export type Tab = {
	id: string,
	kind: Kind,
	path: string?,
	url: string?,
	n: number?,
	terminal: string?,
	device: string?,
	command: string?,
	claim: string?,
	run: { [string]: any }?,
	plugin: string?,
	plugin_kind: string?,
	title: string?,
	icon: string?,
	data: any?,
	thread: string?,
	artifact: string?,
	owner: string?,
}
export type Group = { id: string, ids: { string }, shares: { [string]: number }? }
export type Session = { tabs: { Tab }, active: string?, visited: { string }, thread_at: number?, groups: { Group }? }

-- Restore only durable Space tabs. Terminal claims, browser state and unsaved
-- file buffers belong to their live panels and must never be replayed.
local saved = ui.persist("panel_space_tabs", {} :: { [string]: Session })
M.sessions = ui.state("panel_sessions", saved:peek())
local first_free = 1
for _, s in saved:peek() do
	for _, t in s.tabs do
		first_free = math.max(first_free, (tonumber(string.match(t.id, "^tab(%d+)$")) or 0) + 1)
	end
	for _, g in s.groups or {} do
		first_free = math.max(first_free, (tonumber(string.match(g.id, "^group(%d+)$")) or 0) + 1)
	end
end
local next_id = ui.state("panel_next_id", first_free)

local EMPTY: Session = { tabs = {}, visited = {} }
local THREAD = groups.THREAD
local OVERVIEW = "overview"
local STARTS: Session = {
	tabs = { { id = OVERVIEW, kind = "overview" } },
	visited = { THREAD, OVERVIEW },
	groups = { { id = "start", ids = { THREAD, OVERVIEW } } },
}
M.THREAD, M.MAX_BESIDE = THREAD, groups.MAX

M.put_away = ui.persist("panel_overviews_put_away", {} :: { [string]: boolean })
M.starts_with_overview = nil :: ((key: string, tracked: boolean) -> boolean)?

local function first(key: string, tracked: boolean): Session
	local starts = M.starts_with_overview
	if not starts or not starts(key, tracked) then
		return EMPTY
	end
	local away = if tracked then M.put_away:get() else M.put_away:peek()
	return if away[key] then EMPTY else STARTS
end

M.NO_PROJECT = "no-project"

function M.key(session: any, project: any, page: any?): string?
	if type(page) == "table" and type(page.plugin) == "string" and type(page.id) == "string" then
		return `page:{page.plugin}/{page.id}`
	end
	if type(session) == "string" then
		return `thread:{session}`
	elseif type(session) == "table" and session.id then
		return `thread:{session.id}`
	elseif type(project) == "string" then
		return `project:{project}`
	elseif type(project) == "table" and project.id then
		return `project:{project.id}`
	end
	return nil
end

function M.of(key: string?): Session
	if not key then
		return EMPTY
	end
	return M.sessions:get()[key] or first(key, true)
end

local function peek(key: string): Session
	return M.sessions:peek()[key] or first(key, false)
end

local function copy(s: Session): Session
	return { tabs = table.clone(s.tabs), active = s.active, visited = table.clone(s.visited), thread_at = s.thread_at, groups = s.groups }
end

local function order_of(s: Session): { string }
	local ids: { string } = {}
	for _, t in s.tabs do
		table.insert(ids, t.id)
	end
	table.insert(ids, math.clamp(s.thread_at or 0, 0, #ids) + 1, THREAD)
	return ids
end

local function arrange(s: Session, order: { string }, list: { Group })
	local settled, kept = groups.settle(order, list)
	local by: { [string]: Tab } = {}
	for _, t in s.tabs do
		by[t.id] = t
	end
	local tabs: { Tab } = {}
	for i, id in settled do
		if id == THREAD then
			s.thread_at = i - 1
		elseif by[id] then
			table.insert(tabs, by[id])
		end
	end
	s.tabs, s.groups = tabs, kept
end

local function visit(s: Session, id: string?)
	local at = id or THREAD
	local i = table.find(s.visited, at)
	if i then
		table.remove(s.visited, i)
	end
	table.insert(s.visited, 1, at)
end

local function tab_in(s: Session, id: string): Tab?
	for _, t in s.tabs do
		if t.id == id then
			return t
		end
	end
	return nil
end

local function write(key: string, s: Session)
	M.sessions:set_key(key, s)
	if not saved:peek()[key] and not (M.starts_with_overview and M.starts_with_overview(key, false)) then
		return
	end
	local kept: Session = { tabs = {}, visited = {} }
	local present = { [THREAD] = true }
	for i, tab in s.tabs do
		if tab.kind == "space_thread" or tab.kind == "overview" or tab.kind == "artifact" then
			table.insert(kept.tabs, tab)
			present[tab.id] = true
			if i <= (s.thread_at or 0) then
				kept.thread_at = #kept.tabs
			end
		end
	end
	if #kept.tabs == 0 then
		saved:set_key(key, nil)
		return
	end
	for _, id in s.visited do
		if present[id] then
			table.insert(kept.visited, id)
		end
	end
	local active = s.active
	if active and not present[active] then
		active = kept.visited[1]
	end
	kept.active = if active == THREAD then nil else active
	arrange(kept, order_of(kept), s.groups or {})
	saved:set_key(key, kept)
end

-- The main transcript and composer serve one conversation at a time. A
-- terminal or file pane beside a Space thread can have keyboard focus.
function M.space_tab(key: string): Tab?
	local s = M.sessions:get()[key]
	if not s or not s.active then
		return nil
	end
	local group = groups.of(s.groups or {}, s.active)
	for _, tab in s.tabs do
		if tab.kind == "space_thread" and (tab.id == s.active or (group and table.find(group.ids, tab.id))) then
			return tab
		end
	end
	return nil
end

function M.tool_owner(key: string): string?
	local tab = M.space_tab(key) or M.active(key)
	if tab then
		return if tab.kind == "space_thread" then tab.thread else tab.owner
	end
	return nil
end

local shutting: { [string]: Tab } = {}

local focusers: { [string]: () -> () } = {}
local wanted: { [string]: number } = {}
local asks = 0
local WANT_MS = 10000

function M.want_keys(key: string, id: string?)
	if not id then
		return
	end
	local tab = M.find(key, id)
	if not tab or tab.kind ~= "terminal" then
		return
	end
	local k = `{key}\0{id}`
	asks += 1
	local mine = asks
	wanted[k] = mine
	ui.after(0, function()
		local focus = focusers[k]
		if focus and wanted[k] == mine then
			wanted[k] = nil
			focus()
		end
	end)
	ui.after(WANT_MS, function()
		if wanted[k] == mine then
			wanted[k] = nil
		end
	end)
end

function M.focuser(key: string, id: string, focus: () -> ()): () -> ()
	local k = `{key}\0{id}`
	focusers[k] = focus
	if wanted[k] then
		wanted[k] = nil
		ui.after(0, focus)
	end
	return function()
		if focusers[k] == focus then
			focusers[k] = nil
		end
	end
end

function M.open(key: string, kind: Kind, extra: { [string]: any }?): string
	local s = copy(peek(key))
	if s.active == nil then
		visit(s, nil)
	end
	if kind == "overview" then
		if not tab_in(s, OVERVIEW) then
			local order = order_of(s)
			table.insert(order, (table.find(order, THREAD) or 0) + 1, OVERVIEW)
			table.insert(s.tabs, { id = OVERVIEW, kind = kind })
			arrange(s, order, s.groups or {})
		end
		s.active = OVERVIEW
		visit(s, OVERVIEW)
		if M.put_away:peek()[key] then
			M.put_away:set_key(key, nil)
		end
		write(key, s)
		return OVERVIEW
	end
	local n = next_id:peek()
	next_id:set(n + 1)
	local id = `tab{n}`
	local tab: Tab = { id = id, kind = kind, path = if extra then extra.path else nil }
	if kind == "plugin" and extra then
		tab.plugin, tab.plugin_kind = extra.plugin, extra.plugin_kind
		tab.title, tab.icon, tab.data = extra.title, extra.icon, extra.data
	end
	if kind == "browser" and extra then
		tab.url = extra.url
	end
	if kind == "terminal" or kind == "files" or kind == "browser" then
		tab.owner = M.tool_owner(key)
	end
	if (kind == "side_thread" or kind == "subagent" or kind == "space_thread") and extra then
		tab.thread, tab.title, tab.data = extra.thread, extra.title, extra.data
	end
	if kind == "artifact" and extra then
		tab.thread, tab.artifact, tab.title = extra.thread, extra.artifact, extra.title
	end
	if kind == "terminal" and extra then
		tab.title, tab.run = extra.title, extra.run
	end
	if kind == "terminal" then
		local count = 0
		for _, t in s.tabs do
			if t.kind == "terminal" then
				count = math.max(count, t.n or 0)
			end
		end
		tab.n = count + 1
	end
	table.insert(s.tabs, tab)
	s.active = id
	visit(s, id)
	write(key, s)
	M.want_keys(key, id)
	return id
end

function M.activate(key: string, id: string?, keys: boolean?)
	if keys == false and id then
		wanted[`{key}\0{id}`] = nil
	end
	local s = copy(peek(key))
	if s.active ~= id then
		s.active = id
		visit(s, id)
		ui.batch(function()
			write(key, s)
		end)
	end
	if keys ~= false then
		M.want_keys(key, id)
	end
end

function M.tab_for_thread(key: string, thread: string): string?
	for _, tab in peek(key).tabs do
		if tab.kind == "space_thread" and tab.thread == thread then
			return tab.id
		end
	end
	return nil
end

function M.open_space_thread(space: string, thread: string, title: string?)
	local key = `thread:{space}`
	local tab = M.tab_for_thread(key, thread)
	if tab then
		M.activate(key, tab)
	else
		M.open(key, "space_thread", { thread = thread, title = title })
	end
end

function M.find(key: string, id: string): Tab?
	return tab_in(peek(key), id)
end

function M.record(key: string, id: string): Tab?
	return M.find(key, id) or shutting[`{key}\0{id}`]
end

function M.let_go(key: string, id: string): Tab?
	local tab = shutting[`{key}\0{id}`]
	shutting[`{key}\0{id}`] = nil
	return tab
end

function M.active(key: string?): Tab?
	local s = M.of(key)
	return if s.active then tab_in(s, s.active) else nil
end

function M.showing(key: string): Tab?
	local s = peek(key)
	return if s.active then tab_in(s, s.active) else nil
end

function M.side(key: string?): Tab?
	local s = M.of(key)
	if s.active then
		return tab_in(s, s.active)
	end
	local g = groups.of(s.groups or {}, THREAD)
	for _, seen in if g then s.visited else {} do
		if seen ~= THREAD and g and table.find(g.ids, seen) then
			return tab_in(s, seen)
		end
	end
	for _, id in if g then g.ids else {} do
		if id ~= THREAD then
			return tab_in(s, id)
		end
	end
	return nil
end

function M.last(key: string): Tab?
	local s = peek(key)
	for _, seen in s.visited do
		local t = tab_in(s, seen)
		if t then
			return t
		end
	end
	return nil
end

local function behind(s: Session, id: string?): string?
	for _, seen in s.visited do
		if seen == THREAD then
			return nil
		end
		if seen ~= id and tab_in(s, seen) then
			return seen
		end
	end
	return nil
end

function M.behind(key: string, id: string): string?
	return behind(peek(key), id)
end

function M.show_thread(key: string)
	M.activate(key, nil, false)
end

function M.focus(key: string, id: string)
	local to = if id == THREAD then nil else id
	if peek(key).active ~= to then
		M.activate(key, to, false)
	end
end

function M.order(key: string?): { string }
	return order_of(M.of(key))
end

function M.groups(key: string?): { Group }
	return M.of(key).groups or {}
end

function M.beside(key: string?): { string }
	local s = M.of(key)
	local at = s.active or THREAD
	local g = groups.of(s.groups or {}, at)
	return if g then g.ids else { at }
end

function M.in_group(key: string, id: string): boolean
	return groups.of(peek(key).groups or {}, id) ~= nil
end

function M.can_place(key: string, id: string, target: string): boolean
	local s = peek(key)
	local function conversation(which: string): boolean
		local tab = tab_in(s, which)
		return which == THREAD or (tab ~= nil and tab.kind == "space_thread")
	end
	if conversation(id) then
		local g = groups.of(s.groups or {}, target)
		for _, other in if g then g.ids else { target } do
			if other ~= id and conversation(other) then
				return false
			end
		end
	end
	return groups.can_place(s.groups or {}, id, target)
end

function M.partner(key: string): string?
	local s = peek(key)
	local at = s.active or THREAD
	for _, list in { s.visited, order_of(s) } do
		for _, id in list do
			if id ~= at and (id == THREAD or tab_in(s, id)) and M.can_place(key, id, at) then
				return id
			end
		end
	end
	return nil
end

function M.place(key: string, id: string, target: string, side: "left" | "right"): boolean
	if id == target then
		local other = M.partner(key)
		return other ~= nil and M.place(key, other, id, if side == "left" then "right" else "left") and (M.focus(key, id) or true)
	end
	local s = copy(peek(key))
	local list = s.groups or {}
	if not M.can_place(key, id, target) then
		return false
	end
	local n = next_id:peek()
	next_id:set(n + 1)
	local order, now = groups.place(order_of(s), list, id, target, side, `group{n}`)
	arrange(s, order, now)
	s.active = if id == THREAD then nil else id
	visit(s, s.active)
	write(key, s)
	return true
end

function M.pair(key: string): boolean
	local other = M.partner(key)
	if not other then
		return false
	end
	local s = peek(key)
	local at = s.active or THREAD
	local order = order_of(s)
	local side: "left" | "right" = if (table.find(order, other) or 0) < (table.find(order, at) or 0) then "left" else "right"
	local ok = M.place(key, other, at, side)
	M.focus(key, at)
	return ok
end

local function regroup(key: string, change: (order: { string }, list: { Group }) -> ({ string }, { Group }))
	local s = copy(peek(key))
	local order, list = change(order_of(s), s.groups or {})
	arrange(s, order, list)
	write(key, s)
end

function M.unsplit(key: string, id: string)
	regroup(key, function(order, list)
		return order, groups.dissolve(list, id)
	end)
end

function M.take_out(key: string, id: string)
	regroup(key, function(order, list)
		return groups.take_out(order, list, id)
	end)
end

function M.swap(key: string, a: string, b: string)
	regroup(key, function(order, list)
		return groups.swap(order, a, b), list
	end)
end

function M.reorder(key: string, order: { string }, moved: string)
	regroup(key, function(_, list)
		return order, groups.after_move(order, list, moved)
	end)
end

function M.restore(key: string, group: Group)
	regroup(key, function(order, list)
		local now: { Group } = { group }
		for _, g in list do
			table.insert(now, g)
		end
		return order, now
	end)
end

function M.step(key: string, id: string, by: number)
	local order = order_of(peek(key))
	local at = table.find(order, id)
	local other = if at then order[at + by] else nil
	if at and other then
		order[at], order[at + by] = other, id
		M.reorder(key, order, id)
	end
end

function M.set_shares(key: string, id: string, shares: { [string]: number }?)
	regroup(key, function(order, list)
		return order, groups.shared(list, id, shares)
	end)
end

function M.close(key: string, id: string, keep: boolean?)
	local s = copy(peek(key))
	local at = nil
	for i, t in s.tabs do
		if t.id == id then
			at = i
			break
		end
	end
	if not at then
		return
	end
	local was_active = s.active == id
	if was_active then
		local near = groups.neighbour(s.groups or {}, id)
		s.active = if near == THREAD then nil elseif near then near else behind(s, id)
	end
	if keep then
		shutting[`{key}\0{id}`] = s.tabs[at]
	end
	local order = order_of(s)
	table.remove(order, table.find(order, id))
	table.remove(s.tabs, at)
	arrange(s, order, s.groups or {})
	local v = table.find(s.visited, id)
	if v then
		table.remove(s.visited, v)
	end
	if id == OVERVIEW and M.starts_with_overview and M.starts_with_overview(key, false) then
		M.put_away:set_key(key, true)
	end
	write(key, s)
	if was_active then
		M.want_keys(key, s.active)
	end
end

function M.set_terminal(key: string, id: string, terminal: string?, device: string?, command: string?, claim: string?)
	local s = copy(peek(key))
	local gone = shutting[`{key}\0{id}`]
	if gone then
		local next_tab = table.clone(gone)
		next_tab.terminal, next_tab.device, next_tab.command, next_tab.claim = terminal, device, command, claim
		shutting[`{key}\0{id}`] = next_tab
	end
	for i, t in s.tabs do
		if t.id == id then
			local next_tab = table.clone(t)
			next_tab.terminal = terminal
			next_tab.device = device
			next_tab.command = command
			next_tab.claim = claim
			s.tabs[i] = next_tab
		end
	end
	write(key, s)
end

function M.set_url(key: string, id: string, url: string?)
	local s = copy(peek(key))
	for i, t in s.tabs do
		if t.id == id and t.url ~= url then
			local next_tab = table.clone(t)
			next_tab.url = url
			s.tabs[i] = next_tab
			write(key, s)
		end
	end
end

function M.move(key: string, id: string, to: number)
	local s = peek(key)
	local order: { string } = {}
	for _, t in s.tabs do
		if t.id ~= id then
			table.insert(order, t.id)
		end
	end
	if #order == #s.tabs then
		return
	end
	table.insert(order, math.clamp(to, 1, #order + 1), id)
	table.insert(order, math.clamp(s.thread_at or 0, 0, #order) + 1, THREAD)
	M.reorder(key, order, id)
end

return M
