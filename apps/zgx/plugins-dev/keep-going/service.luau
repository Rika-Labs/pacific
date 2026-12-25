local pacific = require("./pacific")("keep-going")

local MARKER = "[continue]"

local function asks(reply: string?): boolean
	if type(reply) ~= "string" then
		return false
	end
	local last = ""
	for line in string.gmatch(reply, "[^\n]+") do
		if string.match(line, "%S") then
			last = line
		end
	end
	return string.match(last, "^%s*(.-)%s*$") == MARKER
end

pacific.on("turn.finished", function(e)
	if e.outcome ~= "completed" or not asks(e.reply) then
		return
	end
	local sent = pacific.send_message({ thread = e.thread, text = "continue" }):await()
	pacific.emit("continued", { thread = e.thread, delivery = sent.delivery })
end)
