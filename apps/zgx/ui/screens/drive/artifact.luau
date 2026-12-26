-- A Space can be on a sleeping machine. Prefer its stable Drive reference.
-- Older Space summaries only contain the artifact id and title.
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local Store = require("@app/screens/drive/store")

local M = {}

local function matches(file: Store.Entry, space: sessions.Thread, artifact: sessions.Artifact): boolean
	if file.dir or (file.threadId and file.threadId ~= space.id) then
		return false
	end
	if file.artifactId and file.threadId then
		return file.artifactId == artifact.id
	end
	-- Never open a file from another Space on a title match alone.
	local project, folder = string.match(file.path, "^Projects/([^/]+)/spaces/([^/]+)/")
	if not project or (folder ~= space.id and folder ~= space.title) then
		return false
	end
	if project ~= space.project then
		local found = false
		for _, p in sessions.now:peek().projects do
			if p.id == space.project and p.name == project then
				found = true
			end
		end
		if not found then return false end
	end
	return file.artifactId == artifact.id or file.name == artifact.id .. ".md" or file.name == artifact.title .. ".md"
end

function M.read(s: Store.Store, id: string, artifact: sessions.Artifact): Store.Entry?
	if artifact.drive_id then
		return Store.read(s, nil, artifact.drive_id)
	elseif artifact.drive_path then
		return Store.read(s, artifact.drive_path)
	end
	local space = spaces.known(id)
	if not space then return nil end
	for _, file in s.previews:peek() do
		if matches(file, space, artifact) then
			return Store.read(s, nil, file.id)
		end
	end
	for _, query in { artifact.id, artifact.title } do
		local found = Store.request(s, "search", { query = query })
		for _, file in found.entries do
			if matches(file, space, artifact) then
				local read = table.clone(Store.read(s, nil, file.id))
				read.artifactId, read.threadId = artifact.id, id
				Store.remember(s, read)
				return read
			end
		end
	end
	return nil
end

return M
