local ds = require("@ds")
local locale = require("@ds/locale")
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local store = require("@app/screens/thread/store")
local api = require("@app/screens/automations/api")
local triggers = require("@app/screens/automations/triggers")

local CUSTOM = "__custom__"
type Options = { { value: string, label: string } }
type Props = {
	source: api.Automation?,
	duplicate: boolean,
	busy: State<boolean>,
	error: State<string>,
	scroll: (Node) -> Node,
	cancel: () -> (),
	save: (action: string, body: any) -> (),
}

local function trim(text: string): string
	return text:match("^%s*(.-)%s*$") or ""
end

local function option(key: string, value: string?): any
	return { label = locale.s(`automations.{key}`), value = value or "" }
end

-- Keep stored choices visible even while the session index or device catalog is offline.
local function choices(items: Options, current: string): Options
	for _, item in items do
		if item.value == current then
			return items
		end
	end
	table.insert(items, { value = current, label = current })
	return items
end

local function target(id: string): string
	for _, device in sessions.devices:get() do
		if device.id == id and (device.cloud or device.platform == "cloud") then
			return "cloud"
		end
	end
	return if id:sub(1, 6) == "cloud-" then "cloud" else id
end

local function devices(): Options
	local items: Options = {}
	for _, d in sessions.computers(sessions.devices:get(), true) do
		local label = if d.online == false and not d.here then locale.s("automations.offline", { device = d.name }) else d.name
		table.insert(items, { value = d.id, label = label })
	end
	table.insert(items, option("cloud", "cloud"))
	return items
end

local function pair(left: Node, right: Node): Node
	return ui.row {
		w_full = true, gap = "$space.3", flex_wrap = true, items = "start",
		ui.column { grow = 1, basis = 0, min_w = 180, left },
		ui.column { grow = 1, basis = 0, min_w = 180, right },
	}
end

