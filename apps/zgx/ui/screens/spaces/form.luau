-- The space's two dialogs: a new space (its name, goal, project and model) and its goal, edited.

local ds = require("@ds")
local locale = require("@ds/locale")
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local route = require("@app/screens/shell/route")
local view: any = require("@app/screens/shell/view")
local store = require("@app/screens/thread/store")
local shared = require("@app/screens/thread/shared")

local M = {}

local NO_PROJECT = "none"
local NAME_MAX, GOAL_MAX = 200, 2000

local open = ui.state("space_form_open", false)
local used = ui.state("space_form_used", false)
local name = ui.state("space_form_name", "")
local goal = ui.state("space_form_goal", "")
local project = ui.state("space_form_project", NO_PROJECT)
local model = ui.state("space_form_model", nil :: string?)
local effort = ui.state("space_form_effort", nil :: string?)
local fast = ui.state("space_form_fast", false)
local options = ui.state("space_form_options", {} :: { [string]: string })
local busy = ui.state("space_form_busy", false)
local failed = ui.state("space_form_failed", nil :: string?)
local asked_of = ui.state("space_form_catalog", nil :: string?)
local had = ui.state("space_form_catalog_had", nil :: string?)

local goal_open = ui.state("space_goal_open", false)
local goal_of = ui.state("space_goal_of", nil :: string?)
local goal_text = ui.state("space_goal_text", "")

local defaults: State<any> = shared.defaults

local function trim(s: string): string
	return string.match(s, "^%s*(.-)%s*$") or ""
end

local function hosts(): { [string]: sessions.Device }
	local out: { [string]: sessions.Device } = {}
	for _, d in sessions.computers(sessions.devices:get(), true) do
		out[d.id] = d
	end
	return out
end

local function project_of(id: string?): sessions.Project?
	for _, p in sessions.projects:get() do
		if p.id == id then
			return p
		end
	end
	return nil
end

local function device_now(): string?
	local p = project_of(project:get())
	return if p then p.device else sessions.here:get()
end

local function pick(m: any, level: string?)
	model:set(m.value)
	effort:set(level or m.effort)
end

ui.effect(function()
	local on = open:get()
	local device = device_now()
	if not on then
		return
	end
	if asked_of:peek() ~= device then
		asked_of:set(device)
		store.catalog_on(device)
	end
end)

ui.effect(function()
	if not open:get() then
		return
	end
	local models = store.catalog:get().models
	local first: any = nil
	for _, m in models do
		if m.value == model:peek() then
			return
		end
		if m.default and first == nil then
			first = m
		end
	end
	first = first or models[1]
	if first then
		pick(first)
	end
end)

ui.effect(function()
	if open:get() or asked_of:peek() == nil then
		return
	end
	asked_of:set(nil)
	store.catalog_on(had:peek())
end)

function M.open()
	local mine = hosts()
	local chosen = NO_PROJECT
	local now = route.project:peek()
	if now and now.device and mine[now.device] then
		chosen = now.id
	else
		for _, p in sessions.projects:peek() do
			if mine[p.device] and mine[p.device].here then
				chosen = p.id
				break
			end
		end
	end
	local d: { [string]: any } = defaults:peek() or {}
	ui.batch(function()
		name:set("")
		goal:set("")
		project:set(chosen)
		model:set(d.model)
		effort:set(d.effort)
		fast:set(d.fast == true)
		options:set(d.options or {})
		busy:set(false)
		failed:set(nil)
		had:set((store.catalog:peek() :: any).device)
		used:set(true)
		open:set(true)
	end)
	if store.catalog:peek().state ~= "ready" then
		store.load_catalog()
	end
end

function M.edit_goal(id: string)
	local c = spaces.get(id)
	if not c then
		return
	end
	ui.batch(function()
		goal_of:set(id)
		goal_text:set(c.goal or "")
		used:set(true)
		goal_open:set(true)
	end)
end

local function ready(): boolean
	return trim(name:get()) ~= "" and model:get() ~= nil and not busy:get()
end

local function create()
	local title = trim(name:peek())
	if title == "" or model:peek() == nil or busy:peek() then
		return
	end
	local harness: string? = nil
	for _, m in store.catalog:peek().models do
		if m.value == model:peek() then
			harness = m.harness
			break
		end
	end
	local into = project_of(project:peek())
	busy:set(true)
	failed:set(nil)
	spaces.create({
		id = store.new_id(),
		name = string.sub(title, 1, NAME_MAX),
		goal = string.sub(trim(goal:peek()), 1, GOAL_MAX),
		project = if into then into.id else nil,
		device = sessions.here:peek(),
		pick = {
			harness = harness,
			model = model:peek(),
			effort = effort:peek(),
			fast = fast:peek(),
			options = options:peek(),
			access = (defaults:peek() or {} :: any).access or "full",
		},
	}):after(function(id: any)
		busy:set(false)
		open:set(false)
		if view.panels then
			view.panels:set_key(id, true)
		end
		route.open_session(id)
		shared.focus:add(1)
	end, function(err: any)
		busy:set(false)
		failed:set(if err == "offline" then "spaces.form.offline" else "spaces.form.failed")
	end)
