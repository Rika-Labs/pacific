-- The one row of tabs over the page: a tab for each thread or threads composed together (`splits` keeps them), and beside the one showing, the tabs opened for it. Tabs that share the screen stand joined in one group.

local ds = require("@ds")
local ContextMenu = require("@ds/context_menu")
local control = require("@ds/control")
local SessionRow = require("@ds/session_row")
local motion = require("@ds/motion")
local TabStrip = require("@ds/tab_strip")
local locale = require("@ds/locale")
local groups = require("@app/screens/panel/groups")
local look = require("@app/screens/shell/project_look")
local route = require("@app/screens/shell/route")
local sessions = require("@account/sessions")
local panes = require("@app/screens/shell/panes")
local splits = require("@app/screens/shell/split")
local state = require("@app/screens/panel/state")
local tab_menu = require("@app/screens/shell/tab_menu")
local view = require("@app/screens/shell/view")

local M = {}

local SLOT, TILE = 20, 20
local PAD_L, PAD_R = "$pacific.tabs.pad_left", "$pacific.tabs.pad_right"
local HERE, THREAD = panes.HERE, state.THREAD
local NEW = 28
local SLIDE = { duration = 150, ease = "out(3)" }
local FADE, FADE_RATE = 36, 12
local STACK = 3
local FAN = { { x = 0, turn = -3 }, { x = 6, turn = 3 }, { x = 10, turn = 7 } }

local tab_refs: { [string]: any } = {}
local tabs_mounted = ui.state("shell_session_tabs_mounted", 0)
local function tab_ref(id: string): any
	tabs_mounted:get()
	return tab_refs[id]
end

local function thread_of(id: string): any
	for _, c in sessions.now:get().threads do
		if c.id == id then
			return c
		end
	end
	return nil
end
local function project_of(c: any): any
	if not c or not c.project then
		return nil
	end
	for _, p in sessions.projects:get() do
		if p.id == c.project then
			return p
		end
	end
	return nil
end

local recent = ui.persist("shell_session_tabs_recent", {} :: { string })

local shown = ui.computed(function(): { string }
	local out: { string } = {}
	local seen: { [string]: boolean } = {}
	for _, key in splits.tabs:get() do
		if not seen[key] then
			for _, id in splits.panes(key) do
				if thread_of(id) then
					seen[key] = true
					table.insert(out, key)
					break
				end
			end
		end
	end
	return out
end)

local listed = ui.computed(function(): { string }
	local out = table.clone(shown:get())
	if route.thread:get().name ~= "session" then
		table.insert(out, HERE)
	end
	return out
end)

local function mine(): string?
	return if route.thread:get().name == "session" then splits.current_key() else HERE
end

local row = splits.tree.steady(function(): { string }
	local out: { string } = {}
	local here = mine()
	for _, key in listed:get() do
		for _, id in if key == here then state.order(view.key:get()) else { THREAD } do
			table.insert(out, if id == THREAD then key else id)
		end
	end
	return out
end)

local function own_id(id: string): string?
	if id == mine() then
		return THREAD
	end
	return if table.find(listed:peek(), id) then nil else id
end

local function chosen(): string?
	return state.of(view.key:get()).active or mine()
end

local function stack_of(key: string): { string }
	local peers = splits.panes(key)
	local out: { string } = {}
	for _, r in recent:get() do
		if #out < STACK and table.find(peers, r) and thread_of(r) then
			table.insert(out, r)
		end
	end
	for _, peer in peers do
		if #out < STACK and not table.find(out, peer) and thread_of(peer) then
			table.insert(out, peer)
		end
	end
	return out
end

local TAB_STATES = { approval = true, input = true, working = true, waiting = true, connecting = true }
local function tab_state(key: string): string?
	local best: string? = nil
	for _, id in splits.panes(key) do
		local c = thread_of(id)
		local kind = if c then c.status else nil
		if kind and TAB_STATES[kind] and (not best or SessionRow.URGENCY[kind] < SessionRow.URGENCY[best]) then
			best = kind
		end
	end
	return best
end

