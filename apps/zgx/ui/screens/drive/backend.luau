-- Translate the private Drive contract into Files' lazy folder and editor API.
local Store = require("@app/screens/drive/store")
local Workspace = require("@app/screens/files/workspace")

local M = {}

local function result(run: () -> any): any
	return {
		await = run,
		after = function(_, done: (any) -> (), failed: (any) -> ())
			ui.task(function()
				local ok, value = pcall(run)
				if ok then
					done(value)
				else
					failed({ message = Store.message(value) })
				end
			end)
		end,
	}
end

local function entries(s: Store.Store, list: { Store.Entry }): { any }
	local out = {}
	for _, e in list do
		Store.index(s, e)
		table.insert(out, {
			always_show = true, name = e.name, dir = e.dir == true, rev = e.rev, path = e.path, size = e.size,
			kind = if e.dir then "directory" else "file", ignored = false, readonly = false,
		})
	end
	return out
end

function M.connect(s: Store.Store, tabs: State<{ string }>): (Workspace.Workspace, Workspace.View)
	local api: any = {}
	local w = Workspace.get(s.key, { drive = api }, "Drive")
	local v = Workspace.view(w, s.key)
	local initial: Store.Entry? = nil
	local images: { [string]: string } = {}

	function api.list(path: string): any
		return result(function(): any
			local key = if path == "" then "." else path
			local cached = s.listings:peek()[key]
			local found = Store.request(s, "list", { path = path }, if cached then { entries = cached } else nil)
			if found.entries ~= cached then
				s.listings:set_key(key, found.entries)
			end
			return { entries = entries(s, found.entries), can_move = true, can_delete = true, truncated = false }
		end)
	end

	function api.search(query: string): any
		return result(function(): any
			local found = Store.request(s, "search", { query = query }, { entries = {} })
			return entries(s, found.entries)
		end)
	end

	function api.open_id(id: string)
		local file = Store.read(s, nil, id)
		if not s.edits:peek()[file.path] then
			initial = file
		end
		Workspace.place_found(w, entries(s, { file }))
		w.filter:set("")
		if v.active:peek() == file.path then
			Workspace.open(v, file.path)
		else
			v.active:set(file.path)
		end
		v.reveal:set(file.path)
	end

	function api.read(path: string): any
		return result(function(): any
			local file = if initial and initial.path == path then initial else Store.read(s, path)
			initial = nil
			local text = file.text
			if file.base64 then
				local decoded = Store.snapshot(file, true)
				text = decoded.text
				images[path] = decoded.src
			end
			return {
				path = path, text = text, size = file.size, hash = file.rev,
				encoding = if text == nil then "binary" else "utf8",
			}
		end)
	end

	function api.image(path: string): any
		return result(function(): any
			if images[path] then
				return { src = images[path] }
			end
			local decoded = Store.snapshot(Store.read(s, path), true)
			if not decoded.src then
				error(ui.t("drive.no_image"):get(), 0)
			end
			return decoded
		end)
	end

	function api.picture(path: string): string?
		return Store.picture(s, path)
	end

	function api.refresh()
		table.clear(images)
		s.pictures:set({})
		if not w.listed then
			Workspace.load(w, "")
		else
			Workspace.resync(w)
		end
	end

	function api.create(path: string, dir: boolean): any
		return result(function(): any
			local file = if dir then Store.request(s, "mkdir", { path = path })
				else Store.request(s, "write", { path = path, text = "" })
			Workspace.place_found(w, entries(s, { file }))
			return { status = "applied" }
		end)
	end

	function api.sync(path: string)
		local file = Store.flush(s, path)
		if file then
			w.info[path] = { rev = file.rev, kind = "file" }
			local meta = w.meta[path]
			if meta then
				meta.hash = file.rev
				w.kept:set_key({ "meta", path }, table.clone(meta))
			end
		end
	end

	function api.write(r: any): any
		-- Acknowledge the local save once. A delayed response from the server
		-- must never reset an editor that has since saved a newer version.
		Store.queue(s, r.path, r.text, r.hash)
		return result(function(): any
			ui.task(function()
				api.sync(r.path)
			end)
			return { status = "written", hash = r.hash, size = #r.text }
		end)
	end

	local function changed(path: string, to: string?)
		local function relocated(old: string): string?
			if not Store.under(old, path) then return old end
			return if to then to .. string.sub(old, #path + 1) else nil
		end
		local function update(state: State<{ string }>)
			local next_paths: { string } = {}
			for _, old in state:peek() do
				local new = relocated(old)
				if new and not table.find(next_paths, new) then
					table.insert(next_paths, new)
				end
			end
			state:set(next_paths)
		end
		update(tabs)
		update(w.folds)
		for old, place in w.places:peek() do
			if Store.under(old, path) then
				local new = relocated(old)
				w.places:set_key(old, nil)
				if new then w.places:set_key(new, place) end
			end
		end
		local current = v.active:peek()
		if current and Store.under(current, path) then
			local list = tabs:peek()
			v.active:set(relocated(current) or list[#list])
		end
		Store.invalidate(s, path)
		Workspace.load(w, Workspace.parent_of(path))
	end

	function api.protected(paths: { string }): string?
		for _, map in { w.dirty, w.drafts:peek(), s.edits:peek() } do
			for p in map do
				for _, path in paths do
					if Store.under(p, path) then
						return ui.t("drive.unsaved"):get()
					end
				end
			end
		end
		return nil
	end

	function api.move(r: any): any
		-- FileTree selects the new path immediately. Delay its read until
		-- Drive accepts the move, just as Files does for a newly made file.
		local before = v.active:peek()
		local waiting = if before and Store.under(before, r.from) then r.to .. string.sub(before, #r.from + 1) else nil
		if waiting then w.creating[waiting] = true end
		return result(function(): any
			local ok, file = pcall(Store.request, s, "move", { path = r.from, to = r.to, rev = r.rev })
			if waiting then w.creating[waiting] = nil end
			if not ok then
				-- FileTree applied the rename optimistically.
				changed(r.to, r.from)
				error(Store.message(file), 0)
			end
			changed(r.from, r.to)
			Workspace.place_found(w, entries(s, { file }))
			if file.dir then
				for _, node in w.model.nodes do
					if node.dir and node.parent >= 0 and node.loaded ~= false and Store.under(node.path, r.to) then
						Workspace.load(w, node.path)
					end
				end
			end
			local current = v.active:peek()
			if current and Store.under(current, r.to) then
				Workspace.open(v, current)
			end
			if Workspace.parent_of(r.to) ~= Workspace.parent_of(r.from) then
				Workspace.load(w, Workspace.parent_of(r.to))
			end
			return { status = "applied" }
		end)
	end

	function api.delete(r: any): any
		return result(function(): any
			Store.request(s, "delete", { path = r.path, rev = r.rev })
			changed(r.path)
			return { status = "applied" }
		end)
	end

	return w, v
end

return M