end

local function labelled(text: string, node: Node, hint: string?): Node
	return ui.column {
		w_full = true,
		gap = "$space.1",
		ui.text { ui.t(text), text_size = "$font.size.sm", weight = "$font.weight.medium", color = "$text.secondary" },
		node,
		if hint then ui.text { ui.t(hint), w_full = true, wrap = true, text_size = "$font.size.xs", color = "$text.tertiary" } else nil,
	}
end

local function projects(): { any }
	local mine = hosts()
	local out: { any } = {}
	for _, p in sessions.projects:get() do
		local d = mine[p.device]
		if d then
			local l: any = route.look(p.id) or { hue = route.hue(p.id) }
			table.insert(out, {
				value = p.id,
				label = p.name,
				hue = l.hue,
				src = l.src,
				emoji = l.emoji,
				project = p.id,
				hint = if d.here then nil else d.name,
			})
		end
	end
	table.insert(out, { value = NO_PROJECT, label = locale.s("spaces.form.no_project"), icon = "folder" })
	return out
end

local function new_dialog(): Node
	return ds.Dialog {
		open = open,
		title = ui.t("spaces.form.title") :: any,
		body = ui.t("spaces.form.body") :: any,
		size = "md",
		hold = function(): boolean
			return busy:get()
		end,
		confirm = {
			label = ui.t("spaces.form.create") :: any,
			on_click = create,
			disabled = function(): boolean
				return not ready()
			end,
			keep_open = true,
			busy = function(): boolean
				return busy:get()
			end,
		},
		build = function(): Node
			local accounts = shared.model_accounts(device_now)
			return ui.column {
				id = "space-form",
				w_full = true,
				gap = "$space.4",
				ds.TextField {
					value = name,
					label = ui.t("spaces.form.name"),
					placeholder = ui.t("spaces.form.name_placeholder"),
					autofocus = true,
					w_full = true,
				},
				ds.TextArea {
					value = goal,
					label = ui.t("spaces.form.goal"),
					placeholder = ui.t("spaces.form.goal_placeholder"),
					rows = 2,
					max_rows = 6,
					dictation = false,
					w_full = true,
				},
				labelled(
					"spaces.form.project",
					ds.Dropdown {
						value = project :: any,
						items = projects,
						tone = "filled",
						search = true,
					}
				),
				labelled(
					"spaces.form.model",
					ui.row {
						id = "space-form-model",
						ds.ModelPicker {
							model = model,
							effort = effort,
							fast = fast,
							options = options,
							tone = "filled",
							harnesses = function(): any
								return store.catalog:get().harnesses
							end,
							models = function(): any
								return store.catalog:get().models
							end,
							loading = function(): boolean
								return (store.catalog:get() :: any).complete ~= true
							end,
							accounts = accounts.accounts,
							account_group = accounts.account_group,
							on_account = accounts.on_account,
							on_accounts_open = accounts.on_accounts_open,
							placement = { side = "bottom", align = "start", offset = 6 },
						},
					},
					"spaces.form.model_hint"
				),
				ui.show(function(): boolean
					return failed:get() ~= nil
				end, ui.text {
					function(): string
						local key = failed:get()
						return if key then locale.s(key) else ""
					end,
					role = "alert",
					w_full = true,
					wrap = true,
					text_size = "$font.size.sm",
					color = "$danger",
				}),
			}
		end,
	}
end

local function goal_dialog(): Node
	return ds.Dialog {
		open = goal_open,
		title = ui.t("spaces.goal.title") :: any,
		size = "sm",
		confirm = {
			label = ui.t("spaces.goal.save") :: any,
			on_click = function()
				local id = goal_of:peek()
				if not id then
					return
				end
				spaces.set_goal(id, string.sub(trim(goal_text:peek()), 1, GOAL_MAX)):after(function() end, function()
					ds.toast.show { title = locale.s("spaces.goal.failed"), tone = "danger" }
				end)
			end,
		},
		build = function(): Node
			return ds.TextArea {
				value = goal_text,
				label = ui.t("spaces.goal.label"),
				placeholder = ui.t("spaces.form.goal_placeholder"),
				rows = 3,
				max_rows = 8,
				autofocus = true,
				dictation = false,
				w_full = true,
			}
		end,
	}
end

function M.Dialogs(): Node
	return ui.presence(function(): string?
		return if used:get() then "dialogs" else nil
	end, function(): Node
		return ui.column { new_dialog(), goal_dialog() }
	end)
end

return M
