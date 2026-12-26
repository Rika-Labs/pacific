-- A new thread: the page under the composer as it floats a little over the page's middle (screens/thread/composer).

local art = require("@app/screens/shell/art")
local shared = require("@app/screens/thread/shared")
local EmptyState = require("@ds/empty_state")
local route = require("@app/screens/shell/route")
local boundary = require("@app/screens/shell/boundary")

local function first_project(): Node
	return EmptyState {
		icon = "folder-with-files",
		title = ui.t("thread.home.title") :: any,
		body = ui.t("thread.home.body") :: any,
		action = {
			label = ui.t("thread.home.action") :: any,
			icon = "plus",
			on_click = function()
				local add: any = boundary.load("@app/screens/shell/add_project")
				if add then
					add.open()
				end
			end,
		},
	}
end

local function Home(): Node
	local zone = shared.drop_zone("home")
	local page = ui.ref()
	return ui.column {
		id = "thread-home",
		ref = page,
		hook = "thread.home",
		w_full = true,
		h_full = true,
		min_h = 0,
		items = "center",
		justify = "center",
		on_file_hover = zone.on_file_hover,
		on_file_drop = zone.on_file_drop,
		drop_when = zone.drop_when,
		on_drag_over = zone.on_drag_over,
		on_drag_leave = zone.on_drag_leave,
		on_hover = zone.on_hover,
		on_drop = zone.on_drop,
		-- Hokusai, Under the Wave off Kanagawa, ca. 1830–32. Ordered dither
		-- of The Met's public-domain JP1847 (metmuseum.org/art/collection/search/45434).
		ui.show(function(): boolean
			return not route.needs_project:get() and not art.showing:get()
		end, ui.div {
			id = "thread-home-wave",
			absolute = true,
			left = 0, top = 0, right = 0, bottom = 0,
			pointer_events = "none",
			aria_hidden = true,
			bg = "$pacific.inset.bg",
			ui.div {
				w_full = true,
				h_full = true,
				fade = function()
					return { 0, page.height or 0 }
				end,
				opacity = function(): number
					local _ = ui.theme.current:get()
					return if ui.theme.kind() == "light" then 0.19 else 0.24
				end,
				ui.image {
					src = "assets/composer/wave.png",
					w_full = true, h_full = true,
					fit = "cover",
					object_position = { 0.4, 0.12 },
					aria_hidden = true,
				},
			},
		}),
		ui.show(function(): boolean
			return not route.needs_project:get()
		end, ui.slot("thread.home", { w_full = true, items = "center", gap = "$space.3", mb = "$space.8" })),
		ui.show(function(): boolean
			return route.needs_project:get()
		end, ui.div { mt = ui.raw(-38, "half the title strip up: centred on the window, as the eye reads it"), first_project() }),
	}
end

return Home
