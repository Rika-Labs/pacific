local function thread(id: string, status: string?, turn: string?, fresh: boolean?): any
	return {
		id = id,
		title = id,
		device = "here",
		status = status,
		updated = 0,
		created = 0,
		turn = turn,
		turn_fresh = if fresh == nil then true else fresh,
	}
end

local function publish(app: any, threads: { any })
	app:set_state("sessions", {
		state = "ready",
		devices = {},
		projects = {},
		threads = threads,
		archived = {},
		places = { pinned = {}, sections = {} },
		places_ready = true,
	})
	app:frames(2)
end

local function played(app: any): { string }
	local out = {}
	for _, c in (app:state("settings_stub_calls") :: any) or {} do
		local sound = string.match(c, "^sound%.play:(.+)$")
		if sound then
			table.insert(out, sound)
		end
	end
	return out
end

local function settle(app: any)
	app:wait("#never-shown", { timeout_ms = 2400 })
	app:frames(3)
end

local function open(threads: { any }): any
	local app = mount("chimes_fixture.luau")
	publish(app, threads)
	return app
end

test("chimes: your own send never rings done", function()
	local app = open({ thread("a", nil, "t1") })
	publish(app, { thread("a", "done", "t1") })
	publish(app, { thread("a", "working", "t1") })
	publish(app, { thread("a", "working", "t2") })
	publish(app, { thread("a", "done", "t3") })
	publish(app, { thread("a", "working", "t3") })
	settle(app)
	expect(#played(app)).to_be(0)

	publish(app, { thread("a", "done", "t4") })
	expect(#played(app)).to_be(0)
	settle(app)
	expect(table.concat(played(app), ",")).to_be("done")
	settle(app)
	expect(#played(app)).to_be(1)
end)

test("chimes: a thread's first turn finishing rings done", function()
	local app = open({ thread("new", "working", nil) })
	publish(app, { thread("new", "done", "t1") })
	settle(app)
	expect(table.concat(played(app), ",")).to_be("done")
end)

test("chimes: an old row coming back, or a session row returning, never rings", function()
	local app = open({ thread("a", nil, "t1") })
	publish(app, { thread("a", "done", "t2", false) })
	publish(app, { thread("a", nil, nil) })
	publish(app, { thread("a", nil, "t2") })
	settle(app)
	expect(#played(app)).to_be(0)
end)

test("chimes: questions and failures ring at once", function()
	local app = open({ thread("q", "working", "t1"), thread("f", "working", "t1") })
	publish(app, { thread("q", "input", "t1"), thread("f", "working", "t1") })
	expect(table.concat(played(app), ",")).to_be("request")
	publish(app, { thread("q", "input", "t1"), thread("f", "failed", "t1") })
	expect(table.concat(played(app), ",")).to_be("request,attention")
end)

test("chimes: Task completed off keeps done quiet, the rest still ring", function()
	local app = open({ thread("a", "working", "t1") })
	app:set_state("settings_sound_done", false)
	publish(app, { thread("a", "done", "t2") })
	settle(app)
	expect(#played(app)).to_be(0)
	publish(app, { thread("a", "input", "t2") })
	expect(table.concat(played(app), ",")).to_be("request")
end)
