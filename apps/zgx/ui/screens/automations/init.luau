local ds = require("@ds")
local locale = require("@ds/locale")
local auth = require("@account/auth")
local store = require("@app/screens/thread/store")
local api = require("@app/screens/automations/api")
local detail = require("@app/screens/automations/detail")
local Form = require("@app/screens/automations/form")
local S = ds.Settings

type Props = { initial: string?, on_open_thread: ((id: string) -> ())? }

local function message(err: any): string
	if type(err) == "table" then
		err = err.message or err.error
	end
	return if type(err) == "string" and err ~= "" then err else locale.s("common.something_went_wrong")
end

local function scroll(content: Node, failure: State<string>?): Node
	return ui.scroll {
		id = "automations-page", w_full = true, grow = 1, min_h = 0, fade = { 16, 16 }, fade_overflow = true,
		ui.column {
			w_full = true, items = "center", px = "$space.5", pt = "$space.6", pb = "$space.6", gap = "$space.4",
			if failure then ui.show(function(): boolean return failure:get() ~= "" end, ui.text {
				failure, literal = true, role = "alert", wrap = true, text_size = "$font.size.md",
				color = "$pacific.tone.danger.ink", max_w = ui.theme.get("pacific.settings.measure") :: number?,
			}) else nil,
			content,
		},
	}
end

local Page = ui.component(function(props: Props): Node
	local page = ui.use_state("list")
	local items = ui.use_state({} :: { api.Automation })
	local selected = ui.use_state(nil :: api.Automation?)
	local runs = ui.use_state({} :: { api.Run })
	local busy = ui.use_state(false)
	local loading = ui.use_state(false)
	local failure = ui.use_state("")
	local secret = ui.use_state("")
	local version = 0
	local alive = true
	ui.on_cleanup(function()
		alive = false
	end)

	-- Reads can be superseded by navigation or a mutation. Only the latest
	-- request for this page may publish results, even after an org switch.
	local function invalidate()
		version += 1
		failure:set("")
		loading:set(false)
	end
	local function request(action: string, body: any, write: boolean, done: (result: any) -> ())
		if busy:peek() then return end
		invalidate()
		local mine = version
		local pending = if write then busy else loading
		pending:set(true)
		api.call(action, body):after(function(result: any)
			if alive and version == mine then
				pending:set(false)
				done(result)
			end
		end, function(err: any)
			if alive and version == mine then
				pending:set(false)
				failure:set(message(err))
			end
		end)
	end
	local function list()
		page:set("list")
		secret:set("")
		selected:set(nil)
		runs:set({})
		request("list", ui.object(), false, function(result)
			items:set(result.automations)
		end)
	end
	local function history(id: string)
		request("runs", { id = id }, false, function(result)
			local rows = table.clone(result.runs)
			table.sort(rows, function(a: api.Run, b: api.Run): boolean return a.createdAt > b.createdAt end)
			runs:set(rows)
		end)
	end
	local function open(id: string)
		request("get", { id = id }, false, function(result)
			selected:set(result.automation)
			if not api.has(result.automation, "webhook") then secret:set("") end
			page:set("detail")
			history(id)
		end)
	end
	local function save(action: string, body: any)
		request(action, body, true, function(result)
			local a = result.automation
			local old = selected:peek()
			if result.webhookUrl or not old or old.id ~= a.id or not api.has(a, "webhook") then
				secret:set(result.webhookUrl or "")
			end
			if not old or old.id ~= a.id then runs:set({}) end
			selected:set(a)
			page:set("detail")
			-- Update stores a newly added webhook without issuing its first URL.
			if action == "update" and old and not api.has(old, "webhook") and api.has(a, "webhook") and not result.webhookUrl then
				save("rotate_webhook", { id = a.id })
			else
				history(a.id)
			end
		end)
	end
	local function act(action: string, id: string)
		if action == "delete" then
			request(action, { id = id }, true, function()
				items:set({})
				list()
			end)
		elseif action == "run" then
			request(action, { id = id, requestId = store.new_id() }, true, function(result)
				runs:insert(1, result.run)
				open(id)
			end)
		elseif action == "cancel" then
			request(action, { id = id }, true, function()
				history((selected:peek() :: api.Automation).id)
			end)
		else
			save(action, { id = id })
		end
	end
	local function edit(kind: string)
		invalidate()
		page:set(kind)
	end

	local function catalog(): Node
		return S.Page {
			title = ui.t("automations.title"),
			description = ui.t("automations.intro"),
			trail = ui.row {
				gap = "$space.2", items = "center", flex_wrap = true,
				ds.Button { ui.t("common.reload"), tone = "ghost", disabled = loading, on_click = list },
				ds.Button { ui.t("automations.create"), on_click = function() edit("create") end },
			},
			ui.show(function(): boolean return #items:get() == 0 and failure:get() == "" end,
				S.Group {
					S.Row {
						icon = "clock-circle",
						label = function(): string return locale.s(if loading:get() then "common.loading" else "automations.empty") end,
						description = function(): string return if loading:get() then "" else locale.s("automations.empty_hint") end,
					},
				}),
			S.Each(items, function(initial: api.Automation, _: number, state: State<any>): Node
				local function item(): api.Automation return state:get() or initial end
				return S.Row {
					label = function(): string return item().name end,
					byline = function(): string return detail.summary(item(), false) end,
					description = function(): string return detail.times(item()) end,
					value = function(): string return locale.s(if item().enabled then "automations.active" else "automations.paused") end,
					on_click = function()
						invalidate()
						selected:set(item())
						page:set("detail")
						open(initial.id)
					end,
				}
			end, { key = function(a: api.Automation): string return a.id end }),
		}
	end

	local initial = props.initial
	ui.on_mount(function()
		if initial and initial ~= "" then open(initial) else list() end
	end)

	local function body(kind: string): Node
		if kind == "list" then
			return scroll(catalog(), failure)
		elseif kind == "detail" then
			local original = selected:peek() :: api.Automation
			return scroll(detail.Page {
				current = function(): api.Automation return selected:get() or original end,
				runs = runs, secret = secret, busy = busy, loading = loading,
				back = list, refresh = function() open(original.id) end, act = act,
				edit = function(duplicate: boolean) edit(if duplicate then "duplicate" else "edit") end,
				on_open_thread = props.on_open_thread,
			}, failure)
		end
		return Form {
			source = selected:peek(), duplicate = kind == "duplicate", busy = busy, error = failure,
			scroll = scroll, save = save, cancel = function()
				invalidate()
				if selected:peek() then
					page:set("detail")
					open((selected:peek() :: api.Automation).id)
				else
					list()
				end
			end,
		}
	end
	return ui.presence(function(): string return page:get() end, body, { w_full = true, grow = 1, min_h = 0 })
end)

return function(props: Props): Node
	return ui.presence(function(): string
		local account = auth.account:get()
		return `{account.user and account.user.id or ""}/{account.organization_id or ""}`
	end, function(): Node
		return Page(props)
	end, { w_full = true, h_full = true, grow = 1, min_w = 0, min_h = 0 })
end
