-- The main window's page, beside the sidebar: the row of tabs, and under it the sides of the screen, the thread and the tabs that share it (`panes`), or settings over it all.

local ds = require("@ds")
local motion = require("@ds/motion")
local seam = require("@ds/seam")
local locale = require("@ds/locale")
local route = require("@app/screens/shell/route")
local workspace_pages = require("@app/screens/shell/workspace_pages")
local shell_view = require("@app/screens/shell/view")
local fit = require("@app/screens/shell/fit")
local sessions = require("@account/sessions")
local appearance = require("@app/screens/shell/appearance")
local art = require("@app/screens/shell/art")
local boundary = require("@app/screens/shell/boundary")
local panes = require("@app/screens/shell/panes")
local updates = require("@app/screens/shell/updates")
local splits = require("@app/screens/shell/split")
local session_tabs = require("@app/screens/shell/session_tabs")
local lanes = require("@app/screens/thread/lanes")
local LaneTab = require("@app/screens/thread/lane_tab")
local thread_shared = require("@app/screens/thread/shared")
local DropOverlay = require("@ds/drop_overlay")
local Dock = require("@app/screens/thread/dock")
local control = require("@ds/control")
local Glass = require("@ds/glass")
local TabCard = require("@ds/tab_card")
local TabStrip = require("@ds/tab_strip")
local state = require("@app/screens/panel/state")

export type Props = {
	width: () -> number,
	away: (() -> boolean)?,
	settings: (() -> Node)?,
}

local THREAD = state.THREAD
local TAB_DROP, TABS_GAP, ROW = 2, 8, 32
local WINDOW_EDGE = fit.EDGE
local function rise(): number
	return TabStrip.height() + TAB_DROP
end
local function tabs_top(): number
	local line = ds.TitleBar.middle()
	return math.max(line - TabStrip.height() / 2, math.clamp(line - ROW / 2, 0, WINDOW_EDGE))
end
local function top_bar(): number
	return tabs_top() + rise()
end
local TITLE_RIGHT = 64
local TITLE_ROW_PAD = 10
local CARD_EDGE = 1
local COMPOSER_ROOM = 130
fit.page_holds(function(): number
	return fit.floor_of(splits.across:get(), splits.GAP)
end)

