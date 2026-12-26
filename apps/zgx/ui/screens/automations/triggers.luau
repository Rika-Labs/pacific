local ds = require("@ds")
local locale = require("@ds/locale")
local api = require("@app/screens/automations/api")
local schedule = require("@app/screens/automations/schedule")

local function numbers(first: number, last: number): { any }
	local result = {}
	for n = first, last do
		local label = if first == 0 then string.format("%02d", n) else tostring(n)
		table.insert(result, { value = label, label = label })
	end
	return result
end

local function weekdays(): { any }
	local result = {}
	for day = 0, 6 do
		table.insert(result, { value = tostring(day), label = locale.s("time.weekday_short", { d = tostring(day + 1) }) })
	end
	return result
end

local function frequencies(): { any }
	local options = {}
	for _, kind in { "hourly", "daily", "weekly", "monthly", "custom" } do
		table.insert(options, { value = kind, label = locale.s(`automations.{kind}`) })
	end
	return options
end

type Entry = { id: string, cron: string, timezone: string }
type Draft = { cron: string, timezone: string, valid: boolean }
local function editor(entry: Entry, drafts: State<{ [string]: Draft }>, remove: () -> ()): Node
	local p = schedule.pattern(entry.cron)
	local frequency = ui.use_state(p.frequency)
	local hour = ui.use_state(p.hour)
	local minute = ui.use_state(p.minute)
	local weekday = ui.use_state(p.weekday)
	local day = ui.use_state(p.day)
	local custom = ui.use_state(p.custom)
	local zone = ui.use_state(entry.timezone)
	local cron = ui.computed(function(): string
		return schedule.cron({
			frequency = frequency:get(), hour = hour:get(), minute = minute:get(),
			weekday = weekday:get(), day = day:get(), custom = custom:get(),
		})
	end)
	local start = (os.time() // 86400 + 1) * 86400
	local samples = ui.computed(function(): { string }
		return schedule.examples(cron:get(), start) or {}
	end)
	local function timezone(): string
		return zone:get():match("^%s*(.-)%s*$") or ""
	end
	local function valid(): boolean
		return #samples:get() > 0 and timezone():match("^[%w_+%-%/]+$") ~= nil
	end
	ui.effect(function()
		drafts:set_key(entry.id, { cron = cron:get(), timezone = timezone(), valid = valid() })
	end)
	local function preset(): boolean
		return frequency:get() ~= "custom"
	end
	local function cell(node: Node): Node
		return ui.column { grow = 1, basis = 0, min_w = 104, node }
	end
	return ui.column {
		w_full = true,
		gap = "$space.3",
		ds.Settings.Rule(),
		ui.row {
			gap = "$space.3", items = "end", flex_wrap = true,
			cell(ds.Select { label = ui.t("automations.frequency"), value = frequency, options = frequencies, w_full = true }),
			ds.Button { ui.t("automations.remove_schedule"), tone = "ghost", size = "sm", on_click = remove },
		},
		ui.show(preset, ui.row {
			gap = "$space.3", flex_wrap = true, items = "end",
			ui.show(function(): boolean return frequency:get() == "weekly" end,
				cell(ds.Select { label = ui.t("automations.weekday"), value = weekday, options = weekdays, w_full = true })),
			ui.show(function(): boolean return frequency:get() == "monthly" end,
				cell(ds.Select { label = ui.t("automations.day"), value = day, options = numbers(1, 31), w_full = true })),
			ui.show(function(): boolean return frequency:get() ~= "hourly" end,
				cell(ds.Select { label = ui.t("automations.hour"), value = hour, options = numbers(0, 23), w_full = true })),
			cell(ds.Select { label = ui.t("automations.minute"), value = minute, options = numbers(0, 59), w_full = true }),
		}),
		ui.show(function(): boolean return not preset() end, ds.TextField {
			label = ui.t("automations.cron"), hint = ui.t("automations.cron_hint"), value = custom, w_full = true,
		}),
		ds.TextField { label = ui.t("automations.timezone"), hint = ui.t("automations.zone_hint"), value = zone, w_full = true },
		ui.text {
			function(): string
				if not valid() then
					return locale.s("automations.invalid")
				end
				return locale.s("automations.preview", { zone = timezone() }) .. "  ·  " .. cron:get() .. "\n" .. table.concat(samples:get(), "   ·   ")
			end,
			literal = true, wrap = true, text_size = "$font.size.sm", line_height = "$font.line.md",
			color = function(): string return if valid() then "$text.secondary" else "$pacific.tone.danger.ink" end,
		},
	}
end

return function(source: api.Automation?, editing: boolean): (Node, () -> ({ api.Trigger }, string?))
	local manual = ui.use_state(not source or api.has(source, "manual"))
	local webhook = ui.use_state(source ~= nil and api.has(source, "webhook"))
	local entries: { Entry } = {}
	if source then
		for i, t in source.triggers do
			if t.type == "schedule" then
				table.insert(entries, { id = tostring(i), cron = t.cron or "", timezone = t.timezone or "UTC" })
			end
		end
	end
	local serial = if source then #source.triggers else 0
	local list = ui.use_state(entries)
	local drafts = ui.use_state({} :: { [string]: Draft })
	local function add()
		serial += 1
		list:push({ id = tostring(serial), cron = "0 9 * * *", timezone = "UTC" })
	end
	local function read(): ({ api.Trigger }, string?)
		local result: { api.Trigger } = {}
		if manual:get() then
			table.insert(result, { type = "manual" })
		end
		if webhook:get() then
			table.insert(result, { type = "webhook" })
		end
		for _, e in list:get() do
			local d = drafts:get()[e.id]
			if not d or not d.valid then
				return {}, locale.s("automations.invalid")
			end
			table.insert(result, { type = "schedule", cron = d.cron, timezone = d.timezone })
		end
		return result, if #result == 0 then locale.s("automations.trigger_required") else nil
	end
	return ds.Settings.Section {
		title = ui.t("automations.triggers"),
		ds.Settings.Group {
			ui.column {
				p = "$space.4", w_full = true, gap = "$space.3",
				ui.row {
					gap = "$space.4", flex_wrap = true, items = "center",
					ds.Checkbox { label = ui.t("automations.manual"), value = manual },
					ds.Checkbox { label = ui.t("automations.webhook"), value = webhook },
					ui.div { grow = 1 },
					ds.Button { ui.t("automations.add_schedule"), size = "sm", tone = "secondary", on_click = add },
				},
				ui.show(function(): boolean return webhook:get() and not (editing and source and api.has(source, "webhook")) end, ui.text {
					ui.t("automations.endpoint_hint"), wrap = true, text_size = "$font.size.sm", color = "$text.secondary",
				}),
				ui.each(list, function(e: Entry): Node
					return editor(e, drafts, function()
						for i, item in list:peek() do
							if e.id == item.id then
								list:remove(i)
								drafts:set_key(e.id, nil)
								break
							end
						end
					end)
				end, { w_full = true, key = function(e: Entry): string return e.id end }),
			},
		},
	}, read
end
