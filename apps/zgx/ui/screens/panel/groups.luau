-- Tabs that share the screen: which are together, in the order they stand in the row, and how wide each is. Rules alone, no state.

local M = {}

M.THREAD = ""
M.MAX = 4

export type Group = { id: string, ids: { string }, shares: { [string]: number }? }

local function has(g: Group, id: string): boolean
	return table.find(g.ids, id) ~= nil
end

local function with(g: Group, ids: { string }): Group
	return { id = g.id, ids = ids, shares = g.shares }
end

local function without(list: { string }, id: string): { string }
	local out: { string } = {}
	for _, k in list do
		if k ~= id then
			table.insert(out, k)
		end
	end
	return out
end

function M.of(list: { Group }, id: string): Group?
	for _, g in list do
		if #g.ids >= 2 and has(g, id) then
			return g
		end
	end
	return nil
end

function M.settle(order: { string }, list: { Group }): ({ string }, { Group })
	local present: { [string]: boolean } = {}
	for _, id in order do
		present[id] = true
	end
	local taken: { [string]: Group } = {}
	local kept: { Group } = {}
	for _, g in list do
		local ids: { string } = {}
		for _, id in order do
			if has(g, id) and not taken[id] and present[id] then
				table.insert(ids, id)
			end
		end
		if #ids >= 2 then
			local now = with(g, ids)
			table.insert(kept, now)
			for _, id in ids do
				taken[id] = now
			end
		end
	end
	local out: { string } = {}
	local done: { [string]: boolean } = {}
	for _, id in order do
		if not done[id] then
			local g = taken[id]
			for _, k in if g then g.ids else { id } do
				done[k] = true
				table.insert(out, k)
			end
		end
	end
	return out, kept
end

