local pacific = require("./pacific")("session-words")

local KEYS: { [string]: string } = {
	working = "status.working",
	input = "status.input",
	approval = "status.approval",
	failed = "status.failed",
	done = "status.done",
}

pacific.place {
	at = "#page-title",
	after = function(): Node
		local id = pacific.need("session").id
		return ui.text {
			id = "session-words",
			function(): string
				local key = KEYS[pacific.context_of("session", id).status or ""]
				return if key then pacific.s(key) else ""
			end,
			text_size = "$font.size.sm",
			color = "$text.secondary",
		}
	end,
}
