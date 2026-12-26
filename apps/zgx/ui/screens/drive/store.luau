-- Account-scoped Drive data. Only a successful guarded write can retire a
-- queued edit. The bounded preview cache can be discarded independently.
local auth = require("@account/auth")
local paths = require("@app/screens/files/paths")
local M = {}

export type Entry = {
	id: string, path: string, name: string, rev: string, size: number?, dir: boolean?,
	updatedAt: number?, text: string?, base64: string?, mime: string?,
	artifactId: string?, threadId: string?,
}
export type Edit = { text: string, rev: string, requestId: string, conflict: boolean?, error: string? }
export type Store = {
	key: string,
	entries: { [string]: Entry },
	listings: State<{ [string]: { Entry } }>,
	previews: State<{ Entry }>,
	edits: State<{ [string]: Edit }>,
	offline: State<boolean>,
	syncing: { [string]: boolean },
	pictures: State<{ [string]: string | false }>,
	loading: { [string]: boolean },
}

function M.scope(account: auth.Account): string?
	local user = account.user
	if account.state ~= "signed_in" or not user or not account.organization_id then
		return nil
	end
	return `drive:{account.env}:{account.organization_id}:{user.id}`
end

local stores: { [string]: Store } = {}
function M.get(key: string): Store
	local store = stores[key]
	if not store then
		store = {
			key = key,
			entries = {},
			listings = ui.persist(`{key}:listings`, {} :: { [string]: { Entry } }),
			previews = ui.persist(`{key}:previews`, {} :: { Entry }),
			edits = ui.persist(`{key}:edits`, {} :: { [string]: Edit }),
			offline = ui.state(`{key}:offline`, false),
			syncing = {},
			pictures = ui.state(`{key}:pictures`, {} :: { [string]: string | false }),
			loading = {},
		}
		stores[key] = store
	end
	return store
end

function M.current(store: Store): boolean
	return store.key == M.scope(auth.account:peek())
end

function M.call(action: string, body: any): any
	return ui.call("drive." .. action, body)
end

function M.snapshot(file: Entry, preview: boolean): any
	return ui.call("files.drive_snapshot", {
		name = file.name, base64 = file.base64, text = file.text, preview = preview,
	}):await()
end

function M.message(err: any): string
	if type(err) == "table" and err.status then
		return `{err.status} {err.message or err.error or ""}`
	end
	return if type(err) == "table" or type(err) == "userdata" then tostring(err.message or err) else tostring(err)
end

local function offline(reason: string): boolean
	local lower = string.lower(reason)
	for _, word in { "offline", "network", "connect", "timed out", "timeout", "unreachable", "unavailable", "transport", "502", "503", "504" } do
		if string.find(lower, word, 1, true) then
			return true
		end
	end
	return false
end

-- Edge revisions are integers. The shared Files editor and its draft
-- history compare opaque string revisions. Edge accepts both on writes.
local function entry_revision(entry: any): any
	if type(entry.rev) ~= "number" then return entry end
	local copy = table.clone(entry)
	copy.rev = tostring(entry.rev)
	return copy
end

function M.request(s: Store, action: string, body: any, cached: any?): any
	if not M.current(s) then
		error(ui.t("drive.signed_out"):get(), 0)
	end
	local ok, value = pcall(function(): any
		return M.call(action, body):await()
	end)
	if not M.current(s) then
		error(ui.t("drive.signed_out"):get(), 0)
	end
	if not ok then
		local reason = M.message(value)
		if offline(reason) then
			s.offline:set(true)
			if cached ~= nil then
				return cached
			end
		end
		error(reason, 0)
	end
	s.offline:set(false)
	if value.entries then
		local reply = table.clone(value)
		reply.entries = {}
		for _, entry in value.entries do
			table.insert(reply.entries, entry_revision(entry))
		end
		return reply
	end
	return entry_revision(value)
end

local MAX_PREVIEWS = 24
local CACHE_BYTES = 12 * 1024 * 1024
local function weight(file: Entry): number
	return #(file.text or file.base64 or "")
end

function M.index(s: Store, file: Entry)
	local meta = table.clone(file)
	meta.text, meta.base64 = nil, nil
	s.entries[file.path] = meta
end

function M.remember(s: Store, file: Entry)
	M.index(s, file)
	local kept = {}
	local size = weight(file)
	if size <= CACHE_BYTES then
		table.insert(kept, file)
	else
		size = 0
	end
	for _, older in s.previews:peek() do
		if #kept >= MAX_PREVIEWS then
			break
		end
		if older.id ~= file.id and older.path ~= file.path and size + weight(older) <= CACHE_BYTES then
			table.insert(kept, older)
			size += weight(older)
		end
	end
	s.previews:set(kept)
