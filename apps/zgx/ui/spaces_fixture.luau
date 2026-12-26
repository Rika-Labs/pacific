ui.theme.strict("warn")
local ds = require("@ds")
ds.setup()
local _stub = require("@app/files_stub")
local cloud: any = require("@account/cloud")
cloud.device = function() return "cloud-1" end
local sessions = require("@account/sessions")
local spaces = require("@account/spaces")
local store = require("@app/screens/thread/store")
local route = require("@app/screens/shell/route")
local activity = require("@app/screens/shell/activity")
local Sidebar = require("@app/screens/shell/sidebar")
local MenuAt = require("@ds/menu_at")
activity.on:set(false)

local said = ui.state("calls", "")
local function note(what: string)
	said:set(if said:peek() == "" then what else `{said:peek()},{what}`)
end
local function settled(ok: boolean, value: any): any
	return {
		after = function(_self: any, done: ((any) -> ())?, failed: ((any) -> ())?)
			ui.after(0, function()
				if ok and done then
					done(value)
				elseif not ok and failed then
					failed(value)
				end
			end)
		end,
	}
end

for _, scheme in { "light", "dark" } do
	ui.command {
		id = `fixture.{scheme}`,
		title = `Fixture: {scheme}`,
		menu = "Fixture",
		run = function()
			ui.theme.follow_system(false)
			ui.theme.current:set(`pacific-{scheme}`)
		end,
	}
end

local NOW = os.time()
local DAY = 86400
local function thread(id: string, title: string, more: { [string]: any }): { [string]: any }
	local c: { [string]: any } = {
		id = id,
		title = title,
		project = "p1",
		device = "d",
		space = "space",
		agent = "claude",
		updated = NOW - 600,
		created = NOW - 2 * DAY,
		turn = `{id}-1`,
	}
	for k, v in more do
		c[k] = v
	end
	return c
end

local threads: { any } = {
	{
		id = "space",
		title = "Appshots on Linux",
		role = "coordinator",
		goal = "Capture any window on X11 and Wayland, as good as on the Mac.",
		project = "p1",
		device = "d",
		agent = "claude",
		updated = NOW - 60,
		created = NOW - 25 * DAY,
		artifacts = {
			{ id = "ledger", title = "Appshots build ledger", at = NOW - 3600 },
			{ id = "support", title = "Linux capture support by desktop", at = NOW - 1200 },
		},
	},
	{ id = "docs", title = "Docs rewrite", role = "coordinator", device = "d", agent = "openai", updated = NOW - 2 * DAY, created = NOW - 30 * DAY },
	{ id = "thread", title = "Fix flaky relay test", project = "p1", device = "d", agent = "openai", updated = NOW - 240, created = NOW - 7200, turn = "c1" },
	thread("portal", "Capture through the Wayland portal", { agent = "openai", status = "input" }),
	thread("x11", "Capture X11 windows", { status = "working", working_since = NOW - 260 }),
	thread("atspi", "Read text with AT-SPI", { status = "working", working_since = NOW - 80, agent = "cursor" }),
	thread("settings", "Settings page for Linux", { created = NOW - 6 * DAY }),
}
local archived: { any } = {}
for i = 1, 16 do
	table.insert(archived, thread(`old-{i}`, `Finished piece {i}`, {
		created = NOW - (26 - i) * DAY,
		updated = NOW - (24 - i) * DAY,
		archived_at = NOW - (24 - i) * DAY,
	}))
end
archived[17] = { id = "gone", title = "An ordinary archived thread", device = "d", updated = NOW - DAY, created = NOW - 3 * DAY }

local function publish()
	sessions.now:set({
		state = "ready",
		here = "d",
		devices = {
			{ id = "d", name = "work-laptop", platform = "macos", here = true, online = true },
			{ id = "box", name = "linux-box", platform = "linux", here = false, online = true },
			{ id = "cloud-1", name = "Cloud", platform = "cloud", here = false, online = true, cloud = true },
		},
		projects = {
			{ id = "p1", name = "pacific", device = "d", path = "/Users/me/pacific", git = true },
			{ id = "p2", name = "website", device = "box", path = "/srv/website", git = true },
			{ id = "p3", name = "cloud-only", device = "cloud-1", path = "/w", git = true },
		},
		threads = table.clone(threads),
		archived = table.clone(archived),
		children = {},
		places = { pinned = {}, sections = {} },
		places_ready = true,
	} :: any)
