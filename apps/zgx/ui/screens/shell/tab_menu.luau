-- What a tab's menu adds for the split screen: share the screen with the tab showing, leave the split, change sides, and move along the row.

local fit = require("@app/screens/shell/fit")
local groups = require("@app/screens/panel/groups")
local state = require("@app/screens/panel/state")
local view = require("@app/screens/shell/view")

local M = {}

local function word(key: string): string
	return ui.t(key):get()
end

function M.entries(id: string): { any }
	local key = view.key:peek()
	local order = state.order(key)
	local at = table.find(order, id)
	if not at or #order < 2 then
		return {}
	end
	local out: { any } = {}
	local showing = state.of(key).active or state.THREAD
	local group = groups.of(state.groups(key), id)
	if group then
		table.insert(out, { label = word("panel.tab.switch_sides"), on_select = function()
			local here = table.find(group.ids, id) :: number
			state.swap(key, id, group.ids[here + 1] or group.ids[here - 1])
		end })
		table.insert(out, { label = word("panel.tab.take_out"), on_select = function()
			state.take_out(key, id)
		end })
	elseif id == showing then
		table.insert(out, { label = word("panel.tab.split"), icon = "split-columns", shortcut = "cmd+r", on_select = fit.toggle_split })
	elseif state.can_place(key, id, showing) then
		table.insert(out, { label = word("panel.tab.split_with"), icon = "split-columns", on_select = function()
			state.place(key, id, showing, "right")
			fit.record("right")
		end })
	end
	table.insert(out, { label = word("panel.tab.move_left"), disabled = at == 1, on_select = function()
		state.step(key, id, -1)
	end })
	table.insert(out, { label = word("panel.tab.move_right"), disabled = at == #order, on_select = function()
		state.step(key, id, 1)
	end })
	return out
end

return M