end

function M.under(path: string, dir: string): boolean
	return path == dir or string.sub(path, 1, #dir + 1) == dir .. "/"
end

function M.invalidate(s: Store, path: string)
	local kept = {}
	for _, f in s.previews:peek() do
		if not M.under(f.path, path) then
			table.insert(kept, f)
		end
	end
	s.previews:set(kept)
	for p in s.entries do
		if M.under(p, path) then
			s.entries[p] = nil
		end
	end
	for p in s.pictures:peek() do
		if M.under(p, path) then
			s.pictures:set_key(p, nil)
		end
	end
	for p in s.listings:peek() do
		if M.under(p, path) then
			s.listings:set_key(p, nil)
		end
	end
end

function M.cached(s: Store, path: string?, id: string?): Entry?
	for _, f in s.previews:peek() do
		if (id and f.id == id) or (path and f.path == path) then
			return f
		end
	end
	return nil
end

function M.read(s: Store, path: string?, id: string?): Entry
	if not M.current(s) then
		error(ui.t("drive.signed_out"):get(), 0)
	end
	local edit = if path then s.edits:peek()[path] else nil
	if edit and path then
		local known = s.entries[path] or M.cached(s, path)
		return {
			id = if known then known.id else "", path = path, name = paths.base_name(path),
			text = edit.text, rev = edit.rev, size = #edit.text,
		}
	end
	local old = M.cached(s, path, id)
	local file = M.request(s, "read", { path = path, id = id }, old)
	if file ~= old then
		M.remember(s, file)
	else
		M.index(s, file)
	end
	return file
end

-- Both Markdown surfaces resolve relative paths inside this account's tree.
function M.picture(s: Store, path: string): string?
	local pictures = s.pictures:get()
	local src = pictures[path]
	if src ~= nil or s.loading[path] then
		return src or nil
	end
	local count = 0
	for _ in s.loading do count += 1 end
	for _ in pictures do count += 1 end
	if count < 32 then
		s.loading[path] = true
		ui.task(function()
			local ok, snapshot = pcall(function(): any
				return M.snapshot(M.read(s, path), true)
			end)
			s.loading[path] = nil
			s.pictures:set_key(path, if ok then snapshot.src or false else false)
		end)
	end
	return nil
end

local function request_id(): string
	return `desktop-{os.time()}-{math.random(1, 1000000000)}-{math.random(1, 1000000000)}`
end

function M.queue(s: Store, path: string, text: string, rev: string)
	local previous = s.edits:peek()[path]
	s.edits:set_key(path, {
		text = text, rev = if previous then previous.rev else rev, requestId = request_id(),
		conflict = if previous then previous.conflict else nil,
	})
end

-- A second save can arrive while the first request is in flight. Keep the
-- newer text and advance its guard only after this client's own write.
function M.flush(s: Store, path: string): Entry?
	if s.syncing[path] then
		return nil
	end
	local saved: Entry? = nil
	while true do
		local sent = s.edits:peek()[path]
		if not sent or sent.conflict then
			return saved
		end
		s.syncing[path] = true
		local ok, result = pcall(M.request, s, "write", {
			path = path, text = sent.text, rev = sent.rev, requestId = sent.requestId,
		})
		s.syncing[path] = nil
		local now = s.edits:peek()[path]
		if not now then
			return saved
		end
		if not ok then
			local reason = M.message(result)
			local failed = table.clone(now)
			failed.error = reason
			failed.conflict = string.find(reason, "409", 1, true) ~= nil
				or string.find(string.lower(reason), "conflict", 1, true) ~= nil
				or string.find(reason, "404", 1, true) ~= nil
			s.edits:set_key(path, failed)
			return saved
		end
		local file = table.clone(result)
		file.text = sent.text
		M.remember(s, file)
		saved = file
		if sent.requestId == now.requestId then
			s.edits:set_key(path, nil)
			return saved
		end
		local more = table.clone(now)
		more.rev = file.rev
		s.edits:set_key(path, more)
	end
end

function M.save_copy(s: Store, path: string): Entry
	local edit = s.edits:peek()[path]
	local stem, ext = string.match(path, "^(.+)%.([^/%.]+)$")
	local suffix = if ext then "." .. ext else ""
	local copy = `{stem or path} (conflict {string.sub(edit.requestId, -8)}){suffix}`
	local file = table.clone(M.request(s, "write", { path = copy, text = edit.text, requestId = "copy-" .. edit.requestId }))
	file.text = edit.text
	M.remember(s, file)
	if s.edits:peek()[path] and s.edits:peek()[path].requestId == edit.requestId then
		s.edits:set_key(path, nil)
		M.invalidate(s, path)
	end
	return file
end

return M