function M.can_place(list: { Group }, id: string, target: string): boolean
	local g = M.of(list, target)
	return id ~= target and (g == nil or has(g, id) or #g.ids < M.MAX)
end

function M.take_out(order: { string }, list: { Group }, id: string): ({ string }, { Group })
	local g = M.of(list, id)
	if not g then
		return order, list
	end
	local rest = without(g.ids, id)
	local out = without(order, id)
	local after = if g.ids[1] == id then 0 else 1
	local edge = if after == 0 then rest[1] else rest[#rest]
	table.insert(out, (table.find(out, edge) or 0) + after, id)
	local now: { Group } = {}
	for _, other in list do
		table.insert(now, if other == g then with(g, rest) else other)
	end
	return out, now
end

function M.dissolve(list: { Group }, id: string): { Group }
	local g = M.of(list, id)
	local out: { Group } = {}
	for _, other in list do
		if other ~= g then
			table.insert(out, other)
		end
	end
	return out
end

function M.place(order: { string }, list: { Group }, id: string, target: string, side: "left" | "right", fresh: string): ({ string }, { Group })
	local out = without(order, id)
	local at = table.find(out, target)
	if not at then
		return order, list
	end
	table.insert(out, if side == "left" then at else at + 1, id)
	local joined = false
	local now: { Group } = {}
	for _, g in list do
		local ids = without(g.ids, id)
		if #g.ids >= 2 and has(g, target) then
			joined = true
			table.insert(ids, id)
		end
		table.insert(now, with(g, ids))
	end
	if not joined then
		table.insert(now, { id = fresh, ids = { target, id } })
	end
	return out, now
end

function M.swap(order: { string }, a: string, b: string): { string }
	local out = table.clone(order)
	local i, j = table.find(out, a), table.find(out, b)
	if i and j then
		out[i], out[j] = b, a
	end
	return out
end

function M.after_move(order: { string }, list: { Group }, moved: string): { Group }
	local at = table.find(order, moved)
	if not at then
		return list
	end
	local before, after = order[at - 1], order[at + 1]
	local own = M.of(list, moved)
	if own and ((before and has(own, before)) or (after and has(own, after))) then
		return list
	end
	local left = if before then M.of(list, before) else nil
	local into = if left and after and has(left, after) and #left.ids < M.MAX then left else nil
	local out: { Group } = {}
	for _, g in list do
		if g == own then
			table.insert(out, with(g, without(g.ids, moved)))
		elseif g == into then
			local ids = table.clone(g.ids)
			table.insert(ids, moved)
			table.insert(out, with(g, ids))
		else
			table.insert(out, g)
		end
	end
	return out
end

function M.neighbour(list: { Group }, id: string): string?
	local g = M.of(list, id)
	if not g then
		return nil
	end
	local at = table.find(g.ids, id) :: number
	return g.ids[at - 1] or g.ids[at + 1]
end

function M.shared(list: { Group }, id: string, shares: { [string]: number }?): { Group }
	local g = M.of(list, id)
	local out: { Group } = {}
	for _, other in list do
		table.insert(out, if other == g then { id = other.id, ids = other.ids, shares = shares } else other)
	end
	return out
end

export type Need = { id: string, least: number, share: number }
export type Frame = { x: number, w: number }

function M.fitting(needs: { Need }, room: number, gap: number, active: string, from: string?): { string }
	local at, first = 1, 1
	for i, n in needs do
		if n.id == active then
			at = i
		end
		if n.id == from then
			first = i
		end
	end
	local function fits(a: number, b: number): boolean
		local sum = (b - a) * gap
		for i = a, b do
			sum += needs[i].least
		end
		return sum <= room
	end
	local a = math.min(first, at)
	while a < at and not fits(a, at) do
		a += 1
	end
	local b = at
	while b < #needs and fits(a, b + 1) do
		b += 1
	end
	while a > 1 and fits(a - 1, b) do
		a -= 1
	end
	local out: { string } = {}
	for i = a, b do
		table.insert(out, needs[i].id)
	end
	return out
end

function M.widths(needs: { Need }, room: number, gap: number): { [string]: Frame }
	local out: { [string]: Frame } = {}
	local count = #needs
	if count == 0 then
		return out
	end
	local free = math.max(room - (count - 1) * gap, 0)
	local least_all, shares_all = 0, 0
	for _, n in needs do
		least_all += n.least
		shares_all += n.share
	end
	local w: { [string]: number } = {}
	if least_all >= free then
		for _, n in needs do
			w[n.id] = free * n.least / least_all
		end
	else
		local fixed: { [string]: boolean } = {}
		local left, weight = free, shares_all
		local again = true
		while again do
			again = false
			for _, n in needs do
				if not fixed[n.id] and left * n.share / weight < n.least then
					fixed[n.id], w[n.id] = true, n.least
					left -= n.least
					weight -= n.share
					again = true
				end
			end
		end
		for _, n in needs do
			if not fixed[n.id] then
				w[n.id] = left * n.share / weight
			end
		end
	end
	-- Snap shared edges once. With an odd number of points, rounding each pane
	-- separately can move a seam when starting a drag or switching tabs.
	local x, right = 0, 0
	for i, n in needs do
		right += w[n.id]
		local edge = if i == count then free + (count - 1) * gap else math.round(right)
		out[n.id] = { x = x, w = edge - x }
		x = edge + gap
		right += gap
	end
	return out
end

function M.dragged(needs: { Need }, room: number, gap: number, left: string, by: number): ({ [string]: number }, number)
	local frames = M.widths(needs, room, gap)
	local shares: { [string]: number } = {}
	for _, n in needs do
		shares[n.id] = frames[n.id].w
	end
	for i, n in needs do
		local other = needs[i + 1]
		if n.id == left and other then
			local both = shares[n.id] + shares[other.id]
			local low = math.min(n.least, both / 2)
			local high = math.max(both - other.least, both / 2)
			local want = shares[n.id] + by
			local got = math.clamp(want, low, high)
			shares[n.id], shares[other.id] = got, both - got
			return shares, want - got
		end
	end
	return shares, 0
end

return M
