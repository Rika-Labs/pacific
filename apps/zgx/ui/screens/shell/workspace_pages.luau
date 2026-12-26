-- First-party destinations share the shell's page history and tabs. Only
-- these two static modules can be selected by an incoming link.
local route = require("@app/screens/shell/route")
local locale = require("@ds/locale")
local boundary = require("@app/screens/shell/boundary")

local M = {}
local pages = ui.shared("plugins.pages", {} :: { any })

local function destination(id: string): any
	local drive = id == "drive"
	return {
		plugin = route.WORKSPACE,
		id = id,
		title = locale.s(if drive then "shell.page.drive" else "shell.page.automations"),
		icon = if drive then "folder-with-files" else "clock-circle",
		builtin = true,
	}
end

M.pages = ui.computed(function(): { any }
	local out = { destination("drive"), destination("automations") }
	for _, p in pages:get() or {} do
		if p.plugin ~= route.WORKSPACE then
			table.insert(out, p)
		end
	end
	return out
end)

function M.current(): any
	local c = route.thread:get()
	if c.name ~= "plugin" then
		return nil
	end
	for _, p in M.pages:get() do
		if c.plugin == p.plugin and (c.page == p.id or (p.builtin and string.split(c.page or "", ".")[1] == p.id)) then
			return p
		end
	end
	return nil
end

function M.render(page: string): Node?
	local id, initial = string.match(page, "^([a-z]+)%.?(.*)$")
	local module = if id == "drive" then "@app/screens/drive" elseif id == "automations" then "@app/screens/automations" else nil
	if not module then
		return nil
	end
	return boundary.screen(destination(id).title, module, function(Screen): Node
		return Screen {
			initial = if initial == "" then nil else initial,
			on_open_thread = route.open_thread_link,
		}
	end)
end

return M
