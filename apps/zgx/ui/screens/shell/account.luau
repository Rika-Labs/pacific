local api = require("@account/api")
local auth = require("@account/auth")
local cloud = require("@account/cloud")
local Menu = require("@ds/menu")
local Icon = require("@ds/icon")
local locale = require("@ds/locale")
local toast = require("@ds/toast")
local route = require("@app/screens/shell/route")
local boundary = require("@app/screens/shell/boundary")

local M = {}
local organizations = ui.state("shell_account_organizations", {} :: { api.Org })
local switching = ui.state("shell_switching_workspace", false)

-- The shell only needs the memberships. Leave members and invitations to Settings.
local revision = 0
ui.effect(function()
	local account = auth.account:get()
	revision += 1
	local mine = revision
	organizations:set({})
	if account.state ~= "signed_in" or not account.user then
		return
	end
	api.orgs():after(function(list: { api.Org })
		if mine == revision then
			organizations:set(list)
		end
	end, function() end)
end)

function M.workspace(): string?
	local id = auth.account:get().organization_id
	for _, org in organizations:get() do
		if org.organization_id == id then
			return org.name
		end
	end
	return nil
end

local function switch(org: api.Org)
	if switching:peek() or auth.account:peek().organization_id == org.organization_id then
		return
	end
	switching:set(true)
	api.choose_org(org.organization_id):after(function()
		switching:set(false)
		require("@app/screens/onboarding/state").last_org:set(org.organization_id)
		route.new_thread("none")
	end, function(err: any)
		switching:set(false)
		toast.show { title = locale.s("ds.account_row.switch_failed"), body = api.says(err.message), tone = "danger" }
	end)
end

function M.extra(close: () -> ()): Node
	local function action(icon: Icon.Name, key: string, run: () -> (), danger: boolean?): Node
		return Menu.Row {
			role = "menuitem",
			icon = icon,
			label = locale.s(key),
			danger = danger,
			on_click = function()
				close()
				run()
			end,
		}
	end
	local function workspaces(): Node
		local rows: { Node } = {}
		for _, org in organizations:peek() do
			table.insert(rows, Menu.Row {
				bare = true,
				label = org.name,
				checked = function(): boolean
					return auth.account:get().organization_id == org.organization_id
				end,
				on_click = function()
					close()
					switch(org)
				end,
			})
		end
		return ui.column {
			w_full = true,
			Menu.Rule(),
			Menu.Group {
				heading = locale.t("ds.account_row.switch_workspace"),
				ui.scroll {
					w_full = true,
					max_h = 150,
					overscroll = "contain",
					ui.column { w_full = true, gap = "$pacific.list.gap", table.unpack(rows) },
				},
			},
		}
	end
	return ui.column {
		w_full = true,
		Menu.Group {
			action("tuning", "settings.appearance.title", function()
				route.settings("appearance")
			end),
			ui.show(cloud.offered, action("wallet", "settings.billing.title", function()
				route.settings("billing")
			end)),
		},
		ui.presence(function(): string?
			local list = organizations:get()
			return if #list > 1 then tostring(#list) else nil
		end, workspaces),
		ui.show(auth.signed_in, ui.column {
			w_full = true,
			Menu.Rule(),
			Menu.Group {
				action("arrow-right", "settings.profile.sign_out.label", function()
					local profile = boundary.load("@app/screens/settings/profile")
					if profile then
						route.settings("profile")
						profile.confirm_sign_out()
					end
				end, true),
			},
		}),
	}
end

return M
