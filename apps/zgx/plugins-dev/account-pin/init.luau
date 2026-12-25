local pacific = require("./pacific")("account-pin")

local service = pacific.service()

service:on("pinned", function(e)
	pacific.toast(`A new Claude Code thread is running on {e.to}.`)
end)

service:on("lost", function(e)
	pacific.toast(`A saved account was removed; its threads run on the active account now.`)
end)
