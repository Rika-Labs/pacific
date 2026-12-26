-- Use the real shell and page components with in-memory account responses.
local auth = require("@account/auth")
local Store = require("@app/screens/drive/store")
local document = { id = "file-123", path = "draft.txt", name = "draft.txt", rev = 7, size = 5, dir = false }
local content = ui.state("test_drive_content", "Hello")
Store.call = function(action: string, body: any): any
	return { await = function(): any
		ui.sleep(3):await()
		if action == "list" then
			return { entries = { table.clone(document) } }
		elseif action == "read" then
			assert(body.id == document.id or body.path == document.path)
			local file: any = table.clone(document)
			file.text = content:peek()
			return file
		elseif action == "write" then
			assert(body.path == document.path and tonumber(body.rev) == document.rev)
			document.rev += 1
			document.size = #body.text
			content:set(body.text)
			return table.clone(document)
		end
		error(action)
	end }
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
-- The shell fixture stubs local filesystem calls. Drive needs the real
-- Files adapter so its own in-memory backend receives requests.
local files = require("@app/screens/files/api") :: any
local adapter = table.clone(files)
local shell = require("./shell_fixture")
for name, f in adapter do
	if type(f) == "function" then
		local stub = files[name]
		files[name] = function(target: any, ...: any)
			if type(target) == "table" and target.drive then
				return f(target, ...)
			end
			return stub(target, ...)
		end
	end
end
auth.account:set({ state = "signed_in", env = "test", user = { id = "me", email = "me@example.com" }, organization_id = "team" })
ui.command {
	id = "open-drive-document",
	title = "Follow Drive link",
	run = function()
		ui.shared("app.link", {} :: any):set({ seq = 1, drive = "file-123" })
	end,
}
return shell
