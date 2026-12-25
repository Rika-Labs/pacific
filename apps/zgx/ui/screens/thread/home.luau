-- A new thread: the page under the composer as it floats a little over the page's middle (screens/thread/composer).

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
	return ui.column {
		id = "thread-home",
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
		ui.show(function(): boolean
			return not route.needs_project:get()
		end, ui.slot("thread.home", { w_full = true, items = "center", gap = "$space.3", mb = "$space.8" })),
		ui.show(function(): boolean
			return route.needs_project:get()
		end, ui.div { mt = ui.raw(-38, "half the title strip up: centred on the window, as the eye reads it"), first_project() }),
	}
end

return Home
