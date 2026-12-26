-- The sides of a split screen: where each tab that shares it stands and how wide, how they ease as one comes, goes or changes places, and what a ⌘-drag or a tab let go over one does.

local locale = require("@ds/locale")
local motion = require("@ds/motion")
local fit = require("@app/screens/shell/fit")
local groups = require("@app/screens/panel/groups")
local route = require("@app/screens/shell/route")
local splits = require("@app/screens/shell/split")
local state = require("@app/screens/panel/state")
local view = require("@app/screens/shell/view")

local M = {}

local THREAD = state.THREAD
M.GAP = fit.GAP
M.HERE = "here"

export type Edge = splits.Edge
export type Frame = { left: Edge, right: Edge }
type Target = { key: string, ids: { string }, frames: { [string]: Frame }, vw: number, away: boolean }

M.share = ui.persist("shell_split_share", 0.5)

local function edge(p: number, q: number): Edge
	return { p = p, q = q }
end
local SHUT: Frame = { left = edge(0, 0), right = edge(0, 0) }

local area: any = nil
function M.set_area(el: any)
	area = el
end
function M.area_w(): number
	local w = if area then area.width or 0 else 0
	return if w > 0 then w else fit.room:get()
end

local function pair_of(ids: { string }): string?
	if #ids ~= 2 then
		return nil
	end
	return if ids[1] == THREAD then ids[2] elseif ids[2] == THREAD then ids[1] else nil
end

local function across(): number
	return math.max(splits.across:get(), 1)
end

