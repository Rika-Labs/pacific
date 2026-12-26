ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()

local api = require("@app/screens/automations/api")
local sessions = require("@account/sessions")
local store = require("@app/screens/thread/store")
local Automations = require("@app/screens/automations")

sessions.now:set({
	state = "ready", here = "mac", devices = {
		{ id = "mac", name = "Laptop", here = true, platform = "macos", online = true },
		{ id = "linux", name = "Builder", here = false, platform = "linux", online = false },
	},
	projects = {
		{ id = "p", name = "Atlas", device = "mac", path = "/atlas", git = true },
		{ id = "gh", name = "Orion", device = "mac", path = "/orion", git = true, github = "acme/orion" },
	},
	threads = {
		{ id = "coord", title = "Platform", updated = 1, created = 1, role = "coordinator", device = "mac" },
		{ id = "t", title = "Weekly report", updated = 2, created = 1, device = "mac", project = "p", space = "coord", harness = "codex", model = "m" },
	},
} :: any)
store.catalog:set({
	state = "ready", harnesses = { { id = "codex", label = "Codex" } },
	models = { { value = "codex/m", label = "Model One", harness = "codex" } },
} :: any)
local catalog = ui.state("automations_catalog", "")
store.catalog_on = function(device: string?) catalog:set(device or "") end

local calls = ui.state("automations_calls", {} :: { any })
local opened = ui.state("automations_thread", "")
local record: any = {
	id = "a", name = "Daily digest", prompt = "Summarize changes", deviceId = "mac", projectId = "p",
	enabled = true, threadMode = "standing", threadId = "dedicated", nextRunAt = 1924992000000, lastRunAt = 1704067200000,
	triggers = { { type = "schedule", cron = "0 9 * * *", timezone = "America/Denver" }, { type = "webhook" } },
}
local history: { any } = {
	{ id = "failed", automationId = "a", status = "failed", createdAt = 1704067200000, trigger = "schedule", error = "Repository not found", threadId = "failed-thread" },
}
local fail = false
local delayed = false
local complete: (() -> ())? = nil
local initial = ui.state("automations_initial", "")
ui.command { id = "automations.deep_link", title = "Open detail", run = function() initial:set("a") end }
ui.command { id = "automations.delay", title = "Hold response", run = function() delayed = true end }
ui.command { id = "automations.finish", title = "Finish response", run = function()
	if complete then complete() end
end }
ui.command { id = "automations.fail", title = "Fail once", run = function() fail = true end }

api.call = function(action: string, body: any): any
	if action == "list" then assert(ui.json.encode(body) == "{}") end
	calls:push({ action = action, body = body })
	return { after = function(_, done, reject)
		local function answer()
			if fail then
				fail = false
				reject({ message = "Service unavailable" })
				return
			end
			if action == "list" then
				done({ automations = { record } })
			elseif action == "runs" then
				done({ runs = history })
			elseif action == "delete" then
				record = nil
				done({ ok = true })
			elseif action == "cancel" then
				history[#history].status = "cancelled"
				done({ ok = true })
			elseif action == "run" then
				local run = { id = "r", automationId = body.id, status = "queued", createdAt = 1704153600000, trigger = "manual" }
				table.insert(history, run)
				done({ run = run })
			else
				local url: string? = nil
				if action == "create" then
					record = table.clone(body)
					record.id = "b"
					if api.has(record, "webhook") then url = "https://example.test/new" end
					history = {}
				elseif action == "update" then
					for k, v in body do
						record[k] = if v == ui.null then nil else v
					end
				elseif action == "rotate_webhook" then
					url = "https://example.test/rotated"
				elseif action == "pause" or action == "resume" then
					record.enabled = action == "resume"
				else
					assert(action == "get", action)
				end
				done({ automation = record, webhookUrl = url })
			end
		end
		if delayed then
			delayed = false
			complete = answer
		else
			ui.after(0, answer)
		end
	end }
end

return ui.column {
	w_full = true, h_full = true, bg = "$background",
	ui.presence(function(): string return initial:get() end, function(value: string): Node
		return Automations { initial = value, on_open_thread = function(id: string) opened:set(id) end }
	end, { w_full = true, h_full = true }),
}
