-- One private Drive per signed-in account and organization, independent of
-- the machine or session currently selected in the shell.
local ds = require("@ds")
local IconButton = require("@ds/icon_button").IconButton
local FileIcon = require("@ds/file_icons")
local TabStrip = require("@ds/tab_strip")
local auth = require("@account/auth")
local sessions = require("@account/sessions")
local Files = require("@app/screens/files")
local Workspace = require("@app/screens/files/workspace")
local shared = require("@app/screens/thread/shared")
local Store = require("@app/screens/drive/store")
local Backend = require("@app/screens/drive/backend")

type Props = { initial: string?, on_open_thread: ((string) -> ())? }

local function button(icon: any, key: string, click: () -> ()): Node
	return IconButton {
		icon = icon, label = ui.t(key), tooltip = ds.Locale.s(key),
		size = "lg", on_click = click,
	}
end

local function tab_bar(v: Workspace.View, tabs: State<{ string }>): Node
	local offset = ui.use_state(0)
	local frame = ui.ref()
	local width = 154
	local function close(path: string)
		local list = table.clone(tabs:peek())
		local i = table.find(list, path)
		if i then
			table.remove(list, i)
			tabs:set(list)
			if v.active:peek() == path then
				v.active:set(list[i] or list[i - 1])
			end
		end
	end
	ui.effect(function()
		local i = table.find(tabs:get(), v.active:get() or "")
		if i then
			local left, right = (i - 1) * width, i * width
			local room = frame.width or 0
			if left < offset:peek() then
				offset:set(left)
			elseif room > 0 and right > offset:peek() + room then
				offset:set(right - room)
			end
		end
	end)
	return ui.scroll_x {
		ref = frame, offset = offset, grow = 1, min_w = 0, h = TabStrip.height,
		ui.each(tabs, function(path: string): Node
			local name = Workspace.base_name(path)
			local function selected(): boolean
				return v.active:get() == path
			end
			return ui.row {
				w = width, shrink = 0, h = TabStrip.height, items = "center",
				px = "$space.1", rounded = "$radius.md",
				bg = function(): string
					return if selected() then "$pressed" else "#00000000"
				end,
				hover = { bg = "$hover" },
				ui.button {
					role = "tab", selected = selected, label = path, grow = 1, min_w = 0, h_full = true,
					items = "center", gap = "$space.2", px = "$space.1", cursor = "pointer",
					on_click = function()
						v.active:set(path)
					end,
					FileIcon { name = name, size = 15 },
					ui.text {
						name, literal = true, truncate = true, min_w = 0, grow = 1,
						text_size = "$font.size.sm",
						color = function(): string
							return if selected() then "$text.primary" else "$text.secondary"
						end,
					},
					ui.show(function(): boolean
						return if selected() then v.dirty:get() else v.w.drafts:get()[path] ~= nil
					end, function(): Node return ui.div { w = 6, h = 6, rounded = "$radius.full", bg = "$accent" } end),
				},
				IconButton {
					icon = "close-thin", size = "sm", tone = "quiet",
					label = ui.t("drive.close", { name = name }),
					on_click = function()
						close(path)
					end,
				},
			}
		end, { key = function(path: string): string return path end, direction = "row", items = "center" }),
	}
end

