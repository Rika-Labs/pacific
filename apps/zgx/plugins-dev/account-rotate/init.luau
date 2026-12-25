local pacific = require("./pacific")("account-rotate")

local service = pacific.service()

service:on("rotating", function(e)
	if e.status == "waiting" then
		pacific.toast(`Claude Code is at {e.remaining}% ({e.window}). Switching to {e.to} when its threads finish.`)
	end
end)

service:on("rotated", function(e)
	pacific.toast(`Claude Code switched to {e.to}.`)
end)

service:on("stuck", function(e)
	pacific.toast(`Claude Code is at {e.remaining}% ({e.window}), and no other saved account has more left.`)
end)
