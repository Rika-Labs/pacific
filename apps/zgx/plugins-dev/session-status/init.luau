local pacific = require("./pacific")("session-status")

local WORDS: { [string]: string } = {
	working = "Working",
	input = "Waiting for you",
	approval = "Needs your approval",
	failed = "Stopped",
	done = "Done",
}

pacific.place {
	at = "#page-title",
	after = function(): Node
		local id = pacific.need("session").id
		return ui.text {
			id = "session-status",
			function(): string
				return WORDS[pacific.context_of("session", id).status or ""] or ""
			end,
			text_size = "$font.size.sm",
			color = "$text.secondary",
			tabular = true,
		}
	end,
}
