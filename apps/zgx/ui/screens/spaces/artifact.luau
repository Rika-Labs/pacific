-- An artifact a space has written, on a tab of its own: its markdown at a reading width, fetched as it changes.

local ds = require("@ds")
local locale = require("@ds/locale")
local IconButton = require("@ds/icon_button").IconButton
local Markdown = require("@ds/markdown")
local status = require("@ds/status")
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local route = require("@app/screens/shell/route")
local FileLinks = require("@app/screens/thread/file_links")
local auth = require("@account/auth")
local Workspace = require("@app/screens/files/workspace")
local Store = require("@app/screens/drive/store")
local DriveArtifact = require("@app/screens/drive/artifact")
local prefs = require("@app/screens/settings/prefs")

local M = {}

type Text = { path: string?, drive: string?, at: number?, text: string?, failed: boolean? }
local texts = ui.state("space_artifact_texts", {} :: { [string]: Text })

function M.find(space: string, id: string): sessions.Artifact?
	for _, a in spaces.artifacts(space) do
		if a.id == id then
			return a
		end
	end
	return nil
end

local function read(key: string, scope: string?, space: string, artifact: sessions.Artifact)
	local held = texts:peek()[key]
	if held and held.at == artifact.at and held.text then
		return
	end
	texts:set_key(key, { at = artifact.at, text = if held then held.text else nil })
	local function latest(): boolean
		local now = texts:peek()[key]
		return now ~= nil and now.at == artifact.at and Store.scope(auth.account:peek()) == scope
	end
	local function original()
		spaces.artifact(space, artifact.id):after(function(text: any)
			if latest() then
				texts:set_key(key, { at = artifact.at, text = if type(text) == "string" then text else "" })
			end
		end, function()
			if latest() then
				texts:set_key(key, { at = artifact.at, failed = true })
			end
		end)
	end
	if not scope then
		original()
		return
	end
	local store = Store.get(scope)
	ui.task(function()
		local ok, file = pcall(DriveArtifact.read, store, space, artifact)
		if not latest() then return end
		if ok and file and file.text then
			texts:set_key(key, { at = artifact.at, text = file.text, drive = file.id, path = file.path })
		else
			original()
		end
	end)
end

M.Page = ui.component(function(props: { space: string, artifact: string }): Node
	local space, id = props.space, props.artifact
	local function key(): string
		return `{Store.scope(auth.account:get()) or "local"}/{space}/{id}`
	end
	local function held(): Text?
		return texts:get()[key()]
	end
	local function look()
		local a = M.find(space, id)
		if a then
			read(key(), Store.scope(auth.account:peek()), space, a)
		end
	end
	ui.effect(look)
	local function kind(): string
		local h = held()
		return if h and h.text then "text" elseif h and h.failed then "failed" else "loading"
	end
	return ui.scroll {
		id = "space-artifact",
		w_full = true,
		grow = 1,
		min_h = 0,
		overscroll = "contain",
		fade = { 24, 24 },
		fade_overflow = true,
		ui.column {
			w_full = true,
			items = "center",
			ui.column {
				w_full = true,
				max_w = function(): number
					return prefs.conversation_width:get()
				end,
				px = "$space.6",
				pt = "$space.6",
				pb = "$space.8",
				gap = "$space.4",
				ui.row {
					w_full = true,
					gap = "$space.2",
					items = "center",
					ui.text {
						function(): string
							local a = M.find(space, id)
							return if a and a.at then locale.s("spaces.panel.updated", { ago = locale.ago(status.since(a.at)) }) else ""
						end,
						literal = true,
						grow = 1,
						min_w = 0,
						truncate = true,
						text_size = "$font.size.sm",
						color = "$text.tertiary",
					},
					ui.show(function(): boolean
						local h = held()
						return h ~= nil and h.drive ~= nil
					end, IconButton {
						icon = "folder-with-files",
						label = ui.t("drive.open"),
						tooltip = locale.s("drive.open"),
						size = "sm",
						tone = "quiet",
						on_click = function()
							local h = held()
							if h and h.drive then
								local route = require("@app/screens/shell/route") :: any
								route.open_drive(h.drive)
							end
						end,
					}),
					IconButton {
						icon = "copy",
						label = ui.t("spaces.panel.copy"),
						tooltip = locale.s("spaces.panel.copy"),
						size = "sm",
						tone = "quiet",
						on_click = function()
							local h = held()
							if h and h.text then
								ui.clipboard.write(h.text)
								ds.toast.show { title = locale.s("spaces.panel.copied"), tone = "success" }
							end
						end,
					},
				},
				ui.presence(kind, function(which: string): Node
					if which == "loading" then
						return ui.column { w_full = true, gap = "$space.3", ds.Skeleton { w_full = true }, ds.Skeleton { w = "80%" }, ds.Skeleton { w = "60%" } }
					elseif which == "failed" then
						return ds.EmptyState {
							title = ui.t("spaces.panel.artifact_failed") :: any,
							size = "sm",
							action = { label = ui.t("common.retry") :: any, on_click = look },
						}
					end
					return ui.div {
						w_full = true,
						selectable = true,
						Markdown {
							open = function(target: string)
								local drive = FileLinks.drive_id(target)
								if drive then
									route.open_drive(drive)
									return
								end
								local thread = string.match(target, "^pacific%-chat:([%w%-_]+)$")
								if thread then
									route.open_thread_link(thread, space)
								end
							end,
							image = function(src: string): string?
								local h = held()
								local scope = Store.scope(auth.account:get())
								if h and h.path and scope then
									local path = Workspace.relative(h.path, src)
									if path then return Store.picture(Store.get(scope), path) end
								end
								return nil
							end,
							text = function(): string
								local h = held()
								return (h and h.text) or ""
							end,
						},
					}
				end, { w_full = true }),
			},
		},
	}
end)

return M
