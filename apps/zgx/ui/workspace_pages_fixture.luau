-- Exercise navigation independently of the account and its network state.
local boundary: any = require("@app/screens/shell/boundary")
local load_screen = boundary.load
boundary.load = function(module: string)
	if module == "@app/screens/drive" or module == "@app/screens/automations" then
		return function(props: any): Node
			return ui.column {
				ui.text { module },
				ui.text { props.initial or "root" },
			}
		end
	end
	return load_screen(module)
end
local shell = require("./shell_fixture")
ui.command {
	id = "open-drive-document",
	title = "Follow Drive link",
	run = function()
		ui.shared("app.link", {} :: any):set({ seq = 1, drive = "file-123" })
	end,
}
return shell
