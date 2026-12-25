local pacific = require("./pacific")("notes-tool")

pacific.tool {
	name = "count_words",
	run = function(args: any): any
		local text = if type(args.text) == "string" then args.text else ""
		local words, lines = 0, 1
		for _ in string.gmatch(text, "%S+") do
			words += 1
		end
		for _ in string.gmatch(text, "\n") do
			lines += 1
		end
		return { words = words, lines = if text == "" then 0 else lines, characters = utf8.len(text) or #text }
	end,
}

pacific.tool {
	name = "open_thread",
	run = function(): any
		local session = pacific.context("session")
		if not session then
			return { open = false }
		end
		return { open = true, title = session.title or "Untitled" }
	end,
}
