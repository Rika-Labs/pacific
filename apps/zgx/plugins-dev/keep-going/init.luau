local pacific = require("./pacific")("keep-going")

pacific.service():on("continued", function(e)
	local title = e.thread
	local session = pacific.sessions()[e.thread]
	if session and session.title then
		title = session.title
	end
	pacific.toast(`Sent "continue" to {title}.`)
end)