local function needs_of(key: string, ids: { string }, room: number): { groups.Need }
	local g = groups.of(state.groups(key), ids[1])
	local shares = if g then g.shares else nil
	local pair = if g and #g.ids == 2 then pair_of(ids) else nil
	local least = if #ids == 2 then fit.RIGHT_PANE_MIN else fit.PANE_LEAST
	local wide = across()
	local out: { groups.Need } = {}
	for _, id in ids do
		local on_thread = id == THREAD
		local share = if on_thread then wide else 1
		if pair then
			share = if on_thread then M.share:get() * wide else 1 - M.share:get()
		elseif shares and shares[id] then
			share = shares[id]
		end
		local floor = least
		if on_thread then
			local rest = room - (#ids - 1) * (least + M.GAP)
			floor = math.clamp(fit.page_floor:get(), fit.THREAD_PANEL_MIN, math.max(rest, fit.THREAD_PANEL_MIN))
		end
		table.insert(out, { id = id, least = floor, share = share })
	end
	return out
end

local function frames_of(needs: { groups.Need }, room: number): { [string]: Frame }
	local out: { [string]: Frame } = {}
	local count = #needs
	local gaps = (count - 1) * M.GAP
	local free = math.max(room - gaps, 1)
	local at = groups.widths(needs, math.max(room, gaps + 1), M.GAP)
	local so = 0
	for i, n in needs do
		local before = (i - 1) * M.GAP
		local left = edge(so, before - gaps * so)
		so = if i == count then 1 else so + at[n.id].w / free
		out[n.id] = { left = left, right = edge(so, before - gaps * so) }
	end
	return out
end

local target: State<Target> = ui.computed(function(): Target
	local key, ids = view.key:get(), fit.panes:get()
	return {
		key = key,
		ids = ids,
		frames = frames_of(needs_of(key, ids, fit.room:get()), fit.room:get()),
		vw = fit.viewport:get(),
		away = route.current:get().name == "settings",
	}
end)
M.ids = splits.tree.steady(function(): { string }
	return target:get().ids
end)

local function slot(id: string): string
	return if id == THREAD then view.page_id:get() else id
end

function M.shows(id: string): boolean
	return table.find(M.ids:get(), slot(id)) ~= nil
end
function M.alone(): boolean
	return #M.ids:get() == 1
end

local settle = ui.state("shell_panes_settle", 1)
local going = ui.state("shell_panes_going", {} :: { string })
local from: { [string]: Frame } = {}
local to_shut: { [string]: Frame } = {}
local held: { [string]: number } = {}
local at_right: { [string]: boolean } = {}
local thread_w = 0
local easing: any = nil

local function px(f: Frame): number
	local w = M.area_w()
	return (f.right.p - f.left.p) * w + f.right.q - f.left.q
end

local function mix(a: Frame, b: Frame, t: number): Frame
	local function at(x: Edge, y: Edge): Edge
		return edge(x.p + (y.p - x.p) * t, x.q + (y.q - x.q) * t)
	end
	return { left = at(a.left, b.left), right = at(a.right, b.right) }
end

local function frame_in(now: Target, id: string): Frame
	local to = now.frames[id]
	local t = settle:get()
	if t >= 1 then
		return to or SHUT
	end
	local ends = to or to_shut[id]
	return if from[id] and ends then mix(from[id], ends, t) else ends or SHUT
end

local pulled = ui.state("shell_pane_pull", 0)
local pull_left, pull_right = "", ""
function M.pull(left: string, right: string, by: number)
	if by ~= 0 then
		pull_left, pull_right = left, right
		pulled:set(by)
	elseif pull_left == left and pull_right == right and pulled:peek() ~= 0 then
		pulled:set(0)
	end
end

-- While the sidebar folds, the final width can be hundreds of points ahead
-- of the rendered one. Respect both panes' minimums in the intervening frames.
local folding = ui.computed(function(): { [string]: Frame }?
	local t = target:get()
	if #t.ids ~= 2 or fit.current:get().sidebar or settle:get() < 1 then
		return nil
	end
	local room = M.area_w()
	if room >= fit.room:get() - 1 then
		return nil
	end
	return frames_of(needs_of(t.key, t.ids, room), room)
end)

function M.frame(id: string): Frame
	id = slot(id)
	local moving = folding:get()
	local f = if moving and moving[id] then moving[id] else frame_in(target:get(), id)
	local by = pulled:get()
	if by == 0 or (id ~= pull_left and id ~= pull_right) then
		return f
	end
	return {
		left = if id == pull_right then edge(f.left.p, f.left.q + by) else f.left,
		right = if id == pull_left then edge(f.right.p, f.right.q + by) else f.right,
	}
end

local function shut_at(id: string, order: { string }, frames: { [string]: Frame }): Frame
	local at = table.find(order, id) or 1
	for i = at - 1, 1, -1 do
		local f = frames[order[i]]
		if f then
			return { left = f.right, right = f.right }
		end
	end
	for i = at + 1, #order do
		local f = frames[order[i]]
		if f then
			return { left = f.left, right = f.left }
		end
	end
	return SHUT
end

local holding_edge = false
local function finish()
	easing = nil
	from, to_shut, held, at_right = {}, {}, {}, {}
	if #going:peek() > 0 then
		going:set({})
	end
end

local function ease(was: Target, now: Target)
	local current: { [string]: Frame } = {}
	local before = table.clone(was.ids)
	for _, id in going:peek() do
		table.insert(before, id)
	end
	for _, id in before do
		current[id] = frame_in(was, id)
	end
	if easing then
		easing:cancel()
		easing = nil
	end
	local starts: { [string]: Frame } = {}
	local ends: { [string]: Frame } = {}
	local widths: { [string]: number } = {}
	for _, id in now.ids do
		starts[id] = current[id] or shut_at(id, now.ids, current)
		if not current[id] or held[id] then
			widths[id] = px(now.frames[id])
		end
	end
	local leaves: { string } = {}
	for _, id in before do
		if not now.frames[id] then
			starts[id] = current[id]
			ends[id] = shut_at(id, before, now.frames)
			widths[id] = held[id] or px(current[id])
			table.insert(leaves, id)
		end
	end
	local w = M.area_w()
	local function rests(a: Edge, b: Edge): boolean
		return math.abs((a.p - b.p) * w + a.q - b.q) < 1
	end
	at_right = {}
	for id in widths do
		at_right[id] = rests(starts[id].right, (now.frames[id] or ends[id]).right)
	end
	from, to_shut, held = starts, ends, widths
	ui.batch(function()
		going:set(leaves)
		settle:set(0)
	end)
	local params = motion.panel(1)
	params.onComplete = finish
	easing = anime.animate(settle, params)
end

local seen = target:peek()
ui.effect(function()
	local now = target:get()
	local was = seen
	seen = now
	local same = #was.ids == #now.ids and was.key == now.key
	local stays = false
	for i, id in now.ids do
		same = same and was.ids[i] == id
		stays = stays or was.frames[id] ~= nil
	end
	if same then
		for id, f in now.frames do
			local g = was.frames[id]
			same = same and g ~= nil and math.abs(px(f) - px(g)) < 0.01 and math.abs(f.left.p - g.left.p) < 1e-6
		end
		if same then
			return
		end
	end
	if was.key ~= now.key or was.vw ~= now.vw or was.away or now.away or not stays or holding_edge or motion.reduced_now() then
		if easing then
			easing:cancel()
		end
		finish()
		if settle:peek() ~= 1 then
			settle:set(1)
		end
		return
	end
	ease(was, now)
end)

function M.settled(): boolean
	return settle:get() >= 1
end

M.mounted = splits.tree.steady(function(): { string }
	local out: { string } = {}
	local key = view.key:get()
	for _, list in { M.ids:get(), going:get() } do
		for _, id in list do
			local which = `{key}\0{id}`
			if id ~= THREAD and id ~= view.page_id:get() and not table.find(out, which) then
				table.insert(out, which)
			end
		end
	end
	return out
end)

function M.inner(id: string): number?
	id = slot(id)
	local now = target:get()
	if settle:get() < 1 and held[id] then
		return held[id]
	end
	if id == view.page_id:get() then
		if not now.frames[id] then
			return if thread_w > 0 then thread_w else M.area_w()
		end
		thread_w = px(now.frames[id])
	end
	return nil
end

function M.stands_right(id: string): boolean
	return settle:get() < 1 and at_right[slot(id)] == true
end

function M.opacity(id: string): number
	local on = target:get().frames[slot(id)] ~= nil
	local t = settle:get()
	if t >= 1 then
		return if on then 1 else 0
	end
	if not held[slot(id)] then
		return 1
	end
	return motion.FADE_FLOOR + (1 - motion.FADE_FLOOR) * (if on then t else 1 - t)
end

local WHY = "a side's edge: a share of the page, plus points"
function M.place(props: { [any]: any }, id: string): { [any]: any }
	props.absolute = true
	props.snap = true
	props.top = 0
	props.bottom = 0
	props.left = function(): string
		return `{M.frame(id).left.p * 100}%`
	end
	props.ml = function(): number
		return ui.raw(M.frame(id).left.q, WHY)
	end
	props.right = function(): string
		return `{(1 - M.frame(id).right.p) * 100}%`
	end
	props.mr = function(): number
		return ui.raw(-M.frame(id).right.q, WHY)
	end
	return props
end

function M.width(id: string): number
	return px(M.frame(id))
end
function M.left(id: string): number
	local f = M.frame(id)
	return f.left.p * M.area_w() + f.left.q
end
function M.after_thread(): number
	local f = M.frame(THREAD)
	return math.max(M.area_w() * (1 - f.right.p) - f.right.q, 0)
end

function M.stays(id: string): boolean
	return #M.ids:peek() > 1 and table.find(M.ids:peek(), id) ~= nil and not motion.reduced_now()
end

function M.focus(id: string)
	id = slot(id)
	if #M.ids:peek() > 1 and table.find(M.ids:peek(), id) then
		state.focus(view.key:peek(), id)
	end
end

function M.is_active(id: string): boolean
	return (state.of(view.key:get()).active or THREAD) == slot(id)
end

export type Seam = { id: string, left: string, right: string }
M.seams = splits.tree.steady(function(): { string }
	local out: { string } = {}
	local ids = M.ids:get()
	for i = 1, #ids - 1 do
		table.insert(out, `{ids[i]}\0{ids[i + 1]}`)
	end
	return out
end)

local function set_widths(key: string, ids: { string }, widths: { [string]: number })
	local g = groups.of(state.groups(key), ids[1])
	if not g then
		return
	end
	local pair = if #g.ids == 2 then pair_of(ids) else nil
	if pair then
		local mine = widths[THREAD] / across()
		M.share:set(mine / (mine + widths[pair]))
		return
	end
	local old = g.shares or {}
	local was, now = 0, 0
	for _, id in ids do
		was += old[id] or 1
		now += widths[id]
	end
	local shares: { [string]: number } = {}
	for _, id in g.ids do
		shares[id] = if widths[id] then widths[id] / now * was else old[id] or 1
	end
	state.set_shares(key, ids[1], shares)
end

function M.even()
	local ids = M.ids:peek()
	if #ids < 2 then
		return
	end
	if pair_of(ids) then
		M.share:set(0.5)
	end
	state.set_shares(view.key:peek(), ids[1], nil)
end

function M.start_edge(left: string): (by: number) -> number
	local key, ids, room = view.key:peek(), M.ids:peek(), M.area_w()
	local needs = needs_of(key, ids, room)
	holding_edge = true
	return function(by: number): number
		local widths, past = groups.dragged(needs, room, M.GAP, left, by)
		set_widths(key, ids, widths)
		return past
	end
end
function M.end_edge()
	ui.after(0, function()
		holding_edge = false
	end)
end

local resets = view.seam_reset:peek()
ui.effect(function()
	local n = view.seam_reset:get()
	if n ~= resets then
		resets = n
		M.even()
	end
end)

M.carried = ui.state("shell_tab_carried", nil :: string?)
export type Over = { id: string, side: "left" | "right" | "all", thread: string? }
M.over = ui.state("shell_pane_over", nil :: Over?)

local function same_over(a: Over?, b: Over?): boolean
	if a == nil or b == nil then
		return a == b
	end
	return a.id == b.id and a.side == b.side and a.thread == b.thread
end
function M.aim(at: Over?)
	if not same_over(M.over:peek(), at) then
		M.over:set(at)
	end
end

function M.carries(payload: any): string?
	if type(payload) ~= "table" then
		return nil
	end
	local key = view.key:peek()
	if type(payload.panel_tab) == "string" then
		return if state.find(key, payload.panel_tab) then payload.panel_tab else nil
	end
	if type(payload.session_tab) == "string" and payload.session_tab == (splits.current_key() or M.HERE) then
		return THREAD
	end
	return nil
end

function M.can_drop(id: string?, onto: string): boolean
	if not id then
		return false
	end
	local key = view.key:peek()
	if id == onto then
		return #M.ids:peek() == 1 and state.partner(key) ~= nil
	end
	return state.can_place(key, id, onto)
end

function M.drop(id: string, onto: string, side: "left" | "right")
	M.aim(nil)
	M.carried:set(nil)
	state.place(view.key:peek(), id, onto, side)
	fit.record("right")
end

export type Grab = { id: string, thread: string? }
M.grab = ui.state("shell_pane_grabbed", nil :: Grab?)
M.grab_x = ui.state("shell_pane_grab_x", 0)
M.grab_y = ui.state("shell_pane_grab_y", 0)
ui.effect(function()
	if not M.carried:get() and not M.grab:peek() then
		M.aim(nil)
	end
end)
local armed: { x: number, y: number, at: Grab }? = nil
local GRAB_AFTER = 6

local mac = locale.platform() == "macos"
local function key_held(): boolean
	local keys = ui.modifiers
	return if mac then keys.meta:peek() else keys.control:peek()
end

local function member_at(x: number, y: number): string?
	local size = splits.area()
	for id, b in splits.shown_frames:peek() do
		local left, right = b.left.p * size.w + b.left.q, b.right.p * size.w + b.right.q
		local top, bottom = b.top.p * size.h + b.top.q, b.bottom.p * size.h + b.bottom.q
		if x >= left and x < right and y >= top and y < bottom then
			return id
		end
	end
	return nil
end

local function at_point(x: number, y: number): Grab?
	for _, id in M.ids:peek() do
		local left = M.left(id)
		if x >= left and x < left + px(M.frame(id)) then
			return { id = id, thread = if id == THREAD then member_at(x - left, y) else nil }
		end
	end
	return nil
end

local function let_go()
	armed = nil
	M.aim(nil)
	if M.grab:peek() then
		M.grab:set(nil)
		ui.text_selection.clear()
	end
end

local function swap_at(x: number, y: number): Over?
	local g = M.grab:peek()
	local on = at_point(x, y)
	if not g or not on then
		return nil
	end
	if on.id ~= g.id then
		return { id = on.id, side = "all" }
	end
	if g.thread and on.thread and on.thread ~= g.thread then
		return { id = on.id, side = "all", thread = on.thread }
	end
	if #M.ids:peek() == 1 and #splits.members:peek() < 2 and state.partner(view.key:peek()) then
		return { id = on.id, side = if x < M.area_w() / 2 then "left" else "right" }
	end
	return nil
end

function M.press(e: any)
	let_go()
	if not (if mac then e.meta else e.ctrl) then
		return
	end
	local at = at_point(e.local_x, e.local_y)
	if at then
		armed = { x = e.x, y = e.y, at = at }
	end
end

function M.moved(e: any)
	local a = armed
	if not a then
		return
	end
	if not key_held() then
		let_go()
		return
	end
	if not M.grab:peek() then
		if math.abs(e.x - a.x) + math.abs(e.y - a.y) < GRAB_AFTER then
			return
		end
		M.grab:set(a.at)
	end
	ui.text_selection.clear()
	M.grab_x:set(e.local_x)
	M.grab_y:set(e.local_y)
	M.aim(swap_at(e.local_x, e.local_y))
end

function M.released()
	local g, over = M.grab:peek(), M.over:peek()
	let_go()
	if not g or not over then
		return
	end
	local key = view.key:peek()
	if over.thread and g.thread then
		splits.swap(g.thread, over.thread)
	elseif over.side == "all" then
		state.swap(key, g.id, over.id)
	else
		state.place(key, g.id, g.id, over.side)
		fit.record("right")
	end
end

ui.effect(function()
	local keys = ui.modifiers
	local down = if mac then keys.meta:get() else keys.control:get()
	if not down and M.grab:peek() then
		let_go()
	end
end)

return M
