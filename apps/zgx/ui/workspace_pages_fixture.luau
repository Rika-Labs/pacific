-- Exercise navigation independently of the account and its network state.
local boundary: any = require("@app/screens/shell/boundary")
local load_screen = boundary.load
boundary.load = function(module: string)
	if module == "@app/screens/drive" then
		return function(props: any): Node
			return ui.column {
				ui.text { module },
				ui.text { props.initial or "root" },
			}
		end
	end
	return load_screen(module)
end
local api = require("@app/screens/automations/api")
local record = {
	id = "daily", name = "Daily report", prompt = "Report", deviceId = "mac", threadMode = "new",
	enabled = true, triggers = { { type = "manual" } },
}
api.call = function(action: string, body: any): any
	return { after = function(_, done)
		if action == "list" then
			done({ automations = { record } })
		elseif action == "get" then
			assert(body.id == record.id)
			done({ automation = record })
		elseif action == "runs" then
			done({ runs = {
				{ id = "run", automationId = record.id, status = "completed", createdAt = 1704067200000, threadId = "a2" },
			} })
		else
			error(action)
		end
	end }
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