return ui.component(function(props: Props): Node
	local source = props.source
	local editing = source ~= nil and not props.duplicate
	local title = if source then source.name else ""
	local name = ui.use_state(if props.duplicate then locale.s("automations.copy_name", { name = title }) else title)
	local prompt = ui.use_state(if source then source.prompt else "")
	local device = ui.use_state(if source then source.deviceId or "cloud" else sessions.here:peek() or "cloud")
	local project = ui.use_state(if source then source.projectId or "" else "")
	local space = ui.use_state(if source then source.spaceId or "" else "")
	local agent = ui.use_state(if source then source.harness or "" else "")
	local model = ui.use_state(if source then source.model or "" else "")
	local custom_agent, custom_model = ui.use_state(""), ui.use_state("")
	local mode = ui.use_state(if source then source.threadMode else "new")
	local thread = ui.use_state(if source and source.threadMode == "existing" then source.threadId or "" else "")
	local builder, read = triggers(source, editing)
	local request_id = if editing then nil else store.new_id()
	local previous = (store.catalog:peek() :: any).device
	ui.effect(function()
		store.catalog_on(device:get())
	end)
	ui.on_cleanup(function()
		store.catalog_on(previous)
	end)

	ui.on_mount(function()
		if store.catalog:peek().state ~= "ready" and device:peek() == sessions.here:peek() then
			store.load_catalog()
		end
	end)

	local function available(p: sessions.Project, id: string): boolean
		return if id == "cloud" then p.github ~= nil and p.github ~= "" else p.device == id
	end
	local function projects(): Options
		local items = { option("none") }
		for _, p in sessions.projects:get() do
			if available(p, device:get()) then
				table.insert(items, { value = p.id, label = p.name })
			end
		end
		return choices(items, project:get())
	end
	local function coordinators(): Options
		local items = { option("none") }
		for _, c in spaces.all:get() do
			table.insert(items, { value = c.id, label = if c.title ~= "" then c.title else c.id })
		end
		return choices(items, space:get())
	end
	local function threads(): Options
		local items = { option("choose_thread") }
		for _, c in sessions.now:get().threads do
			table.insert(items, { value = c.id, label = if c.title ~= "" then c.title else c.id })
		end
		return choices(items, thread:get())
	end
	local function pick_thread(id: string)
		for _, c in sessions.now:peek().threads do
			if c.id == id then
				device:set(target(c.device))
				project:set(c.project or "")
				space:set(c.space or "")
				agent:set(c.harness or "")
				model:set(c.model or "")
				break
			end
		end
	end
	local function harnesses(): Options
		local items = { option("default") }
		for _, h in store.catalog:get().harnesses do
			table.insert(items, { value = h.id, label = h.label })
		end
		table.insert(items, option("custom_agent", CUSTOM))
		return choices(items, agent:get())
	end
	local function models(): Options
		local items = { option("default") }
		for _, m in store.catalog:get().models do
			if m.harness == agent:get() then
				local prefix = m.harness .. "/"
				local id = if m.value:sub(1, #prefix) == prefix then m.value:sub(#prefix + 1) else m.value
				table.insert(items, { value = id, label = m.label })
			end
		end
		table.insert(items, option("custom_model", CUSTOM))
		return choices(items, model:get())
	end

	local function validate(): string
		if trim(name:get()) == "" or trim(prompt:get()) == "" then
			return locale.s("automations.required")
		elseif mode:get() == "existing" and thread:get() == "" then
			return locale.s("automations.thread_required")
		elseif (agent:get() == CUSTOM and trim(custom_agent:get()) == "") or (model:get() == CUSTOM and trim(custom_model:get()) == "") then
			return locale.s("automations.agent_required")
		end
		local _, problem = read()
		return problem or ""
	end
	local function save()
		if props.busy:peek() or validate() ~= "" then
			return
		end
		local body: { [string]: any } = {
			name = trim(name:peek()), prompt = prompt:peek(), threadMode = mode:peek(), triggers = read(),
		}
		local function optional(key: string, value: string)
			if value ~= "" then
				body[key] = value
			elseif editing then
				body[key] = ui.null
			end
		end
		optional("deviceId", device:peek())
		optional("projectId", project:peek())
		optional("spaceId", space:peek())
		optional("harness", if agent:peek() == CUSTOM then trim(custom_agent:peek()) else agent:peek())
		optional("model", if model:peek() == CUSTOM then trim(custom_model:peek()) else model:peek())
		if mode:peek() == "existing" then
			body.threadId = thread:peek()
		elseif not source or source.threadMode ~= "standing" or mode:peek() ~= "standing" then
			-- Leave a standing thread under server ownership, including its first assignment.
			optional("threadId", "")
		end
		if editing and source then
			body.id = source.id
		else
			body.enabled = not source or source.enabled
			body.requestId = request_id
		end
		props.save(if editing then "update" else "create", body)
	end
	local function actions(): Node
		return ui.row {
			items = "center", gap = "$space.2", flex_wrap = true, justify = "end",
			ds.Button { ui.t("common.cancel"), tone = "ghost", disabled = props.busy, on_click = props.cancel },
			ds.Button {
				if editing then ui.t("common.save") else ui.t("automations.save"),
				disabled = function(): boolean return props.busy:get() or validate() ~= "" end,
				busy = props.busy, on_click = save,
			},
		}
	end
	local fields = ds.Settings.Page {
		title = if editing then ui.t("automations.edit") else ui.t("automations.create"),
		ds.Settings.Group {
			ui.column {
				w_full = true, p = "$space.4", gap = "$space.3",
				ds.TextField { label = ui.t("automations.name"), value = name, w_full = true, autofocus = true },
				ds.TextArea {
					label = ui.t("automations.prompt"), placeholder = ui.t("automations.prompt_hint"),
					value = prompt, rows = 4, max_rows = 12, w_full = true,
				},
			},
		},
		builder,
		ds.Settings.Section {
			title = ui.t("automations.where"),
			ds.Settings.Group {
				ui.column {
					p = "$space.4", gap = "$space.3", w_full = true,
					ds.Select {
						label = ui.t("automations.device"), value = device, w_full = true,
						options = function(): Options return choices(devices(), device:get()) end,
						on_change = function(id: string)
							for _, c in sessions.now:peek().threads do
								if c.id == thread:peek() and target(c.device) ~= id then thread:set("") end
							end
							for _, p in sessions.projects:peek() do
								if p.id == project:peek() and available(p, id) then
									return
								end
							end
							project:set("")
						end,
						hint = function(): string
							return locale.s(if device:get() == "cloud" then "automations.cloud_hint" else "automations.local_hint")
						end,
					},
					pair(ds.Select { label = ui.t("automations.project"), value = project, options = projects, w_full = true },
						ds.Select { label = ui.t("automations.space"), value = space, options = coordinators, w_full = true }),
					pair(ds.Select {
						label = ui.t("automations.agent"), value = agent, options = harnesses, w_full = true,
						on_change = function() model:set("") end,
					}, ds.Select { label = ui.t("automations.model"), value = model, options = models, w_full = true }),
					ui.show(function(): boolean return agent:get() == CUSTOM end,
						ds.TextField { label = ui.t("automations.agent_id"), value = custom_agent, w_full = true }),
					ui.show(function(): boolean return model:get() == CUSTOM end,
						ds.TextField { label = ui.t("automations.model_id"), value = custom_model, w_full = true }),
					ds.Select {
						label = ui.t("automations.thread"), value = mode, w_full = true,
						options = function(): Options
							return { option("new", "new"), option("standing", "standing"), option("existing", "existing") }
						end,
					},
					ui.show(function(): boolean return mode:get() == "existing" end, ds.Select {
						name = ui.t("automations.choose_thread"), value = thread, options = threads, w_full = true,
						on_change = pick_thread,
					}),
				},
			},
		},
	}
	return ui.column {
		w_full = true, grow = 1, min_h = 0, items = "center",
		props.scroll(fields),
		ui.column {
			w_full = true, items = "center", px = "$space.5", py = "$space.4",
			ui.row {
				w_full = true, max_w = ui.theme.get("pacific.settings.measure") :: number?,
				gap = "$space.3", px = ds.Settings.inset(), items = "center", justify = "end", flex_wrap = true,
				ui.show(function(): boolean return props.error:get() ~= "" or validate() ~= "" end, ui.text {
					function(): string return if props.error:get() ~= "" then props.error:get() else validate() end,
					grow = 1, basis = 0, min_w = 144, wrap = true, literal = true, text_size = "$font.size.sm",
					color = function(): string
						return if props.error:get() ~= "" then "$pacific.tone.danger.ink" else "$text.secondary"
					end,
				}),
				actions(),
			},
		},
	}
end)
