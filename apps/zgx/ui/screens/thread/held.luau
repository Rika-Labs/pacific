-- Messages kept back from a thread whose Cloud machine can't take them yet (its size too small, its files gone): each the send it was, its words, and when.

local M = {}

export type Entry = { id: string, at: number, text: string, req: { [string]: any }, refused: boolean? }

M.all = ui.persist("cloud_held_sends", {} :: { [string]: { Entry } })

M.PREFIX = "held:"

function M.of(thread: string?): { Entry }
	if not thread then
		return {}
	end
	return M.all:get()[thread] or {}
end

function M.add(thread: string, entry: Entry)
	local next_all = table.clone(M.all:peek())
	local list = table.clone(next_all[thread] or {})
	local at = #list + 1
	for i, e in list do
		if e.at > entry.at then
			at = i
			break
		end
	end
	table.insert(list, at, entry)
	next_all[thread] = list
	M.all:set(next_all)
end

function M.remove(thread: string, id: string): Entry?
	local list = M.all:peek()[thread]
	if not list then
		return nil
	end
	local kept, taken = {}, nil
	for _, e in list do
		if e.id == id then
			taken = e
		else
			table.insert(kept, e)
		end
	end
	local next_all = table.clone(M.all:peek())
	next_all[thread] = if #kept > 0 then kept else nil
	M.all:set(next_all)
	return taken
end

function M.id_of(row: string): string?
	if string.sub(row, 1, #M.PREFIX) == M.PREFIX then
		return string.sub(row, #M.PREFIX + 1)
	end
	return nil
end

return M
