--!strict

local pacific = require("./pacific")("github")
local Badge = require("./badge")
local CardRow = require("./card_row")
local pulls = require("./pulls")(pacific)
local watch = require("./watch")(pacific, pulls)
local Viewer = require("./viewer")(pacific, pulls)
local Board = require("./board")(pacific, pulls, Viewer)
require("./notices")(pacific, watch)

pacific.place {
	at = ".session-title",
	after = function(): Node
		local id = pacific.need("session").id
		local show_pr = pacific.live("sidebar_show_pr")
		local pr = watch.pr(id)
		local panel = pacific.context("panel")
		return ui.show(function(): boolean
			return show_pr() ~= false and pr() ~= nil
		end, Badge {
			words = pacific,
			pr = pr,
			on_open = function()
				local now = pr()
				if now and panel then
					pacific.open({ session = id })
					panel.open_tab {
						kind = "github-pr",
						title = if now.title and now.title ~= "" then now.title else `#{now.number}`,
						icon = "pull-request",
						data = { url = now.url, number = now.number, session = id },
					}
				end
			end,
		})
	end,
}

pacific.place {
	at = ".session-card-end",
	after = function(): Node
		local pr = watch.pr(pacific.need("session").id)
		return ui.show(function(): boolean
			return pr() ~= nil
		end, CardRow(pr))
	end,
}

local GitSlot = require("./git_slot")(pacific, watch)
pacific.place {
	at = "slot:git.branch",
	after = GitSlot.build,
}

require("./git_history")(pacific, pulls)

pacific.place {
	at = "slot:pacific.panel.details",
	after = require("./panel_row")(pacific, watch),
}

pacific.tab("github-pr", function(tab: any): Node
	return Viewer { tab = tab }
end)

pacific.page {
	id = "pulls",
	title = pacific.t("page.pulls"),
	icon = "pull-request",
	build = function(page: any): Node
		return Board { page = page, panel = pacific.context("panel") }
	end,
}