end
publish()
local asks = ui.shared("thread.asks", {} :: { [string]: string })
asks:set({ portal = "approval" })

store.catalog:set({
	state = "ready",
	complete = true,
	harnesses = { { id = "claude-code", label = "Claude", mark = "claude" }, { id = "codex", label = "Codex", mark = "openai" } },
	models = {
		{ value = "claude-code/opus-5.6", label = "Opus 5.6", harness = "claude-code", default = true, effort = "high", efforts = { { value = "low", label = "Low" }, { value = "high", label = "High" } } },
		{ value = "codex/gpt-6.1", label = "GPT-6.1", harness = "codex", default = true },
	},
} :: any)
local stub_store = store :: any
stub_store.catalog_on = function(device: string?)
	note(`catalog:{device or "none"}`)
end
stub_store.load_catalog = function() end
stub_store.open = function(id: string?)
	note(`watch:{id or "none"}`)
end
route.opening = function(id: string)
	stub_store.open(id)
end

local stub_sessions = sessions :: any
stub_sessions.create = function(req: any): any
	note(`machine:{req.device}`)
	note(`create:{req.role}:{req.title}:{req.goal}:{req.project or "none"}:{req.pick.harness}:{req.pick.model}:{req.pick.access}`)
	table.insert(threads, 1, { id = "made", title = req.title, role = req.role, goal = req.goal, project = req.project, device = "d", agent = "claude", updated = NOW, created = NOW })
	publish()
	return settled(true, "made")
end
stub_sessions.archive = function(id: string)
	note(`archive:{id}`)
end
stub_sessions.unarchive = function(id: string)
	note(`unarchive:{id}`)
end
stub_sessions.stop = function(id: string): any
	note(`stop:{id}`)
	return settled(true, nil)
end
stub_sessions.deleted_with = function(_id: string): any
	return settled(true, { subagents = 0, sides = 0 })
end
local stub_spaces = spaces :: any
stub_spaces.ask = function(id: string): any
	note(`look:{id}`)
	local found: { [string]: any } = { settings = { pr = { number = 1932, url = "https://example.com/1932", state = "open" } } }
	for i = 1, 14 do
		found[`old-{i}`] = { shipped_at = NOW - (24 - i) * DAY, pr = { number = 1900 + i, url = "https://example.com", state = "merged" } }
	end
	return settled(true, found)
end
stub_spaces.set_goal = function(id: string, goal: string): any
	note(`goal:{id}:{goal}`)
	for i, c in threads do
		if c.id == id then
			local next_row = table.clone(c)
			next_row.goal = if goal ~= "" then goal else nil
			threads[i] = next_row
		end
	end
	publish()
	return settled(true, nil)
end
stub_spaces.artifact = function(space: string, id: string): any
	note(`artifact:{space}:{id}`)
	return settled(true, `## {id}\n\n| Desktop | Capture |\n| --- | --- |\n| GNOME | Portal |\n| KDE | Portal |\n\nEverything else goes through **X11**.`)
end

ui.command { id = "finish", title = "The portal thread finishes", run = function()
	asks:set({})
	for i, c in threads do
		if c.id == "portal" then
			local next_row = table.clone(c)
			next_row.status, next_row.turn, next_row.updated = nil, "portal-2", os.time()
			threads[i] = next_row
		end
	end
	publish()
end }
ui.command { id = "retire", title = "The space is archived", run = function()
	for i, c in threads do
		if c.id == "space" then
			table.remove(threads, i)
			table.insert(archived, c)
			break
		end
	end
	publish()
end }
route.open_session("space")
store.session:set({ id = "space", state = "ready", title = "Appshots on Linux" } :: any)

return ui.row {
	w_full = true,
	h_full = true,
	bg = "$background",
	ui.div { w = 289, h_full = true, Sidebar { collapsed = ui.state("test_collapsed", false) } },
	ui.div {
		id = "beside",
		grow = 1,
		min_w = 0,
		h_full = true,
		ui.presence(function(): string
			return route.current:get().session or "home"
		end, function(id: string): Node
			return ui.div {
				h_full = true,
				w_full = true,
				ui.text { `at:{id}`, literal = true },
				if id == "home" then nil else require("@app/screens/panel").Panel {
					session = { id = id, cwd = "/proj" },
					project = { id = "p1", path = "/proj", name = "comet-native" },
					w_full = true,
					h_full = true,
				},
			}
		end, { w_full = true, h_full = true }),
	},
	MenuAt.Host {},
}
