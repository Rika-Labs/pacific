local groups = require("../screens/panel/groups")

local T = groups.THREAD

local function g(ids: { string }, id: string?): groups.Group
	return { id = id or "g", ids = ids }
end
local function said(order: { string }): string
	local out: { string } = {}
	for _, id in order do
		table.insert(out, if id == T then "thread" else id)
	end
	return table.concat(out, " ")
end
local function together(list: { groups.Group }): string
	local out: { string } = {}
	for _, one in list do
		table.insert(out, said(one.ids))
	end
	return table.concat(out, " | ")
end
local function needs(ids: { string }, least: number?, shares: { number }?): { groups.Need }
	local out: { groups.Need } = {}
	for i, id in ids do
		table.insert(out, { id = id, least = least or 300, share = if shares then shares[i] else 1 })
	end
	return out
end

test("a tab placed beside another makes a group of the two, on the side it was put", function()
	local order, list = groups.place({ T, "a", "b", "c" }, {}, "c", T, "right", "new")
	order, list = groups.settle(order, list)
	expect(said(order)).to_be("thread c a b")
	expect(together(list)).to_be("thread c")
	order, list = groups.settle(groups.place({ T, "a", "b" }, {}, "b", T, "left", "new"))
	expect(said(order)).to_be("b thread a")
	expect(together(list)).to_be("b thread")
end)

test("a third and a fourth join the group where they're put, a fifth can't", function()
	local list = { g { T, "a" } }
	local order = { T, "a", "b", "c", "d" }
	order, list = groups.settle(groups.place(order, list, "b", "a", "left", "n"))
	expect(together(list)).to_be("thread b a")
	order, list = groups.settle(groups.place(order, list, "c", T, "left", "n"))
	expect(together(list)).to_be("c thread b a")
	expect(#list).to_be(1)
	expect(groups.can_place(list, "d", "a")).to_be(false)
	expect(groups.can_place(list, "b", "a")).to_be(true)
	expect(groups.can_place(list, "a", "a")).to_be(false)
end)

test("a tab is in one group at most, and one left alone is no group", function()
	local list = { g({ T, "a" }, "one"), g({ "b", "c" }, "two") }
	local order, now = groups.settle(groups.place({ T, "a", "b", "c" }, list, "a", "c", "right", "n"))
	expect(said(order)).to_be("thread b c a")
	expect(together(now)).to_be("b c a")
end)

test("two switched change places on screen and in the row, and stay together", function()
	local order, list = groups.settle(groups.swap({ T, "a", "b" }, T, "a"), { g { T, "a" } })
	expect(said(order)).to_be("a thread b")
	expect(together(list)).to_be("a thread")
end)

test("a tab moved along the row within its group changes places there", function()
	local order = { "a", T, "b" }
	local list = groups.after_move(order, { g { T, "a" } }, "a")
	order, list = groups.settle(order, list)
	expect(together(list)).to_be("a thread")
end)

test("a tab moved out of its group along the row leaves it, and one dropped between two of a group joins", function()
	local order = { T, "b", "c", "a" }
	local list = groups.after_move(order, { g { T, "a", "b" } }, "a")
	order, list = groups.settle(order, list)
	expect(said(order)).to_be("thread b c a")
	expect(together(list)).to_be("thread b")

	order = { T, "c", "a" }
	list = groups.after_move(order, { g { T, "a" } }, "c")
	order, list = groups.settle(order, list)
	expect(together(list)).to_be("thread c a")

	order = { T, "a", "c" }
	expect(together(groups.after_move(order, { g { T, "a" } }, "c"))).to_be("thread a")
end)

test("taken out, a tab stands just past its group", function()
	local order, list = groups.settle(groups.take_out({ T, "a", "b", "c" }, { g { T, "a", "b" } }, "a"))
	expect(said(order)).to_be("thread b a c")
	expect(together(list)).to_be("thread b")
	order, list = groups.settle(groups.take_out({ "a", T, "c" }, { g { "a", T } }, "a"))
	expect(said(order)).to_be("a thread c")
	expect(#list).to_be(0)
end)

test("closing one shows the one beside it", function()
	local list = { g { T, "a", "b" } }
	expect(groups.neighbour(list, "b")).to_be("a")
	expect(groups.neighbour(list, T)).to_be("a")
	expect(groups.neighbour(list, "z")).to_be_nil()
end)

test("a group's tabs stay side by side in the row whatever is asked", function()
	local order, list = groups.settle({ "a", "x", T, "y", "b" }, { g { T, "a", "b" } })
	expect(said(order)).to_be("a thread b x y")
	expect(together(list)).to_be("a thread b")
end)

test("as many as fit are shown, the active one always, sliding as little as it can", function()
	local four = needs({ T, "a", "b", "c" })
	expect(said(groups.fitting(four, 1212, 4, "c", T))).to_be("thread a b c")
	expect(said(groups.fitting(four, 908, 4, T, T))).to_be("thread a b")
	expect(said(groups.fitting(four, 908, 4, "a", T))).to_be("thread a b")
	expect(said(groups.fitting(four, 908, 4, "c", T))).to_be("a b c")
	expect(said(groups.fitting(four, 908, 4, "a", "a"))).to_be("a b c")
	expect(said(groups.fitting(four, 100, 4, "b", T))).to_be("b")
	expect(said(groups.fitting(four, 2000, 4, "b", "b"))).to_be("thread a b c")
end)

test("the widths fill the room by share, none under its least", function()
	local f = groups.widths(needs({ T, "a" }), 1004, 4)
	expect(f[T].w).to_be(500)
	expect(f.a.x).to_be(504)
	expect(f.a.w).to_be(500)
	f = groups.widths(needs({ T, "a", "b" }, 300, { 8, 1, 1 }), 1208, 4)
	expect(f.a.w).to_be(300)
	expect(f.b.w).to_be(300)
	expect(f[T].w).to_be(600)
	expect(f.b.x + f.b.w).to_be(1208)
	f = groups.widths(needs({ T, "a" }), 404, 4)
	expect(f[T].w + f.a.w).to_be(400)
end)

test("an odd split shares one snapped edge with its drag", function()
	local pair = needs({ T, "a" })
	local f = groups.widths(pair, 1005, 4)
	expect(f[T].w).to_be(501)
	expect(f.a.x).to_be(505)
	expect(f.a.w).to_be(500)
	local after = groups.dragged(pair, 1005, 4, T, 10)
	expect(after[T]).to_be(511)
	expect(after.a).to_be(490)
end)

test("an edge dragged moves only the two beside it, stops at their least, and says how far past", function()
	local three = needs({ T, "a", "b" })
	local shares, past = groups.dragged(three, 1808, 4, T, 100)
	expect(shares[T]).to_be(700)
	expect(shares.a).to_be(500)
	expect(shares.b).to_be(600)
	expect(past).to_be(0)
	shares, past = groups.dragged(three, 1808, 4, T, 400)
	expect(shares.a).to_be(300)
	expect(past).to_be(100)
end)
