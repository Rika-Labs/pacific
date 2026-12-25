-- Spaces: the threads that hand work out (the engine calls one a coordinator), the threads each has started, and what became of them.

local sessions = require("@account/sessions")

local M = {}

export type Thread = sessions.Thread
export type Pull = { number: number, url: string, state: string }
export type Outcome = { shipped_at: number?, pr: Pull? }
export type Outcomes = { [string]: Outcome }
export type Group = "needs" | "working" | "open" | "archived"
export type Day = { shipped: number, archived: number, open: number, at: number }
export type Chart = { days: { Day }, shipped: number, archived: number, open: number }

M.GROUPS = { "needs", "working", "open", "archived" } :: { Group }

local asks = ui.shared("thread.asks", {} :: { [string]: string })
local ASKED: { [string]: string } = { approval = "approval", question = "input" }
local NEEDS: { [string]: boolean } = { approval = true, input = true }
local BUSY: { [string]: boolean } = { working = true, waiting = true, connecting = true }

function M.is(c: any): boolean
	return c ~= nil and c.role == "coordinator"
end

type Index = {
	spaces: { Thread },
	by_id: { [string]: Thread },
	live: { [string]: boolean },
	threads: { [string]: { Thread } },
	stored: { [string]: { Thread } },
}
local index = ui.computed(function(): Index
	local now = sessions.now:get()
	local out: Index = { spaces = {}, by_id = {}, live = {}, threads = {}, stored = {} }
	local function sort_into(map: { [string]: { Thread } }, c: Thread)
		local list = map[c.space :: string]
		if not list then
			list = {}
			map[c.space :: string] = list
		end
		table.insert(list, c)
	end
	for _, c in now.threads or {} do
		if M.is(c) then
			table.insert(out.spaces, c)
			out.by_id[c.id] = c
			out.live[c.id] = true
		elseif c.space then
			sort_into(out.threads, c)
		end
	end
	for _, c in now.archived or {} do
		if M.is(c) then
			out.by_id[c.id] = c
		elseif c.space then
			sort_into(out.stored, c)
		end
	end
	return out
end)

M.all = ui.computed(function(): { Thread }
	return index:get().spaces
end)

function M.get(id: string?): Thread?
	return if id then index:get().by_id[id] else nil
end

function M.known(id: string): Thread?
	return index:peek().by_id[id]
end

function M.threads(id: string): { Thread }
	return index:get().threads[id] or {}
end

function M.stored(id: string): { Thread }
	return index:get().stored[id] or {}
end

function M.of(c: any): Thread?
	local now = index:get()
	return if c and c.space and now.live[c.space] then now.by_id[c.space] else nil
end

function M.holds(c: any): boolean
	return c ~= nil and c.space ~= nil and index:get().by_id[c.space] ~= nil
end

function M.is_thread(id: string): boolean
	local now = sessions.now:peek()
	for _, list in { now.threads or {}, now.archived or {} } do
		for _, c in list do
			if c.id == id then
				return c.space ~= nil
			end
		end
	end
	return false
end

function M.status(c: Thread): string?
	return ASKED[asks:get()[c.id] or ""] or c.status
end

function M.group(c: Thread): Group
	local s = M.status(c) or ""
	return if NEEDS[s] then "needs" elseif BUSY[s] then "working" else "open"
end

function M.busy(id: string): { Thread }
	local out: { Thread } = {}
	for _, c in M.threads(id) do
		if M.group(c) ~= "open" then
			table.insert(out, c)
		end
	end
	return out
end

function M.count(id: string, group: Group): number
	local n = 0
	for _, c in M.threads(id) do
		if M.group(c) == group then
			n += 1
		end
	end
	return n
end

local function day_of(at: number): string
	return os.date("%Y-%m-%d", math.floor(at)) :: any
end

function M.chart(threads: { Thread }, stored: { Thread }, outcomes: Outcomes, now: number, days: number?): Chart
	local n = days or 30
	local t = os.date("*t", math.floor(now)) :: any
	local noon = math.floor(now) - (t.hour * 3600 + t.min * 60 + t.sec) + 43200
	local out: Chart = { days = {}, shipped = 0, archived = 0, open = #threads }
	local at: { [string]: Day } = {}
	local named: { string } = {}
	for i = n - 1, 0, -1 do
		local day: Day = { shipped = 0, archived = 0, open = 0, at = noon - i * 86400 }
		local name = day_of(day.at)
		table.insert(out.days, day)
		table.insert(named, name)
		at[name] = day
	end
	local function count(c: Thread, archived: boolean)
		local o = outcomes[c.id]
		local shipped = if o then o.shipped_at else nil
		local gone = if archived then (c :: any).archived_at or c.updated else nil
		if shipped then
			local day = at[day_of(shipped)]
			if day then
				day.shipped += 1
				out.shipped += 1
			end
		elseif gone then
			local day = at[day_of(gone)]
			if day then
				day.archived += 1
				out.archived += 1
			end
		end
		local from, to = day_of(c.created), if gone then day_of(gone) else nil
		for i, day in out.days do
			local d = named[i]
			if from <= d and (to == nil or d < to) then
				day.open += 1
			end
		end
	end
	for _, c in threads do
		count(c, false)
	end
	for _, c in stored do
		count(c, true)
	end
	return out
end

local outcomes = ui.state("space_outcomes", {} :: { [string]: Outcomes })
local asking: { [string]: boolean } = {}

function M.outcomes(id: string): Outcomes
	return outcomes:get()[id] or {}
end

function M.ask(id: string, refresh: boolean?): any
	return ui.call("sessions.outcomes", { thread = id, refresh = refresh })
end

function M.look(id: string, refresh: boolean?)
	if asking[id] then
		return
	end
	asking[id] = true
	M.ask(id, refresh):after(function(found: any)
		asking[id] = nil
		local all = table.clone(outcomes:peek())
		all[id] = if type(found) == "table" then found else {}
		outcomes:set(all)
	end, function()
		asking[id] = nil
	end)
end

function M.create(req: { id: string, name: string, goal: string, project: string?, device: string?, pick: { [string]: any } }): any
	return sessions.create({
		id = req.id,
		role = "coordinator",
		title = req.name,
		goal = req.goal,
		project = req.project,
		device = if req.project then nil else req.device,
		pick = req.pick,
	})
end

function M.set_goal(id: string, goal: string): any
	return ui.call("sessions.goal", { id = id, goal = goal })
end

function M.artifacts(id: string): { sessions.Artifact }
	local c = M.get(id)
	return (if c then c.artifacts else nil) or {}
end

function M.artifact(space: string, id: string): any
	return ui.call("sessions.artifact", { thread = space, id = id })
end

function M.stop_threads(id: string)
	for _, c in M.busy(id) do
		sessions.stop(c.id):after(function() end, function() end)
	end
end

return M