return function(props: Props): Node
	local function away(): boolean
		return props.away ~= nil and props.away()
	end
	local box = ui.ref()
	local px = ui.state("shell_wallpaper_px", 0.5)
	local py = ui.state("shell_wallpaper_py", 0.5)
	local function home(): boolean
		return route.thread:get().name == "home"
	end
	local function in_session(): boolean
		return route.thread:get().name == "session"
	end
	local function on_plugin(): boolean
		return route.current:get().name == "plugin"
	end

	local view = ui.presence(function(): string
		if route.thread:get().name == "plugin" then
			return "none"
		end
		return if in_session() then "session" else "home"
	end, function(kind: string): Node
		if kind == "none" then
			return ui.div {}
		end
		if kind == "session" then
			return boundary.screen(boundary.named("shell.boundary.screen.session_page"), "@app/screens/thread", function(thread): Node
				return thread.Session()
			end)
		end
		return boundary.screen(boundary.named("shell.boundary.screen.new_thread_page"), "@app/screens/thread", function(thread): Node
			return thread.Home()
		end)
	end, { w_full = true, h_full = true })

	local members = ui.computed(function(): { string }
		if shell_view.page_id:get() ~= THREAD then
			return {}
		end
		local list = splits.members:get()
		if #list > 0 then
			return list
		end
		local f = splits.focused:get()
		return if f then { f } else {}
	end)
	local grouped_now = ui.computed(function(): boolean
		return #members:get() >= 2
	end)
	local function grouped(): boolean
		return grouped_now:get()
	end
	local function box_of(id: string?): any
		local b = if id then splits.shown_frames:get()[id] else nil
		return b or splits.WHOLE
	end
	local pane: ContainerProps = ds.wallpaper.follow(box, px, py, function(): boolean
		return home() and string.find(appearance.showing:peek(), "^plugin:") ~= nil
	end)
	pane.ref = box
	pane.id = "shell-page"
	pane.hook = "shell.page"
	pane.min_w = 0
	pane.overflow = "hidden"
	splits.place(pane, function(): any
		return if grouped() then box_of(splits.focused:get()) else splits.WHOLE
	end)
	pane.rounded = "$pacific.inset.radius"
	pane.border = 1
	pane.border_color = "#00000000"
	local card_shown = motion.tween(ui.computed(function(): number
		return if grouped() then 0 else 1
	end), motion.sidebar)
	pane.pointer_events = function(): any
		return if grouped() then "none" else "auto"
	end
	ui.effect(function()
		local on = home() and not on_plugin() and appearance.showing:get() ~= "none"
		if art.showing:peek() ~= on then
			art.showing:set(on)
		end
	end)
	table.insert(
		pane,
		ds.Wallpaper {
			effect = appearance.effect_now,
			shown = function(): boolean
				return home() and not on_plugin()
			end,
			width = fit.viewport,
			beside = function(): number
				return panes.after_thread()
			end,
			picture = function(): any
				return if appearance.showing:peek() == "image" then appearance.image:peek() else nil
			end,
			key = function(): string
				local showing = appearance.showing:get()
				if showing == "image" then
					local image = appearance.image:get()
					return if image then `image:{image.x}:{image.y}:{image.zoom}:{image.path}` else ""
				end
				return if showing == "none" then "" else showing
			end,
			content = function(key: string): Node
				local image = appearance.image:peek()
				if string.find(key, "^image:") and image then
					return ds.wallpaper.Picture { src = image.path, w = image.w, h = image.h, x = image.x, y = image.y, zoom = image.zoom }
				end
				return ui.div { id = "new-chat-background", absolute = true, left = 0, right = 0, top = 0, bottom = 0 }
			end,
			provide = {
				pointer = ui.computed(function(): { x: number, y: number }
					return { x = px:get(), y = py:get() }
				end),
			},
		}
	)
	table.insert(pane, ui.column {
		absolute = true,
		left = 0,
		right = 0,
		pointer_events = function(): any
			return if grouped() then "none" else "auto"
		end,
		top = 0,
		bottom = 0,
		opacity = function(): number
			return if on_plugin() then 0 else 1
		end,
		ui.show(function(): boolean
			return not grouped()
		end, view),
	})
	local thread_store = require("@app/screens/thread/store")
	ui.effect(function()
		local key = if grouped() then `lane.split-{splits.focused:get()}` else "page"
		if thread_shared.at_foot:peek() ~= key then
			thread_shared.at_foot:set(key)
		end
	end)
	ui.effect(function()
		if grouped() then
			thread_store.open(splits.focused:get())
		end
	end)
	local thread_screen = boundary.load("@app/screens/thread")
	if thread_screen and thread_screen.Composer then
		table.insert(pane, boundary.screen(boundary.named("shell.boundary.screen.composer"), "@app/screens/thread", function(c): Node
			return c.Composer()
		end, { pass = true }))
	end
	table.insert(pane, ui.div {})
	local open_thread = ui.computed(function(): sessions.Thread?
		local s = route.session:get()
		if not s then
			return nil
		end
		for _, c in sessions.now:get().threads do
			if c.id == s.id then
				return c
			end
		end
		for _, c in sessions.now:get().archived or {} do
			if c.id == s.id then
				return c
			end
		end
		return nil
	end)
	local has_thread = ui.computed(function(): boolean
		return open_thread:get() ~= nil
	end)
	local thread_title = ui.computed(function(): string
		local c = open_thread:get()
		return if c then c.title else ""
	end)
	local function title_of(id: string?): string
		for _, c in sessions.now:peek().threads do
			if c.id == id then
				return c.title
			end
		end
		return ""
	end
	local function head_preview(title: string, card: any): Node
		local el = if card then card:peek() else nil
		local cw, ch = if el then el.width or 0 else 0, if el then el.height or 0 else 0
		local w = math.clamp(math.floor(cw * 0.22), 140, 320)
		local h = if cw > 0 then math.floor(w * ch / cw) else 90
		if h > 220 then
			w, h = math.floor(w * 220 / h), 220
		end
		local picture: string? = if el then el:snapshot(math.ceil(w * 2)) else nil
		local card_props: { [any]: any } = {
			w = w,
			h = h,
			overflow = "hidden",
			items = "center",
			justify = "center",
			px = "$space.3",
			color = "$text.primary",
			if picture
				then ui.image { src = picture, absolute = true, left = 0, top = 0, w = w, h = h, fit = "cover" }
				else ds.FadeText { title, min_w = 0, text_size = "$font.size.sm", weight = "$font.weight.medium" },
		}
		Glass.style(card_props, "menu")
		card_props.rounded = "$radius.md"
		return ui.row(card_props)
	end
	local function pane_grip(thread: () -> string?, near: () -> boolean, card: any): Node
		local held = ui.use_state(false)
		local function show(): boolean
			if splits.dragging:get() then
				return held:get()
			end
			return near() and (#splits.members:get() >= 2 or #splits.tabs:get() > 1)
		end
		local face: { [any]: any } = {
			class = "pane-grip",
			w = 26,
			h = 16,
			items = "center",
			justify = "center",
			color = "$text.secondary",
			rounded = "$radius.md",
			bg = function(): string
				return if ds.material.see_through() then "$pacific.composer.tint" else "$pacific.composer.solid"
			end,
			backdrop_blur = function(): number
				return if ds.material.see_through() then 16 else 0
			end,
			pointer_events = "auto",
			cursor = function(): string
				return if held:get() then "grabbing" else "grab"
			end,
			opacity = ui.tween(ui.computed(function(): number
				return if show() then 1 else 0
			end), { duration = 160 }),
			on_drag = function(): any
				local id = thread()
				if not id then
					return nil
				end
				held:set(true)
				splits.dragging:set(true)
				return { split_pane = id, session = id }
			end,
			drag_preview = function(): Node
				return head_preview(title_of(thread()), card)
			end,
			drag_preview_anchor = { 0.5, 0 },
			drag_preview_offset = { 0, 18 },
			on_drag_end = function()
				held:set(false)
				splits.dragging:set(false)
			end,
			ds.Icon { name = "grip-horizontal", size = (ui.theme.get("pacific.menu.glyph.size") :: number?) or 16 },
		}
		return ui.row {
			absolute = true,
			top = ui.raw(6, "off the card's top"),
			left = 0,
			right = 0,
			justify = "center",
			pointer_events = "none",
			hidden = function(): boolean
				return not show()
			end,
			ui.column(face),
		}
	end
	local NEAR_TOP = 32
	local function tracks_near(props: { [any]: any }, near: any)
		local was_move = props.on_pointer_move
		props.on_pointer_move = function(e: any)
			if was_move then
				was_move(e)
			end
			local now = e.local_y < NEAR_TOP
			if near:peek() ~= now then
				near:set(now)
			end
		end
		local was = props.on_hover
		props.on_hover = function(inside: boolean)
			if was then
				was(inside)
			end
			if not inside then
				near:set(false)
			end
		end
	end
	local lone_near = ui.use_state(false)
	tracks_near(pane, lone_near)
	table.insert(pane, ui.show(function(): boolean
		return has_thread:get() and not on_plugin() and not grouped()
	end, pane_grip(function(): string?
		local s = route.session:peek()
		return if s then s.id else nil
	end, function(): boolean
		return lone_near:get()
	end, box)))
	table.insert(
		pane,
		ui.show(
			function(): boolean
				return has_thread:get() and not on_plugin() and not grouped()
			end,
			ui.row {
				id = "session-header",
				provide = {
					session = ui.computed(function(): string?
						local s = route.session:get()
						return if s then s.id else nil
					end),
				},
				absolute = true,
				top = 0,
				h = Dock.head(),
				left = "$space.4",
				right = function(): number
					return ui.raw(TITLE_RIGHT - TITLE_ROW_PAD + ds.TitleBar.actions_right(), "the title bar's controls at the right, and their room")
				end,
				gap = "$pacific.space.tight",
				items = "center",
				pointer_events = "none",
				ui.row {
					id = "page-title",
					hidden = true,
					ds.FadeText {
						function(): string
							return thread_title:get()
						end,
						text_size = "$font.size.sm",
					},
				},
			}
		)
	)
	local function plugin_page(key: string): Node
		local plugin, page = string.match(key, "^([^/]*)/(.*)$")
		if plugin == route.WORKSPACE and page then
			local screen = workspace_pages.render(page)
			if screen then
				return screen
			end
		end
		local listed: any = nil
		for _, p in (ui.shared("plugins.pages", {} :: { any }):peek() or {}) :: { any } do
			if p.plugin == plugin and p.id == page then
				listed = p
			end
		end
		local title = if listed then listed.title else "Plugin"
		return ui.column {
			w_full = true,
			h_full = true,
			provide = { page = { id = page, title = title }, panel = { page = { plugin = plugin, id = page } } },
			ui.column {
				class = `plugin-page plugin-{plugin}`,
				w_full = true,
				h_full = true,
				ds.EmptyState {
					icon = "widget",
					size = "sm",
					fill = true,
					title = if listed then title else function(): string
						return locale.s("shell.page.plugin")
					end,
					body = ui.t("shell.page.plugin_off") :: any,
				},
			},
		}
	end
	table.insert(
		pane,
		ui.show(
			function(): boolean
				return route.current:get().name == "plugin"
			end,
			ui.column {
				id = "plugin-page-area",
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				ui.presence(function(): string
					local c = route.current:get()
					return `{c.plugin or ""}/{c.page or ""}`
				end, plugin_page, { w_full = true, h_full = true }),
			}
		)
	)

	local over = ui.use_state(nil :: { id: string, side: string }?)
	ui.effect(function()
		if not splits.dragging:get() and over:peek() ~= nil then
			over:set(nil)
		end
	end)
	local watched: { [string]: boolean } = {}
	ui.effect(function()
		local want: { [string]: boolean } = {}
		if grouped() then
			for _, id in members:get() do
				want[id] = true
			end
		end
		for id in watched do
			if not want[id] then
				lanes.watch(`split-{id}`, nil)
			end
		end
		for id in want do
			if not watched[id] then
				lanes.watch(`split-{id}`, id)
			end
		end
		watched = want
	end)
	local BAND, LEAST = "25%", 48
	local ZONES: { [string]: { [string]: any } } = {
		top = { left = BAND, right = BAND, top = 0, h = BAND, min_h = LEAST },
		bottom = { left = BAND, right = BAND, top = "75%", mt = ui.raw(-(Dock.GAP + Dock.REST), "over a composer at rest"), min_h = LEAST },
		left = { left = 0, top = 0, w = BAND, min_w = LEAST },
		right = { right = 0, top = 0, w = BAND, min_w = LEAST },
	}
	local function zone(id: string, side: string): Node
		local props: { [any]: any } = table.clone(ZONES[side])
		props.absolute = true
		if side ~= "top" then
			local own = LaneTab.dock_height(`split-{id}`)
			props.bottom = function(): number
				local h = if splits.focused:get() == id then thread_shared.dock_h:get() else own:get()
				return ui.raw(Dock.GAP + h, "the pane's composer, which attaches")
			end
		end
		props.pointer_events = "auto"
		props.drop_when = function(payload: any): boolean
			local d = splits.dragged(payload)
			return d ~= nil and d ~= id and splits.can_take(d)
		end
		props.on_drag_over = function(_payload: any)
			local o = over:peek()
			if not o or o.id ~= id or o.side ~= side then
				over:set({ id = id, side = side })
			end
		end
		props.on_drag_leave = function()
			local o = over:peek()
			if o and o.id == id and o.side == side then
				over:set(nil)
			end
		end
		props.on_drop = function(payload: any)
			local d = splits.dragged(payload)
			over:set(nil)
			splits.dragging:set(false)
			if d then
				splits.drop(d, id, side, payload.split_pane == nil)
			end
		end
		return ui.div(props)
	end
	local HALF: { [string]: { [string]: any } } = {
		left = { left = 0, top = 0, bottom = 0, right = "50%" },
		right = { left = "50%", top = 0, bottom = 0, right = 0 },
		top = { left = 0, right = 0, top = 0, bottom = "50%" },
		bottom = { left = 0, right = 0, top = "50%", bottom = 0 },
	}
	local divider_ids = ui.computed(function(): { string }
		local out: { string } = {}
		if not panes.shows(THREAD) or splits.dragging:get() then
			return out
		end
		for _, d in splits.dividers:get() do
			table.insert(out, d.id)
		end
		return out
	end)
	local function pane_item(id: string): Node
		local lane_slot = `split-{id}`
		local function focused(): boolean
			return splits.focused:get() == id
		end
		local hovered = ui.use_state(false)
		local near = ui.use_state(false)
		local card_ref = ui.ref()
		local files_zone = thread_shared.drop_zone(`split-{id}`)
		local carrying = ui.use_state(nil :: string?)
		local function after_focus(f: () -> ())
			carrying:set(nil)
			splits.focus(id)
			ui.after(0, f)
		end
		local card = ui.column {
			ref = card_ref,
			absolute = true,
			left = 0,
			right = 0,
			top = 0,
			bottom = 0,
			min_w = function(): number
				local size = splits.opening_size(id)
				return if size then ui.raw(size.w, "the size it's opening to") else 0
			end,
			min_h = function(): number
				local size = splits.opening_size(id)
				return if size then ui.raw(size.h, "the size it's opening to") else 0
			end,
			overflow = "hidden",
			bg = function(): string
				return if focused() then "$pacific.inset.active" else "$pacific.inset.inactive"
			end,
			rounded = "$pacific.inset.radius",
			border = 1,
			border_color = function(): string
				return if focused() then "$pacific.inset.focus_edge" else "$pacific.inset.edge"
			end,
			on_hover = function(inside: boolean)
				hovered:set(inside)
			end,
			on_file_hover = function(inside: boolean)
				if focused() then
					files_zone.on_file_hover(inside)
				else
					carrying:set(if inside then "files" else nil)
				end
			end,
			on_file_drop = function(files: { any })
				if focused() then
					files_zone.on_file_drop(files)
				else
					after_focus(function()
						files_zone.on_file_drop(files)
					end)
				end
			end,
			drop_when = files_zone.drop_when,
			on_drag_over = function(payload: any, e: any)
				if focused() then
					files_zone.on_drag_over(payload, e)
				else
					carrying:set(if type(payload) == "table" and type(payload.session) == "string" then "session" else "files")
				end
			end,
			on_drag_leave = function(payload: any)
				if focused() then
					files_zone.on_drag_leave(payload)
				else
					carrying:set(nil)
				end
			end,
			on_drop = function(payload: any, e: any)
				if focused() then
					files_zone.on_drop(payload, e)
				else
					after_focus(function()
						files_zone.on_drop(payload, e)
					end)
				end
			end,
			on_press = function(e)
				if focused() then
					return
				end
				local on_composer = (e.local_y or 0) > (card_ref.height or 0) - COMPOSER_ROOM
				splits.focus(id)
				if on_composer then
					ui.after(0, function()
						thread_shared.focus:add(1)
					end)
				end
			end,
			on_focus = function()
				if not focused() then
					splits.focus(id)
					ui.after(0, function()
						thread_shared.focus:add(1)
					end)
				end
			end,
			ui.column((function()
				local lane: { [any]: any } = {
					id = `split-lane-{id}`,
					absolute = true,
					left = 0,
					right = 0,
					top = 0,
					bottom = 0,
					LaneTab.Tab {
						tab = {
							id = lane_slot,
							kind = "side_thread",
							thread = id,
							title = "",
							data = { split = true, focused = focused },
						},
					},
					pane_grip(function(): string?
						return id
					end, function(): boolean
						return near:get()
					end, card_ref),
				}
				lane.on_mount = function(el: any)
					if splits.just_added(id) then
						anime.animate(el, motion.content(true, false, true))
					end
				end
				tracks_near(lane, near)
				return lane
			end)()),
			ui.div {
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				pointer_events = "none",
				bg = function(): string
					if focused() then
						return "#00000000"
					end
					return if hovered:get() then "$pacific.inset.dim_hover" else "$pacific.inset.dim"
				end,
			},
			DropOverlay {
				id = `split-drop-{id}`,
				shown = function(): boolean
					return carrying:get() == "files"
				end,
			},
			DropOverlay {
				id = `split-drop-mention-{id}`,
				shown = function(): boolean
					return carrying:get() == "session"
				end,
				label = ui.t("thread.composer.drop_to_mention") :: any,
			},
		}
		local item: { [any]: any } = {
			id = `split-pane-{id}`,
			class = "split-pane",
			provide = { session = id },
			pointer_events = "none",
			rounded = "$pacific.inset.radius",
			overflow = function(): string
				return if splits.opening_size(id) then "hidden" else "visible"
			end,
			ui.show(grouped, card),
		}
		splits.place(item, function(): any
			return box_of(id)
		end)
		return ui.column(item)
	end
	local function landing(id: string): Node
		local function held(): string
			local o = over:get()
			return if o and o.id == id then o.side else ""
		end
		local preview = ui.show(function(): boolean
			return held() ~= ""
		end, ui.div {
			id = "split-landing",
			absolute = true,
			left = function(): any
				return (HALF[held()] or HALF.left).left
			end,
			right = function(): any
				return (HALF[held()] or HALF.left).right
			end,
			top = function(): any
				return (HALF[held()] or HALF.left).top
			end,
			bottom = function(): any
				return (HALF[held()] or HALF.left).bottom
			end,
			pointer_events = "none",
			bg = "$pacific.inset.drop",
			border = 2,
			border_color = "$pacific.inset.drop_edge",
			rounded = "$pacific.inset.radius",
		})
		local item: { [any]: any } = {
			pointer_events = "none",
			preview,
			zone(id, "top"),
			zone(id, "bottom"),
			zone(id, "left"),
			zone(id, "right"),
		}
		splits.place(item, function(): any
			return box_of(id)
		end)
		return ui.column(item)
	end
	local PANE_LEAST_WIDE, PANE_LEAST_TALL = 288, 160
	local DIVIDER_REACH = seam.REACH - splits.GAP / 2
	local function divider(id: string): Node
		local function find(list: { any }): any
			for _, d in list do
				if d.id == id then
					return d
				end
			end
			return nil
		end
		local function now(): any
			return find(splits.dividers:get()) or { left = splits.WHOLE.left, right = splits.WHOLE.right, top = splits.WHOLE.top, bottom = splits.WHOLE.bottom }
		end
		local first = find(splits.dividers:peek())
		local row = first == nil or first.axis == "row"
		local lit = ui.use_state(false)
		local held = ui.use_state(false)
		local drag = seam.drag()
		local start: any = nil
		local last: any = nil
		local function apply(s: any)
			splits.resize(s.path, s.part, s.shares, s.moved, s.least, drag.nudge:peek() / s.length)
		end
		local was_nudge = 0
		ui.effect(function()
			local n = drag.nudge:get()
			if n == 0 and was_nudge == 0 then
				return
			end
			was_nudge = n
			if last then
				apply(last)
			end
		end)
		local item: { [any]: any } = {
			id = `split-divider-{id}`,
			pointer_events = "auto",
			cursor = if row then "col_resize" else "row_resize",
			on_hover = function(inside: boolean)
				lit:set(inside)
			end,
			on_press = function(e: any)
				local d = find(splits.dividers:peek())
				if not d then
					return
				end
				last = nil
				if e.clicks == 2 then
					splits.even(d.path)
					return
				end
				local area = splits.area()
				local span = if row then area.w else area.h
				start = { at = if row then e.x else e.y, shares = splits.shares_at(d.path), path = d.path, part = d.at, length = d.length.p * span + d.length.q }
				held:set(true)
			end,
			on_pointer_move = function(e: any)
				local s = start
				if s and s.length > 0 then
					local moved = ((if row then e.x else e.y) - s.at) / s.length
					local least = math.min(0.45, (if row then PANE_LEAST_WIDE else PANE_LEAST_TALL) / s.length)
					local lo, hi = splits.bounds(s.shares, s.part, least)
					drag.at((s.shares[s.part] + moved) * s.length, lo * s.length, hi * s.length)
					last = { path = s.path, part = s.part, shares = s.shares, moved = moved, least = least, length = s.length }
					apply(last)
				end
			end,
			on_release = function()
				start = nil
				held:set(false)
				drag.release()
			end,
			ui.div {
				absolute = true,
				left = if row then DIVIDER_REACH else 0,
				right = if row then DIVIDER_REACH else 0,
				top = if row then 0 else DIVIDER_REACH,
				bottom = if row then 0 else DIVIDER_REACH,
				rounded = "$radius.full",
				pointer_events = "none",
				bg = "$border.strong",
				opacity = seam.lit(function(): boolean
					return lit:get() or held:get()
				end, drag),
			},
		}
		local WHY = "a divider's place: a share of the page, plus points"
		local along = if row then DIVIDER_REACH else 0
		local across = if row then 0 else DIVIDER_REACH
		item.absolute = true
		item.snap = true
		item.left = function(): string
			return `{now().left.p * 100}%`
		end
		item.ml = function(): number
			return ui.raw(now().left.q - along, WHY)
		end
		item.right = function(): string
			return `{(1 - now().right.p) * 100}%`
		end
		item.mr = function(): number
			return ui.raw(-now().right.q - along, WHY)
		end
		item.top = function(): string
			return `{now().top.p * 100}%`
		end
		item.mt = function(): number
			return ui.raw(now().top.q - across, WHY)
		end
		item.bottom = function(): string
			return `{(1 - now().bottom.p) * 100}%`
		end
		item.mb = function(): number
			return ui.raw(-now().bottom.q - across, WHY)
		end
		return ui.div(item)
	end
	local landing_ids = ui.computed(function(): { string }
		return if splits.dragging:get() and panes.shows(THREAD) then members:get() else {}
	end)
	local page_ref = ui.ref()
	local function hold(id: string): () -> any
		return function(): any
			local w = panes.inner(id)
			return if w then ui.raw(math.max(w - 2 * CARD_EDGE, 0), "the width it's opening to, or had, inside the card's edge") else "100%"
		end
	end
	local function stands(props: { [any]: any }, id: string, less: number): { [any]: any }
		props.left = function(): any
			return if panes.stands_right(id) then "100%" else 0
		end
		props.ml = function(): any
			local w = panes.inner(id)
			return if w and panes.stands_right(id) then ui.raw(-(w - less), "its content standing still at the edge that doesn't move") else 0
		end
		return props
	end
	local mark_of: (id: string) -> TabCard.Mark?
	local function card_of(id: string, shown: (() -> number)?): Node
		return TabCard {
			class = "pane-card",
			left = 0,
			right = 0,
			top = 0,
			bottom = 0,
			opacity = shown or 1,
			rise = rise,
			edge = function(): string
				return if not panes.alone() and panes.is_active(id) then "$pacific.inset.focus_edge" else "$pacific.inset.edge"
			end,
			tab = function(): TabCard.Mark?
				return mark_of(id)
			end,
		}
	end
	local function corner(id: string): any
		local tab = mark_of(id)
		return if tab and tab.x <= 1 then 0 else "$pacific.inset.radius"
	end

	local thread_side = ui.div(panes.place({
		id = "shell-page-side",
		hidden = function(): boolean
			return panes.settled() and not panes.shows(THREAD) and panes.inner(THREAD) == nil
		end,
		on_mount = function(el: any)
			splits.set_area(el)
		end,
		on_press = function()
			panes.focus(THREAD)
		end,
		on_focus = function()
			panes.focus(THREAD)
		end,
		ui.show(function(): boolean
			return panes.shows(THREAD) or not panes.settled()
		end, function(): Node
			return card_of(THREAD, card_shown)
		end),
		ui.div {
			id = "shell-page-clip",
			absolute = true,
			left = 0,
			right = 0,
			top = 0,
			bottom = 0,
			overflow = function(): string
				return if panes.inner(THREAD) then "hidden" else "visible"
			end,
			rounded = "$pacific.inset.radius",
			opacity = function(): number
				return panes.opacity(THREAD)
			end,
			pointer_events = function(): any
				return if panes.shows(THREAD) then "auto" else "none"
			end,
			ui.div(stands({
				id = "shell-page-room",
				ref = page_ref,
				absolute = true,
				top = 0,
				bottom = 0,
				w = function(): any
					local w = panes.inner(THREAD)
					return if w then ui.raw(w, "the page's width held as it opens, shuts or is out of sight") else "100%"
				end,
				pointer_events = function(): any
					return if grouped() then "none" else "auto"
				end,
				ui.div {
					absolute = true,
					left = 0,
					right = 0,
					top = 0,
					bottom = 0,
					pointer_events = "none",
					ui.each(members, function(id: string): Node
						return pane_item(id)
					end, {
						key = function(id: string): string
							return id
						end,
						w_full = true,
						h_full = true,
						relative = true,
					}),
				},
				ui.column(pane),
				ui.div {
					absolute = true,
					left = 0,
					right = 0,
					top = 0,
					bottom = 0,
					pointer_events = "none",
					ui.each(divider_ids, divider, {
						key = function(id: string): string
							return id
						end,
						w_full = true,
						h_full = true,
						relative = true,
					}),
				},
				ui.div {
					absolute = true,
					left = 0,
					right = 0,
					top = 0,
					bottom = 0,
					pointer_events = "none",
					ui.each(landing_ids, landing, {
						key = function(id: string): string
							return id
						end,
						w_full = true,
						h_full = true,
						relative = true,
					}),
				},
			}, THREAD, 0)),
		},
	}, THREAD))

	local side_strip: { now: session_tabs.Side?, made: State<number> } = { now = nil, made = ui.use_state(0) }
	local side_refs: { [string]: any } = {}
	local function tab_side(which: string): Node
		local key, id = string.match(which, "^([^%z]*)%z(.*)$")
		local own = ui.ref()
		side_refs[id] = own
		ui.on_cleanup(function()
			if side_refs[id] == own then
				side_refs[id] = nil
			end
		end)
		return ui.div(panes.place({
			id = `panel-pane-{id}`,
			class = "panel-pane",
			provide = { panel = id },
			on_press = function()
				panes.focus(id)
			end,
			on_focus = function()
				panes.focus(id)
			end,
			card_of(id),
			ui.div {
				ref = own,
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				overflow = "hidden",
				rounded = "$pacific.inset.radius",
				rounded_tl = function(): any
					return corner(id)
				end,
				border = CARD_EDGE,
				border_color = "#00000000",
				opacity = function(): number
					return panes.opacity(id)
				end,
				ui.presence(function(): string
					return tostring(side_strip.made:get())
				end, function(): Node
					local side = side_strip.now
					if not side then
						return ui.div {}
					end
					return ui.column(side.wired(stands({
						class = "panel-pane-content",
						absolute = true,
						top = 0,
						bottom = 0,
						w = hold(id),
						side.pane(key, id, function(): boolean
							return panes.shows(id) and not away()
						end, function()
							panes.focus(id)
						end),
					}, id, 2 * CARD_EDGE)))
				end, { w_full = true, h_full = true }),
			},
		}, id))
	end

	local function seam_between(which: string): Node
		local left, right = string.match(which, "^([^%z]*)%z(.*)$")
		local lit = ui.use_state(false)
		local held = ui.use_state(false)
		local drag = seam.drag()
		local start: { x: number, by: (by: number) -> number }? = nil
		ui.effect(function()
			panes.pull(left, right, drag.nudge:get())
		end)
		local function nudge(by: number)
			local move = panes.start_edge(left)
			move(by)
			panes.end_edge()
		end
		return ui.div {
			class = "pane-seam",
			absolute = true,
			top = 0,
			bottom = 0,
			left = function(): string
				return `{panes.frame(left).right.p * 100}%`
			end,
			ml = function(): number
				return ui.raw(panes.frame(left).right.q + panes.GAP / 2 - seam.REACH, "the seam's reach either side of the gap's middle")
			end,
			w = ui.raw(2 * seam.REACH, "the seam's reach either side"),
			cursor = "col_resize",
			label = ui.t("shell.page.resize_sides"),
			role = "slider",
			min = fit.PANE_LEAST,
			max = 8192,
			step = 16,
			value = function(): number
				return panes.width(right)
			end,
			value_text = function(): string
				return `{math.floor(panes.width(right))} points wide`
			end,
			on_change = function(v: number)
				nudge(panes.width(right) - v)
			end,
			focusable = true,
			focus = { outline = 0, bg = "$border.strong" },
			on_hover = function(inside: boolean)
				lit:set(inside)
			end,
			on_key = function(e): boolean
				if e.key ~= "ArrowLeft" and e.key ~= "ArrowRight" then
					return false
				end
				nudge((if e.shift then 64 else 16) * (if e.key == "ArrowLeft" then -1 else 1))
				return true
			end,
			on_press = function(e)
				if not panes.settled() then
					return
				end
				if e.clicks == 2 then
					panes.even()
					return
				end
				start = { x = e.x, by = panes.start_edge(left) }
				held:set(true)
			end,
			on_pointer_move = function(e)
				if start then
					drag.at(start.by(e.x - start.x), 0, 0)
				end
			end,
			on_release = function()
				if start then
					start = nil
					panes.end_edge()
				end
				held:set(false)
				drag.release()
			end,
			ui.div {
				absolute = true,
				left = ui.raw(seam.REACH - panes.GAP / 2, "the gap, in the seam's reach"),
				top = 0,
				bottom = 0,
				w = ui.raw(panes.GAP, "the gap between two sides"),
				rounded = "$radius.full",
				pointer_events = "none",
				bg = "$border.strong",
				opacity = seam.lit(function(): boolean
					return lit:get() or held:get()
				end, drag),
			},
		}
	end

	local function half(onto: string, side: "left" | "right"): Node
		local function on(payload: any): string?
			local id = panes.carries(payload)
			return if panes.can_drop(id, onto) then id else nil
		end
		local tab = state.find(shell_view.key:peek(), onto)
		local composer_h = if onto == THREAD
			then thread_shared.dock_h
			elseif tab and tab.kind == "side_thread" then LaneTab.dock_height(onto)
			else nil
		return ui.div {
			absolute = true,
			top = 0,
			bottom = if composer_h
				then function(): number
					return ui.raw(Dock.GAP + composer_h:get(), "over the composer, which attaches")
				end
				else 0,
			left = if side == "left" then 0 else "50%",
			right = if side == "left" then "50%" else 0,
			pointer_events = "auto",
			drop_when = function(payload: any): boolean
				return on(payload) ~= nil
			end,
			on_drag_over = function()
				panes.aim({ id = onto, side = side })
			end,
			on_drag_leave = function()
				local over_now = panes.over:peek()
				if over_now and over_now.id == onto and over_now.side == side then
					panes.aim(nil)
				end
			end,
			on_drop = function(payload: any)
				local id = on(payload)
				if id then
					panes.drop(id, onto, side)
				end
			end,
		}
	end
	local function drop_places(id: string): Node
		return ui.div(panes.place({ pointer_events = "none", half(id, "left"), half(id, "right") }, id))
	end
	local function landing_place(): Node
		local at = panes.over:peek()
		if not at then
			return ui.div {}
		end
		local mark: { [any]: any } = {
			id = "pane-landing",
			pointer_events = "none",
			bg = "$pacific.inset.drop",
			border = 2,
			border_color = "$pacific.inset.drop_edge",
			rounded = "$pacific.inset.radius",
		}
		if at.thread then
			splits.place(mark, function(): any
				return box_of(at.thread)
			end)
		else
			mark.absolute = true
			mark.top = 0
			mark.bottom = 0
			mark.left = if at.side == "right" then "50%" else 0
			mark.right = if at.side == "left" then "50%" else 0
		end
		return ui.div(panes.place({ pointer_events = "none", ui.div(mark) }, at.id))
	end
	local function grabbed(): Node
		local g = panes.grab:peek()
		if not g then
			return ui.div {}
		end
		local title = title_of(g.thread or route.conversation:peek())
		local card = if g.id == shell_view.page_id:peek() then page_ref else side_refs[g.id]
		return ui.div {
			id = "pane-grabbed",
			absolute = true,
			left = 0,
			right = 0,
			top = 0,
			bottom = 0,
			cursor = "grabbing",
			ui.div {
				absolute = true,
				left = 0,
				top = 0,
				pointer_events = "none",
				x = function(): number
					return panes.grab_x:get() - 70
				end,
				y = function(): number
					return panes.grab_y:get() + 14
				end,
				head_preview(title, card),
			},
		}
	end

	local function page_left(): number
		local out = math.min(shell_view.sidebar_shown:get(), WINDOW_EDGE)
		return WINDOW_EDGE - (WINDOW_EDGE - panes.GAP) * out / WINDOW_EDGE
	end
	local row_ref = ui.ref()
	local function row_w(): number
		return row_ref.width or 0
	end
	local tabs_left = ui.computed(function(): number
		return math.max(page_left(), ds.TitleBar.last_control_end() + TABS_GAP - (props.width() - row_w()))
	end)
	local function off_right(): number
		return if shell_view.can_split() then ds.island.metrics().control + TABS_GAP + ds.TitleBar.actions_right() else ds.TitleBar.actions_right()
	end
	local tabs_right = ui.computed(function(): number
		local button = updates.width()
		return row_w() - off_right() - (if button > 0 then button + TABS_GAP else 0)
	end)
	local tabs, tab_mark = session_tabs.Strip {
		left = function(): number
			return tabs_left:get()
		end,
		most = function(): number
			return math.max(tabs_right:get() - tabs_left:get(), 0)
		end,
		side = side_strip,
	}
	local attached = ui.computed(function(): TabCard.Mark?
		if not panes.attached() then
			return nil
		end
		local mark = tab_mark()
		local id = panes.ids:get()[1]
		local x = if mark then tabs_left:get() + mark.x - page_left() - panes.left(id) else -1
		return if mark and x >= -1 and x + mark.w <= panes.width(id) + 1 then { x = x, w = mark.w } else nil
	end)
	function mark_of(id: string): TabCard.Mark?
		id = if id == THREAD then shell_view.page_id:get() else id
		return if panes.ids:get()[1] == id then attached:get() else nil
	end
	pane.rounded_tl = function(): any
		return corner(THREAD)
	end

	return ui.row {
		ref = row_ref,
		grow = 1,
		min_w = 0,
		h_full = true,
		relative = true,
		pt = function(): number
			return ui.raw(if away() then WINDOW_EDGE else top_bar(), "room for the tabs over the cards; settings has none")
		end,
		pb = ui.raw(WINDOW_EDGE, "the window's edge"),
		pl = function(): number
			return ui.raw(page_left(), "the window's edge, or the gap beside the sidebar")
		end,
		pr = ui.raw(WINDOW_EDGE, "the window's edge"),
		pointer_events = "none",
		ui.div { id = "shell-drag", absolute = true, left = 0, right = 0, top = 0, h = top_bar, window_drag = true },
		ui.div {
			id = "shell-panes",
			grow = 1,
			min_w = 0,
			h_full = true,
			relative = true,
			pointer_events = "auto",
			hidden = away,
			on_mount = panes.set_area,
			on_press = panes.press,
			on_pointer_move = panes.moved,
			on_release = panes.released,
			on_hover = function(inside: boolean)
				if not inside then
					panes.aim(nil)
				end
			end,
			thread_side,
			ui.div {
				id = "shell-files",
				hook = "shell.files",
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				pointer_events = "none",
				ui.each(panes.mounted, tab_side, {
					key = function(which: string): string
						return which
					end,
					w_full = true,
					h_full = true,
					relative = true,
				}),
			},
			ui.div {
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				pointer_events = "none",
				ui.each(panes.seams, seam_between, {
					key = function(which: string): string
						return which
					end,
					w_full = true,
					h_full = true,
					relative = true,
				}),
			},
			ui.show(function(): boolean
				return panes.carried:get() ~= nil
			end, function(): Node
				return ui.div {
					id = "pane-places",
					absolute = true,
					left = 0,
					right = 0,
					top = 0,
					bottom = 0,
					pointer_events = "none",
					ui.each(panes.ids, drop_places, {
						key = function(id: string): string
							return id
						end,
						w_full = true,
						h_full = true,
						relative = true,
					}),
				}
			end),
			ui.div {
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				pointer_events = "none",
				ui.presence(function(): string
					local at = panes.over:get()
					return if at then `{at.id}\0{at.side}\0{at.thread or ""}` else ""
				end, landing_place, { w_full = true, h_full = true }),
			},
			ui.show(function(): boolean
				return panes.grab:get() ~= nil
			end, grabbed),
		},
		if props.settings
			then ui.column {
				grow = 1,
				min_w = 0,
				h_full = true,
				overflow = "hidden",
				pointer_events = "auto",
				hidden = function(): boolean
					return not away()
				end,
				props.settings(),
			}
			else nil,
		ui.div {
			id = "shell-tabs",
			absolute = true,
			left = 0,
			right = 0,
			top = tabs_top,
			h = TabStrip.height,
			pointer_events = "none",
			hidden = away,
			tabs,
		},
		if boundary.load("@app/screens/panel")
			then boundary.screen(boundary.named("shell.boundary.screen.panel"), "@app/screens/panel", function(panel): Node
				return panel.Panel {
					key = shell_view.key,
					strip = side_strip,
					stays = panes.stays,
					visible = function(): boolean
						local tab = state.side(shell_view.key:get())
						return tab ~= nil and panes.shows(tab.id) and not away()
					end,
					project = route.project,
					session = shell_view.session,
					page = route.page,
				}
			end, { pass = true })
			else nil,
		ui.show(function(): boolean
			return updates.shown() and not away()
		end, ui.div {
			absolute = true,
			right = function(): number
				return ui.raw(off_right(), "off the split toggle")
			end,
			top = tabs_top,
			pointer_events = "auto",
			updates.Button {},
		}),
	}
end