local function page(s: Store.Store, props: Props): Node
	local tabs = ui.persist(`{s.key}:tabs`, {} :: { string })
	local last = ui.persist(`{s.key}:active`, nil :: string?)
	local w, v = Backend.connect(s, tabs)
	local api = w.target.drive
	w.folds = ui.persist(`{s.key}:folds`, {} :: { string })
	w.offset = ui.persist(`{s.key}:offset`, 0)
	w.filter = ui.persist(`{s.key}:filter`, "")
	w.places = ui.persist(`{s.key}:places`, {} :: any)
	w.drafts = ui.persist(`{s.key}:drafts`, {} :: any)
	local shown = ui.persist(`{s.key}:tree`, true)
	local issue = ui.use_state(nil :: string?)
	local picking = ui.use_state(false)
	local chosen = ui.use_state("")
	local attachments: { string } = {}
	local function work(run: () -> ())
		ui.task(function()
			local ok, err = pcall(run)
			if not ok and Store.current(s) then
				issue:set(Store.message(err))
			end
		end)
	end

	local function retry()
		issue:set(nil)
		work(function()
			for path in s.edits:peek() do
				api.sync(path)
			end
			api.refresh()
		end)
	end

	local function upload(dir: string)
		work(function()
			local files = ui.open_files({ multiple = true, title = ui.t("drive.upload"):get() }):await()
			for _, file in files do
				local path = if dir == "" then file.name else `{dir}/{file.name}`
				local data = ui.read_file(file, { base64 = true }):await()
				local created = Store.request(s, "write", { path = path, base64 = data })
				Workspace.place_found(w, { created })
				Workspace.load(w, dir)
				v.active:set(path)
				v.reveal:set(path)
			end
		end)
	end

	local function download(path: string)
		work(function()
			local out = ui.save_file({ name = Workspace.base_name(path), title = ui.t("drive.download"):get() }):await()
			if out then
				local file = Store.read(s, path)
				ui.write_file(out, if file.base64 then { base64 = file.base64 } else assert(file.text)):await()
			end
		end)
	end

	local function copy_link(path: string)
		work(function()
			local file = s.entries[path]
			if not file or not file.id or file.id == "" then
				file = Store.read(s, path)
			end
			if file.id == "" then
				error(ui.t("drive.no_link"):get(), 0)
			end
			ui.clipboard.write(`pacific://open/drive/{file.id}`)
			ds.toast.show { title = ui.t("drive.copied"):get(), tone = "success" }
		end)
	end

	local function threads(): { any }
		local out = {}
		for _, t in sessions.now:get().threads do
			table.insert(out, { value = t.id, label = t.title })
		end
		return out
	end

	local function add(paths: { string })
		for _, path in paths do
			local id = w.model.by_path[path]
			if id and w.model.nodes[id].dir then
				issue:set(ui.t("drive.files_only"):get())
				return
			end
		end
		attachments = paths
		local list = sessions.now:peek().threads
		chosen:set(if list[1] then list[1].id else "")
		picking:set(true)
	end

	local function attach()
		local id, paths = chosen:peek(), attachments
		work(function()
			local files = {}
			for _, path in paths do
				local file = Store.read(s, path)
				local src = Store.snapshot(file, false).src
				table.insert(files, { name = file.name, path = src, size = file.size })
			end
			if Store.current(s) then
				shared.attach_files(files, id)
				if props.on_open_thread then
					props.on_open_thread(id)
				end
			end
		end)
	end

	local function menu(path: string, kind: string): { any }
		if kind == "folder" then
			return { { label = ui.t("drive.upload_here"):get(), on_select = function() upload(path) end } }
		end
		return {
			{ label = ui.t("drive.copy_link"):get(), on_select = function() copy_link(path) end },
			{ label = ui.t("drive.download"):get(), on_select = function() download(path) end },
		}
	end
	local function active(run: (string) -> ()): () -> ()
		return function()
			local path = v.active:peek()
			if path then run(path) end
		end
	end

	local function pending(): string?
		local edits = s.edits:get()
		local first = nil
		for path, edit in edits do
			if edit.conflict then return path end
			if edit.error then first = path end
		end
		return first
	end
	local function conflict(): boolean
		local path = pending()
		return path ~= nil and s.edits:get()[path].conflict == true
	end
	local function preserve()
		local path = pending()
		if path then
			work(function()
				local copy = Store.save_copy(s, path)
				Workspace.place_found(w, { copy })
				Workspace.load(w, Workspace.parent_of(path))
				v.active:set(copy.path)
			end)
		end
	end

	if not v.active:peek() then
		v.active:set(last:peek())
	end
	ui.effect(function()
		local path = v.active:get()
		last:set(path)
		if path and not table.find(tabs:peek(), path) then
			tabs:push(path)
		end
	end)
	local restored = w.listed
	ui.after(0, function()
		if next(s.edits:peek()) or restored then
			retry()
		end
		local id = props.initial
		if id and id ~= "" then
			work(function() api.open_id(id) end)
		end
	end)
	local connection = sessions.now:peek().connection
	ui.effect(function()
		local now = sessions.now:get().connection
		if now ~= connection then
			connection = now
			if s.offline:peek() or next(s.edits:peek()) then
				retry()
			end
		end
	end)

	return ui.column {
		id = "drive-page", w_full = true, h_full = true, min_h = 0,
		ui.row {
			w_full = true, h = 42, shrink = 0, px = "$space.2", gap = "$space.1", items = "center",
			border_sides = { 0, 0, 1, 0 }, border_color = "$border",
			ui.text { ui.t("drive.title"), text_size = "$font.size.md", weight = "$font.weight.medium", color = "$text.primary", mx = "$space.2" },
			tab_bar(v, tabs),
			ui.show(function(): boolean return v.active:get() ~= nil end, ui.row {
				button("chat-round-line", "drive.add", active(function(path: string) add({ path }) end)),
				button("copy", "drive.copy_link", active(copy_link)),
				button("download", "drive.download", active(download)),
			}),
			button("upload-minimalistic", "drive.upload", function() upload("") end),
			button("refresh", "drive.refresh", retry),
		},
		ui.show(function(): boolean return issue:get() ~= nil end, ds.Banner {
			edge = true, tone = "warning", title = function(): string return issue:get() or "" end,
			on_dismiss = function() issue:set(nil) end,
		}),
		ui.show(conflict, ds.Banner {
			edge = true, tone = "warning",
			title = function(): string return ui.t("drive.conflict", { path = pending() or "" }):get() end,
			body = ui.t("drive.conflict_body"),
			action = { label = ui.t("drive.copy"), on_click = preserve },
		}),
		ui.show(function(): boolean return not conflict() and (pending() ~= nil or s.offline:get()) end, ds.Banner {
			edge = true, tone = "warning",
			title = function(): string
				local path = pending()
				return if path then ui.t("drive.queued", { path = path }):get() else ui.t("drive.offline"):get()
			end,
			body = function(): string
				local path = pending()
				return if path then s.edits:get()[path].error or "" else ""
			end,
			action = { label = ui.t("common.retry"), on_click = retry },
		}),
		ui.column {
			grow = 1, min_h = 0, w_full = true,
			Files.folder(w, v, {
				tree_shown = shown, on_add_to_thread = add, more_menu = menu,
				on_open_in_new_tab = function(path: string) v.active:set(path) end,
			}),
		},
		ds.Dialog {
			open = picking, title = ui.t("drive.add"),
			confirm = { label = ui.t("drive.attach"), on_click = attach, disabled = function(): boolean return chosen:get() == "" end },
			ds.Select { value = chosen, label = ui.t("drive.conversation"), options = threads, w_full = true },
			ui.show(function(): boolean return #sessions.now:get().threads == 0 end, ui.text {
				ui.t("drive.no_threads"), wrap = true, color = "$text.secondary",
			}),
		},
	}
end

return ui.component(function(props: Props): Node
	return ui.presence(function(): string
		return Store.scope(auth.account:get()) or ""
	end, function(key: string): Node
		if key == "" then
			return ds.EmptyState { title = ui.t("drive.signed_out") :: any, icon = "folder", fill = true }
		end
		return page(Store.get(key), props)
	end, { w_full = true, grow = 1, min_h = 0 })
end)
