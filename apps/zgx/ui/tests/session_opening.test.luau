local function skeleton(app: any): boolean
	return app:has("#thread-session-loading")
end

local function opened(app: any, mode: string): any
	app:command(mode)
	app:frames(2)
	app:command("go_s2")
	return app
end

test("a thread that comes in a moment opens with no skeleton on its way", function()
	local app: any = mount("thread_fixture.luau")
	app:resize(960, 700)
	app:frames(20)
	opened(app, "slow_open")
	for _ = 1, 40 do
		app:frames(1)
		expect(skeleton(app)).to_be(false)
	end
	expect(app:has("#transcript")).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("a thread that doesn't come shows its skeleton once it has been a while", function()
	local app: any = mount("thread_fixture.luau")
	app:resize(960, 700)
	app:frames(20)
	opened(app, "never_open")
	app:frames(12)
	expect(skeleton(app)).to_be(false)
	app:frames(30)
	expect(skeleton(app)).to_be(true)
	expect(app:has("#transcript")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("a thread switched to that's here shows its rows on the first frame", function()
	local app: any = mount("thread_fixture.luau")
	app:resize(960, 700)
	app:frames(20)
	app:command("go_s1")
	app:frames(30)
	for _, thread in { "go_s2", "go_s1", "go_s2" } do
		app:command(thread)
		app:frames(1)
		expect(skeleton(app)).to_be(false)
		expect(app:has("#transcript")).to_be(true)
		expect(string.find(app:tree("#transcript"), 'text "', 1, true) ~= nil).to_be(true)
	end
	expect(app:error()).to_be_nil()
end)
