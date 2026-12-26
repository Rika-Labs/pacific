ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
local auth = require("@account/auth")
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local Artifact = require("@app/screens/spaces/artifact")
local route = require("@app/screens/shell/route") :: any
local Store = require("@app/screens/drive/store")
local shared = require("@app/screens/thread/shared")
local Drive = require("@app/screens/drive")

auth.account:set({ state = "signed_in", env = "test", user = { id = "me", email = "me@example.com" }, organization_id = "team" })
sessions.now:set({
	state = "ready", here = "local", devices = {}, projects = {}, archived = {}, places = { pinned = {}, sections = {} }, places_ready = true,
	threads = {
		{ id = "t1", device = "cloud", title = "Cloud chat", updated = 1, created = 1 },
		{ id = "t2", device = "local", title = "Local chat", updated = 1, created = 1 },
		{
			id = "space", device = "sleeping", title = "Offline Space", role = "coordinator", updated = 1, created = 1,
			artifacts = {
				{ id = "doc", title = "Cloud journal", at = 1, drive_id = "id3" },
				{ id = "old", title = "Legacy document", at = 1 },
				{ id = "cloud", title = "Cloud", at = 1 },
			},
		},
	},
})

local calls = ui.state("drive_calls", "")
local offline = ui.state("drive_offline", false)
local delay = ui.state("drive_delay", false)
local initial = ui.state("drive_initial", "")
local visible = ui.state("drive_visible", true)
local attached = ui.state("drive_attached", "")
local saved = ui.state("drive_saved", "")
local function note(s: string)
	calls:append("|" .. s)
end

local files: { [string]: any } = {}
local serial = 0
local function put(path: string, text: string?, dir: boolean?, base64: string?): any
	serial += 1
	local f = {
		name = string.match(path, "[^/]+$"), path = path, text = text, dir = dir == true,
		base64 = base64, size = #(text or base64 or ""), rev = `r{serial}`, id = if files[path] then files[path].id else `id{serial}`,
	}
	files[path] = f
	return f
end
put("notes.txt", "original")
put("Projects", nil, true)
local journal = put("Projects/cloud.md", "# Cloud journal\n\n![a](../photo.png)")
journal.artifactId, journal.threadId = "cloud", "space"
put("photo.png", nil, false, "cG5n")
put("local.txt", "local device")

local function perform(action: string, body: any): any
	local path = body.path
	note(`{action}:{path or body.id or body.query or ""}:{body.rev or ""}`)
	if offline:peek() then error("offline", 0) end
	if action == "list" or action == "search" then
		local entries = {}
		for p, f in files do
			local parent = string.match(p, "^(.*)/[^/]+$") or ""
			if (action == "list" and parent == path) or (action == "search" and string.find(p, body.query, 1, true)) then
				local entry = table.clone(f)
				entry.text, entry.base64 = nil, nil
				table.insert(entries, entry)
			end
		end
		return { entries = entries }
	elseif action == "read" then
		if body.id then
			for _, f in files do
				if f.id == body.id then return table.clone(f) end
			end
		end
		if path and files[path] then return table.clone(files[path]) end
		error("404 not found", 0)
	end
	local existing = files[path]
	if (existing and existing.rev ~= body.rev) or (not existing and body.rev) then
		error("409 conflict", 0)
	end
	if action == "delete" then
		files[path] = nil
		return { ok = true }
	elseif action == "move" then
		files[path] = nil
		existing.path, existing.name = body.to, string.match(body.to, "[^/]+$")
		files[body.to] = existing
		if existing.dir then
			for child, nested in table.clone(files) do
				if string.sub(child, 1, #path + 1) == path .. "/" then
					nested.path = body.to .. string.sub(child, #path + 1)
					files[child] = nil
					files[nested.path] = nested
				end
			end
		end
		return existing
	elseif action == "write" or action == "mkdir" then
		saved:set(body.text or body.base64 or "")
		return put(path, body.text, action == "mkdir", body.base64)
	end
	error(action)
end

Store.call = function(action: string, body: any): any
	return { await = function(): any
		while action == "write" and delay:peek() do ui.sleep(5):await() end
		ui.sleep(3):await()
		return perform(action, body)
	end }
end
Store.snapshot = function(file: any, preview: boolean): any
	note(`snapshot:{file.path}:{tostring(preview)}`)
	return { src = "assets/pictures/tiny.png" }
end

route.open_drive = function(id: string)
	note("open:" .. id)
	initial:set(id)
end
spaces.artifact = function(_space: string, artifact: string): any
	note("legacy:" .. artifact)
	return { after = function(_, ok: (string) -> (), fail: () -> ())
		if artifact == "old" then ok("# Legacy text") else fail() end
	end }
end
ui.command { id = "drive_switch", title = "Switch Drive", run = function()
	local current = table.clone(auth.account:peek())
	current.organization_id = if current.organization_id == "team" then "other" else "team"
	auth.account:set(current)
end }
ui.command { id = "drive_changed", title = "Edit elsewhere", run = function() put("notes.txt", "remote text") end }
ui.command { id = "drive_hide", title = "Leave Drive", run = function() visible:set(false) end }
ui.command { id = "drive_show", title = "Return to Drive", run = function() visible:set(true) end }

return ui.presence(function(): string
	return if visible:get() then initial:get() else "away"
end, function(key: string): Node
	if key == "away" then return ui.div {} end
	local artifact = string.match(key, "^artifact/(.+)$")
	if artifact then return Artifact.Page { space = "space", artifact = artifact } end
	return Drive {
		initial = key,
		on_open_thread = function(id: string)
			attached:set(id .. ":" .. shared.peek_cargo(id)[1].name)
		end,
	}
end, { w_full = true, h_full = true })
