local pacific = require("./pacific")("keep-going")

pacific.service():on("continued", function(e)
	local title = e.chat
	local session = pacific.sessions()[e.chat]
	if session and session.title then
		title = session.title
	end
	pacific.toast(`Sent "continue" to {title}.`)
end)
