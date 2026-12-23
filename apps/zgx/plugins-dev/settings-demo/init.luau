local pacific = require("./pacific")("settings-demo")

local show = pacific.setting("show")
local words = pacific.setting("words")
local tone = pacific.setting("tone")

pacific.on_setting(function(id: string, value: any, _was: any)
	pacific.toast(`Greeter: {id} is now {tostring(value)}`)
end)

local function check_words()
	local said = words:peek() or ""
	if string.match(said, "^%s*$") then
		pacific.set_status("words", { badge = "Empty", tone = "warning", text = "Say something, or it greets with nothing." })
	else
		pacific.set_status("words", nil)
	end
end
check_words()
pacific.on_setting(function(id: string)
	if id == "words" then
		check_words()
	end
end)

pacific.place {
	at = "#titlebar-actions",
	after = function(): Node
		return ui.text {
			id = "greeter",
			function(): string
				if not show:get() then
					return ""
				end
				local said = words:get() or ""
				return if tone:get() == "excited" then `{said}!` else said
			end,
			text_size = "$font.size.sm",
			color = "$text.secondary",
		}
	end,
}