local function face(key: string): string
	return stack_of(key)[1] or splits.panes(key)[1] or key
end

local function carried(payload: any): string?
	if type(payload) ~= "table" or payload.session_tab or payload.panel_tab then
		return nil
	end
	return splits.dragged(payload)
end

ui.effect(function()
	local s = route.session:get()
	if not s then
		return
	end
	local was = recent:peek()
	if was[1] ~= s.id then
		local now = { s.id }
		for _, r in was do
			if r ~= s.id and #now < 64 then
				table.insert(now, r)
			end
		end
		recent:set(now)
	end
end)

local function close(key: string)
	local before = shown:peek()
	local at = table.find(before, key)
	local alone = #splits.panes(key) == 1
	local was_showing = splits.current_key() == key
	splits.close_tabs({ key })
	if was_showing then
		local after = shown:peek()
		local next_key = if at and not alone then after[math.min(at, #after)] else nil
		if next_key then
			route.open_session(face(next_key))
		else
			route.new_thread()
		end
	end
end

function M.close_showing(): boolean
	local key = splits.current_key()
	if not key then
		return false
	end
	close(key)
	return true
end

local function close_many(list: { string }, keep: string)
	if #list == 0 then
		return
	end
	local was_showing = table.find(list, splits.current_key() or "") ~= nil
	splits.close_tabs(list)
	if was_showing then
		route.open_session(face(keep))
	end
end

local function others(id: string, side: string?): { string }
	local list = shown:peek()
	local me = table.find(list, id) or 0
	local out: { string } = {}
	for i, other in list do
		if other ~= id and (side == nil or (side == "left" and i < me) or (side == "right" and i > me)) then
			table.insert(out, other)
		end
	end
	return out
end

local tile_enter = { opacity = { 0, 1 }, scale = { 0.6, 1 }, duration = 220, ease = "outBack(1.6)" }
local tile_exit = { opacity = 0, scale = 0.6, duration = 120, ease = "inQuad" }

local function pane_tile(id: string, place: number): Node
	return ui.presence(function(): string
		local thread = stack_of(id)[place]
		if not thread then
			return ""
		end
		return if project_of(thread_of(thread)) then thread else `{thread}\0loose`
	end, function(which: string): Node
		local thread = string.match(which, "^[^%z]*") or ""
		if which ~= thread then
			return ds.Tile { size = TILE, inside = ds.Icon { name = "side-thread", size = 14 } }
		end
		local function now(): any
			return project_of(thread_of(thread))
		end
		return ds.Tile {
			size = TILE,
			label = function(): string?
				local p = now()
				return if p then p.name else "Thread"
			end,
			hue = function(): string?
				local p = now()
				return if p then look.of(p).hue else nil
			end,
			src = function(): string?
				local p = now()
				return if p then look.of(p).src else nil
			end,
			emoji = function(): string?
				local p = now()
				return if p then look.of(p).emoji else nil
			end,
			project = function(): string?
				local p = now()
				return if p then p.id else nil
			end,
		}
	end, { w = TILE, h = TILE, shrink = 0, enter = tile_enter, exit = tile_exit })
end

local function tile(id: string): Node
	local function count(): number
		return #stack_of(id)
	end
	local function stacked(): boolean
		return count() >= 2
	end
	local function place(at: number): Node
		local fan = FAN[at]
		return ui.div {
			id = `session-tab-{id}-tile-{at}`,
			absolute = true,
			top = 0,
			left = fan.x,
			w = TILE,
			h = TILE,
			rounded = "$radius.sm",
			rotate = motion.tween(ui.computed(function(): number
				return if stacked() then fan.turn else 0
			end), SLIDE),
			bg = function(): string
				return if stacked() then "$pacific.menu.solid" else "#00000000"
			end,
			shadow = function(): any
				return if stacked() and at == 1 then "$shadow.sm" else false
			end,
			pane_tile(id, at),
		}
	end
	local shown_places: { any } = {
		relative = true,
		shrink = 0,
		h = TILE,
		w = motion.tween(ui.computed(function(): number
			return TILE + FAN[math.clamp(count(), 1, STACK)].x
		end), SLIDE),
	}
	for at = STACK, 2, -1 do
		table.insert(shown_places, ui.show(function(): boolean
			return count() >= at
		end, place(at)))
	end
	table.insert(shown_places, place(1))
	return ui.div(shown_places)
end

local function title(id: string): string
	local c = thread_of(face(id))
	return if c then c.title else ""
end

local function still_face(key: string): Node
	local count = #stack_of(key)
	local places: { any } = { relative = true, shrink = 0, h = TILE, w = TILE + FAN[math.clamp(count, 1, STACK)].x }
	for at = math.min(count, STACK), 1, -1 do
		local fan = FAN[at]
		table.insert(places, ui.div {
			absolute = true,
			top = 0,
			left = fan.x,
			w = TILE,
			h = TILE,
			rounded = "$radius.sm",
			rotate = if count >= 2 then fan.turn else 0,
			bg = if count >= 2 then "$pacific.menu.solid" else "#00000000",
			shadow = if count >= 2 and at == 1 then "$shadow.sm" else false,
			pane_tile(key, at),
		})
	end
	return ui.row {
		grow = 1,
		min_w = 0,
		h_full = true,
		pl = PAD_L,
		pr = PAD_R,
		gap = "$pacific.space.tight",
		items = "center",
		ui.div(places),
		ds.FadeText { title(key), min_w = 0, grow = 1, text_size = "$font.size.sm", weight = "$font.weight.medium" },
	}
end

local function split_entries(id: string): { any }
	local more = if id == mine() then tab_menu.entries(THREAD) else {}
	if #more > 0 then
		table.insert(more, 1, { separator = true })
	end
	return more
end

local Tab = ui.component(function(props: { thread: string, strip: any }): Node
	local id = props.thread
	local strip = props.strip
	local hovered = ui.use_state(false)
	local held = ui.use_state(false)
	local own = ui.ref()
	tab_refs[id] = own
	ui.on_cleanup(function()
		if tab_refs[id] == own then
			tab_refs[id] = nil
		end
	end)
	local function active(): boolean
		return chosen() == id
	end
	local function show()
		if id == mine() then
			view.show_thread()
		else
			route.open_session(face(id))
		end
	end
	return ContextMenu {
		label = ui.t("panel.tab.actions"),
		ring = "$pacific.tabs.radius",
		shrink = 0,
		items = function(): { any }
			return {
				{ label = ui.t("panel.tab.close"):get(), icon = "close-thin", on_select = function()
					close(id)
				end },
				{ label = ui.t("panel.tab.close_others"):get(), on_select = function()
					close_many(others(id), id)
				end },
				{ label = ui.t("panel.tab.close_left"):get(), on_select = function()
					close_many(others(id, "left"), id)
				end },
				{ label = ui.t("panel.tab.close_right"):get(), on_select = function()
					close_many(others(id, "right"), id)
				end },
				table.unpack(split_entries(id)),
			}
		end,
		ui.row {
			id = `session-tab-{id}`,
			ref = own,
			on_mount = function()
				tabs_mounted:set(tabs_mounted:peek() + 1)
			end,
			role = "tab",
			label = function(): string
				return title(id)
			end,
			selected = active,
			w = TabStrip.width,
			h = TabStrip.height,
			shrink = 0,
			pl = PAD_L,
			pr = PAD_R,
			gap = "$pacific.space.tight",
			items = "center",
			rounded = "$pacific.tabs.radius",
			cursor = "pointer",
			relative = true,
			active = { bg = "$pressed" },
			color = function(): string
				return if active() or hovered:get() then "$text.primary" else "$text.secondary"
			end,
			on_hover = function(inside: boolean)
				hovered:set(inside)
			end,
			on_click = show,
			on_aux_click = function(e: any)
				if e.button == "middle" then
					close(id)
				else
					route.aux_click(e)
				end
			end,
			focus = control.ring,
			on_key = strip.keys(id),
			on_press = function(e: any)
				strip.press(e)
			end,
			on_drag = function(): any
				strip.begin(id)
				return { session_tab = id, session = face(id) }
			end,
			on_drag_end = function(payload: any, accepted: boolean)
				strip.ended(payload, accepted)
			end,
			drag_preview = function(): Node
				return strip.preview(id)
			end,
			opacity = function(): number
				return strip.opacity(id)
			end,
			drop_when = function(payload: any): boolean
				return carried(payload) ~= nil
			end,
			on_drag_over = function(payload: any)
				local thread = carried(payload)
				if not thread then
					return
				end
				local can = splits.can_join(thread, id)
				if held:peek() ~= can then
					held:set(can)
				end
			end,
			on_drag_leave = function()
				held:set(false)
			end,
			on_drop = function(payload: any)
				held:set(false)
				local thread = carried(payload)
				if not thread then
					return
				end
				splits.join_tab(thread, id)
			end,
			on_drag_spring = function(payload: any): boolean
				local thread = carried(payload)
				if not thread or payload.split_pane or not held:peek() or active() then
					return false
				end
				route.open_session(face(id))
				return true
			end,
			TabStrip.Wash(function(): boolean
				return (hovered:get() or held:get()) and not active()
			end),
			tile(id),
			ds.FadeText {
				function(): string
					return title(id)
				end,
				grow = 1,
				min_w = 0,
				text_size = "$font.size.sm",
				weight = "$font.weight.medium",
			},
			ui.row {
				w = SLOT,
				h = SLOT,
				shrink = 0,
				items = "center",
				justify = "center",
				ui.presence(function(): string
					return if hovered:get() then "close" else tab_state(id) or ""
				end, function(which: string): Node
					if which == "" then
						return ui.div {}
					end
					if which ~= "close" then
						return ui.div { id = `session-tab-{id}-state`, SessionRow.state(which :: any) }
					end
					return ds.IconButton {
						label = ui.t("panel.tab.close"),
						tooltip = false,
						size = "sm",
						tone = "quiet",
						w = SLOT,
						h = SLOT,
						rounded = "$radius.sm",
						on_click = function()
							close(id)
						end,
						ds.Icon { name = "close", size = 12 },
					}
				end, { shrink = 0 }),
			},
		},
	}
end)

local function plugin_page(): any
	local c = route.thread:get()
	for _, p in (ui.shared("plugins.pages", {} :: { any }):get() or {}) :: { any } do
		if c.name == "plugin" and p.plugin == c.plugin and p.id == c.page then
			return p
		end
	end
	return nil
end

local function here_name(): string
	local p = plugin_page()
	if p then
		return p.title
	end
	return locale.s(if route.thread:get().name == "plugin" then "shell.page.plugin" else "shell.tabs.new")
end

local function here_tile(): Node
	return ds.Tile {
		size = TILE,
		inside = ui.presence(function(): string
			local p = plugin_page()
			return if p then p.icon or "widget" else "pen-new-square"
		end, function(icon: string): Node
			return ds.Icon { name = icon :: any, size = 14 }
		end),
	}
end

local function here_face(): Node
	return ui.row {
		grow = 1,
		min_w = 0,
		h_full = true,
		pl = PAD_L,
		pr = "$space.3",
		gap = "$pacific.space.tight",
		items = "center",
		here_tile(),
		ds.FadeText { here_name, min_w = 0, grow = 1, text_size = "$font.size.sm", weight = "$font.weight.medium" },
	}
end

local Here = ui.component(function(props: { strip: any }): Node
	local strip = props.strip
	local own = ui.ref()
	tab_refs[HERE] = own
	ui.on_cleanup(function()
		if tab_refs[HERE] == own then
			tab_refs[HERE] = nil
		end
	end)
	return ContextMenu {
		label = ui.t("panel.tab.actions"),
		ring = "$pacific.tabs.radius",
		shrink = 0,
		items = function(): { any }?
			local entries = tab_menu.entries(THREAD)
			return if #entries > 0 then entries else nil
		end,
		ui.row {
			id = "page-tab",
			ref = own,
			on_mount = function()
				tabs_mounted:set(tabs_mounted:peek() + 1)
			end,
			role = "tab",
			label = here_name,
			selected = function(): boolean
				return chosen() == HERE
			end,
			w = TabStrip.width,
			h = TabStrip.height,
			shrink = 0,
			pl = PAD_L,
			pr = "$space.3",
			gap = "$pacific.space.tight",
			items = "center",
			rounded = "$pacific.tabs.radius",
			cursor = "pointer",
			color = function(): string
				return if chosen() == HERE then "$text.primary" else "$text.secondary"
			end,
			focus = control.ring,
			on_click = view.show_thread,
			on_key = strip.keys(HERE),
			on_press = function(e: any)
				strip.press(e)
			end,
			on_drag = function(): any
				strip.begin(HERE)
				return { session_tab = HERE }
			end,
			on_drag_end = function(payload: any, accepted: boolean)
				strip.ended(payload, accepted)
			end,
			drag_preview = function(): Node
				return strip.preview(HERE)
			end,
			opacity = function(): number
				return strip.opacity(HERE)
			end,
			here_tile(),
			ds.FadeText { here_name, grow = 1, min_w = 0, text_size = "$font.size.sm", weight = "$font.weight.medium" },
		},
	}
end)

export type Side = {
	chip: (id: string, strip: any) -> Node,
	face: (id: string) -> Node,
	ref: (id: string) -> any,
	show: (id: string, keys: boolean?) -> (),
	new_tab: () -> Node,
	wired: (props: { [any]: any }) -> { [any]: any },
	pane: (key: string, id: string, visible: () -> boolean, focus: () -> ()) -> Node,
}
export type StripProps = { left: () -> number, most: () -> number, side: { now: Side?, made: State<number> }? }

local function session_order(list: { string }): { string }
	local out: { string } = {}
	for _, id in list do
		if table.find(listed:peek(), id) then
			table.insert(out, id)
		end
	end
	return out
end

local function commit(id: string, index: number)
	local list: { string } = {}
	for _, other in row:peek() do
		if other ~= id then
			table.insert(list, other)
		end
	end
	table.insert(list, math.clamp(index, 1, #list + 1), id)
	local was, now = listed:peek(), session_order(list)
	local from, to = table.find(was, id), table.find(now, id)
	if from and to and from ~= to then
		if id ~= HERE and was[to] ~= HERE then
			splits.move_tab(id, was[to])
		end
		return
	end
	local moved = own_id(id)
	if not moved then
		return
	end
	local order: { string } = {}
	for _, other in list do
		local own = own_id(other)
		if own then
			table.insert(order, own)
		end
	end
	state.reorder(view.key:peek(), order, moved)
end

function M.Strip(props: StripProps): (Node, () -> TabStrip.Mark?, () -> number)
	local offset = ui.state("shell_session_tabs_offset", 0)
	local content = ui.ref()
	local function side(): Side?
		if not props.side then
			return nil
		end
		props.side.made:get()
		return props.side.now
	end
	local function hair(): number
		return (ui.theme.get("pacific.space.hair") :: number?) or 2
	end
	local was_pinned = false
	local pinned = ui.computed(function(): boolean
		local whole = (content.width or 0) + (if was_pinned then NEW + hair() else 0)
		was_pinned = side() ~= nil and whole > props.most() + (if was_pinned then -2 else 0.5)
		return was_pinned
	end)
	local function button_w(): number
		return if pinned:get() then NEW + hair() else 0
	end
	local rest_room = ui.computed(function(): number
		return math.clamp(math.ceil(content.width or 0), 0, math.max(props.most() - button_w(), 0))
	end)
	local function room_w(): number
		return rest_room:get() + button_w()
	end
	local function ref_of(id: string): any
		if table.find(listed:get(), id) then
			return tab_ref(id)
		end
		local s = side()
		return if s then s.ref(id) else nil
	end
	local strip: any = TabStrip.new {
		key = "session_tab",
		items = function(): { string }
			return row:get()
		end,
		width = function(id: string): number
			local r = ref_of(id)
			return if r then r.width or 0 else 0
		end,
		content = content,
		offset = offset,
		selected = chosen,
		face = function(id: string): Node
			if id == HERE then
				return here_face()
			elseif table.find(listed:peek(), id) then
				return still_face(id)
			end
			local s = if props.side then props.side.now else nil
			return if s then s.face(id) else ui.div {}
		end,
		commit = commit,
		is_mine = function(payload: any, id: string): boolean
			return payload.session_tab == id or payload.panel_tab == id
		end,
		on_away = function(away: boolean, id: string)
			local own = own_id(id)
			if own then
				panes.carried:set(if away then own else nil)
			else
				splits.dragging:set(away)
			end
		end,
		h = TabStrip.height,
		rounded = "$pacific.tabs.radius",
	}
	local go_to = function(id: string)
		local s = if props.side then props.side.now else nil
		if id == mine() then
			view.show_thread()
		elseif table.find(listed:peek(), id) then
			route.keep_keys()
			route.open_session(face(id))
		elseif s then
			s.show(id, false)
		end
	end
	function strip.keys(id: string): (e: any) -> boolean
		return TabStrip.keys(id, function(): { string }
			return row:peek()
		end, go_to, ref_of)
	end
	strip.menu = tab_menu.entries
	local faded = strip.opacity
	function strip.opacity(id: string): number
		local own = own_id(id)
		local out = own ~= nil and table.find(state.beside(view.key:get()), own) ~= nil and not panes.shows(own)
		return faded(id) * (if out then TabStrip.group_dim() else 1)
	end

	local function bands(): { number }
		local at = offset:get() or 0
		local room = rest_room:get() or 0
		local past = (content.width or 0) - room - at
		return { math.clamp(at * FADE_RATE, 0, FADE), math.clamp(past * FADE_RATE, 0, FADE) }
	end
	ui.effect(function()
		local s = chosen()
		local list = row:get()
		local total = content.width or 0
		local room = rest_room:get() or 0
		strip.order:get()
		if not s or room <= 0 then
			return
		end
		if strip.busy() then
			return
		end
		for _, id in list do
			local r = ref_of(id)
			if not r or (r.width or 0) <= 0 then
				return
			end
		end
		local left = 0
		for _, id in list do
			local r = ref_of(id)
			local w = if r then r.width or 0 else 0
			if s == id then
				local right = left + w
				local at = offset:peek() or 0
				local want = at
				if w + 2 * FADE >= room then
					want = left - (room - w) / 2
				elseif left - FADE < at then
					want = left - FADE
				elseif right + FADE > at + room then
					want = right + FADE - room
				end
				want = math.clamp(want, 0, math.max(0, total - room))
				if math.abs(want - at) > 0.5 then
					offset:set(want)
				end
				return
			end
			left += w + hair()
		end
	end)

	local joined = splits.tree.steady(function(): { state.Group }
		local list = state.groups(view.key:get())
		local id = strip.held()
		local moved = if id then own_id(id) else nil
		if not moved then
			return list
		end
		local order: { string } = {}
		for _, other in strip.order:get() do
			local own = own_id(other)
			if own then
				table.insert(order, own)
			end
		end
		local _, now = groups.settle(order, groups.after_move(order, list, moved))
		return now
	end)
	local function in_row(id: string): string
		return if id == THREAD then mine() or HERE else id
	end
	local function tray(name: string): Node
		local function group(): state.Group?
			for _, g in joined:get() do
				if `{view.key:get()}\0{g.id}` == name then
					return g
				end
			end
			return nil
		end
		local function span(): TabStrip.Mark?
			local g = group()
			return if g then strip.span(in_row(g.ids[1]), in_row(g.ids[#g.ids])) else nil
		end
		local function at(): TabStrip.Mark
			return span() or { x = 0, w = 0 }
		end
		local function between(id: string): Node
			local function near(): boolean
				local g = group()
				local i = if g then table.find(g.ids, id) else nil
				local on = own_id(chosen() or "")
				return g == nil or i == nil or g.ids[i] == on or g.ids[i - 1] == on
			end
			return ui.div {
				absolute = true,
				left = 0,
				top = 0,
				bottom = 0,
				my = "$space.2",
				w = 1,
				x = motion.spring(ui.computed(function(): number
					local s = strip.span(in_row(id), in_row(id))
					return if s then s.x - at().x - hair() / 2 - 0.5 else 0
				end), motion.TAB_SLIDE_SPRING),
				bg = "$pacific.tabs.group.divider",
				opacity = motion.tween(ui.computed(function(): number
					return if near() then 0 else 1
				end), motion.hover()),
			}
		end
		local rest = splits.tree.steady(function(): { string }
			local g = group()
			return if g then { table.unpack(g.ids, 2) } else {}
		end)
		return ui.presence(function(): string?
			return if span() then "on" else nil
		end, function(): Node
			return ui.div {
				class = "tab-group",
				absolute = true,
				left = 0,
				top = 0,
				h = TabStrip.height,
				x = motion.spring(ui.computed(function(): number
					return at().x
				end), motion.TAB_SLIDE_SPRING),
				w = motion.spring(ui.computed(function(): number
					return at().w
				end), motion.TAB_SLIDE_SPRING),
				rounded = "$pacific.tabs.radius",
				bg = "$pacific.tabs.group.bg",
				border = 1,
				border_color = "$pacific.tabs.group.edge",
				pointer_events = "none",
				ui.each(rest, between, {
					key = function(id: string): string
						return id
					end,
				}),
			}
		end)
	end
	local trays = splits.tree.steady(function(): { string }
		local out: { string } = {}
		for _, g in joined:get() do
			table.insert(out, `{view.key:get()}\0{g.id}`)
		end
		return out
	end)
	local function in_group(): boolean
		local on = own_id(chosen() or "")
		return on ~= nil and groups.of(joined:get(), on) ~= nil
	end
	local function new_tab(): Node
		local s = side()
		if not s then
			return ui.div {}
		end
		return ui.row(s.wired { id = "panel-strip", items = "center", shrink = 0, s.new_tab() })
	end

	local node = ui.row(strip.zone {
		id = "session-tabs",
		role = "tablist",
		label = ui.t("shell.tabs.label"),
		absolute = true,
		left = props.left,
		w = room_w,
		h = TabStrip.height,
		items = "center",
		window_drag = true,
		pointer_events = "auto",
		strip.Frame(ui.scroll_x {
			id = "session-tabs-scroll",
			offset = offset,
			grow = 1,
			min_w = 0,
			h = TabStrip.height,
			fade_x = bands,
			ui.row {
				ref = content,
				relative = true,
				gap = "$pacific.space.hair",
				items = "center",
				ui.div {
					absolute = true,
					left = 0,
					top = 0,
					w_full = true,
					h_full = true,
					pointer_events = "none",
					ui.each(trays, tray, {
						key = function(name: string): string
							return name
						end,
						w_full = true,
						h_full = true,
						relative = true,
					}),
				},
				strip.Highlight(function(): boolean
					return panes.attached()
				end, function(): number
					return if in_group() then TabStrip.group_inset() else 0
				end),
				ui.each(strip.order, function(id: string): Node
					if id == HERE then
						return Here { strip = strip }
					elseif table.find(listed:peek(), id) then
						return Tab { thread = id, strip = strip }
					end
					local s = if props.side then props.side.now else nil
					return if s then s.chip(id, strip) else ui.div {}
				end, {
					key = function(id: string): string
						return id
					end,
					direction = "row",
					gap = "$pacific.space.hair",
					animate = motion.tab_slide(),
				}),
				ui.show(function(): boolean
					return side() ~= nil and not pinned:get()
				end, new_tab),
				ui.row { hook = "panel.strip", items = "center", gap = "$space.1" },
			},
		}),
		ui.show(pinned, function(): Node
			return ui.div { shrink = 0, ml = "$pacific.space.hair", new_tab() }
		end),
	})
	return node, strip.mark, room_w
end

return M
