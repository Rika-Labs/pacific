-- An artifact a space has written, on a tab of its own: its markdown at a reading width, fetched as it changes.

local ds = require("@ds")
local locale = require("@ds/locale")
local IconButton = require("@ds/icon_button").IconButton
local Markdown = require("@ds/markdown")
local status = require("@ds/status")
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local route = require("@app/screens/shell/route")
local prefs = require("@app/screens/settings/prefs")

local M = {}

type Text = { at: number?, text: string?, failed: boolean? }
local texts = ui.state("space_artifact_texts", {} :: { [string]: Text })

function M.find(space: string, id: string): sessions.Artifact?
	for _, a in spaces.artifacts(space) do
		if a.id == id then
			return a
		end
	end
	return nil
end

local function read(space: string, artifact: sessions.Artifact)
	local key = `{space}/{artifact.id}`
	local held = texts:peek()[key]
	if held and held.at == artifact.at and held.text then
		return
	end
	texts:set_key(key, { at = artifact.at, text = if held then held.text else nil })
	spaces.artifact(space, artifact.id):after(function(text: any)
		texts:set_key(key, { at = artifact.at, text = if type(text) == "string" then text else "" })
	end, function()
		texts:set_key(key, { at = artifact.at, failed = true })
	end)
end

M.Page = ui.component(function(props: { space: string, artifact: string }): Node
	local space, id = props.space, props.artifact
	local key = `{space}/{id}`
	local function held(): Text?
		return texts:get()[key]
	end
	local function look()
		local a = M.find(space, id)
		if a then
			read(space, a)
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
					IconButton {
						icon = "copy",
						label = ui.t("spaces.panel.copy"),
						tooltip = locale.s("spaces.panel.copy"),
						size = "sm",
						tone = "quiet",
						on_click = function()
							local h = texts:peek()[key]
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
								local thread = string.match(target, "^pacific%-chat:([%w%-_]+)$")
								if thread then
									route.open_thread_link(thread, space)
								end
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
