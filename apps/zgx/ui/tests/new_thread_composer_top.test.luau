local function top_and_height(app: any): (number, number)
	local line = app:tree("#chat-composer"):match("[^\n]+") or ""
	local y, h = line:match(" %-?%d+,(%-?%d+) %d+x(%d+)")
	return tonumber(y) or 0, tonumber(h) or 0
end

local function new_thread(w: number, h: number): any
	local app = mount("thread_fixture.luau")
	app:resize(w, h)
	app:frames(30)
	app:command("go_home")
	app:frames(60)
	return app
end

local function draft(lines: number): string
	local out = {}
	for i = 1, lines do
		table.insert(out, `Line {i} of what's being written`)
	end
	return table.concat(out, "\n")
end

test("a new thread's composer keeps its top as its draft grows and shrinks", function()
	local app = new_thread(1000, 800)
	local top, tall = top_and_height(app)
	app:type('role:textbox "Message"', draft(4))
	for _ = 1, 12 do
		app:frames(2)
		local now = top_and_height(app)
		expect(math.abs(now - top) <= 1).to_be(true)
	end
	local grown_top, grown = top_and_height(app)
	expect(grown > tall).to_be(true)
	expect(math.abs(grown_top - top) <= 1).to_be(true)
	app:frames(30)
	app:set_state("thread.composer.text", "")
	for _ = 1, 40 do
		app:frames(1)
		local now = top_and_height(app)
		expect(math.abs(now - top) <= 1).to_be(true)
	end
	app:wait("#never-shown", { timeout_ms = 700 })
	local back_top, back = top_and_height(app)
	expect(math.abs(back_top - top) <= 1).to_be(true)
	expect(math.abs(back - tall) <= 1).to_be(true)
end)

test("a draft that would run off the foot moves it up by as much, and stays on the page", function()
	local app = new_thread(1000, 420)
	local top = top_and_height(app)
	app:type('role:textbox "Message"', draft(14))
	app:frames(40)
	local now, tall = top_and_height(app)
	expect(now < top).to_be(true)
	expect(now + tall <= 420).to_be(true)
end)

test("what a draft grows it down to still takes the pointer, and a send goes as ever", function()
	local app = new_thread(1000, 800)
	local top = top_and_height(app)
	app:type('role:textbox "Message"', draft(5))
	app:frames(40)
	app:click('role:button "Model"')
	app:frames(20)
	expect(app:has('role:option "Sonnet"') or app:has('~"Reasoning"') or app:has('~"REASONING"')).to_be(true)
	app:key("Escape")
	app:frames(30)
	app:click('role:button "Send message"')
	app:frames(90)
	expect(app:state("calls")).to_contain("send")
	local docked = top_and_height(app)
	expect(docked > top).to_be(true)
end)

test("the page resizing moves it with the page: there at once, no glide and no overshoot", function()
	local app = new_thread(1000, 800)
	for _, h in { 780, 740, 700, 660, 720, 790 } do
		app:resize(1000, h)
		app:frames(2)
		local at = top_and_height(app)
		for _ = 1, 12 do
			app:frames(2)
			expect(math.abs(top_and_height(app) - at) <= 1).to_be(true)
		end
	end
end)

local function bounds(app: any, target: string): (number, number, number, number)
	local line = app:tree(target):match("[^\n]+") or ""
	local x, y, w, h = line:match(" (%-?%d+),(%-?%d+) (%d+)x(%d+)")
	return tonumber(x) or -1, tonumber(y) or -1, tonumber(w) or -1, tonumber(h) or -1
end

test("composer reference geometry follows the pane and retains its editor across routes", function()
	local app = new_thread(1100, 800)
	local editor = 'role:textbox "Message"'
	local node = app:tree(editor):match("@%d+")
	for _, pane in { 1100, 760, 550, 360, 240 } do
		app:resize(pane, 800)
		app:frames(10)
		local x, y, w, h = bounds(app, "#chat-composer")
		expect(w).to_be(math.min(712, pane - 48))
		expect(x).to_be((pane - w) / 2)
		expect(h).to_be(148)
		expect(y + h / 2).to_be(360)
		local left, top, view, tall = bounds(app, editor)
		expect(left).to_be(x + 12)
		expect(top).to_be(y + 44)
		expect(view).to_be(w - 24)
		expect(tall).to_be(56)
		local project = bounds(app, 'role:button "Project"')
		local device = bounds(app, 'role:button "Device"')
		local setup = bounds(app, 'role:button "Ask Pacific to set up"')
		local branch, _, bw = bounds(app, 'role:button "Branch"')
		expect(project).to_be(x + 12)
		expect(project < device and device < setup and setup < branch).to_be(true)
		expect(branch + bw).to_be(x + w - 12)
		local mic, my = bounds(app, "#dictation-microphone")
		expect(mic).to_be(x + w - 36)
		expect(my).to_be(y + h - 36)
	end
	app:command("go_s2")
	app:frames(40)
	for _, pane in { 320, 720, 1100 } do
		app:resize(pane, 800)
		app:frames(10)
		local x, y, w, h = bounds(app, "#chat-composer")
		expect(w).to_be(math.min(896, pane - 32))
		expect(h).to_be(76)
		expect(app:tree(editor):match("@%d+")).to_be(node)
		local left, _, view = bounds(app, editor)
		local plus = bounds(app, 'role:button "Attach"')
		local mic = bounds(app, "#dictation-microphone")
		local _, model_y = bounds(app, 'role:button "Model"')
		expect(left).to_be(x + 12)
		expect(left + view <= plus and plus + 28 <= mic).to_be(true)
		expect(model_y >= y + 45 and model_y + 28 <= y + h).to_be(true)
	end
	expect(app:error()).to_be_nil()
end)

test("composer setup preserves an unsent draft and exposes Plan and access", function()
	local app = new_thread(960, 800)
	local field = 'role:textbox "Message"'
	app:type(field, "Keep these words")
	app:click('role:button "Ask Pacific to set up"')
	app:frames(20)
	expect(app:text(field)).to_contain("Keep these words\nInspect this project")
	expect(app:state("calls")).never.to_contain("send:")
	expect(app:has('role:button "Send message"')).to_be(true)
	app:click('role:button "Access"')
	app:frames(10)
	expect(app:has('~"Plan mode"')).to_be(true)
	expect(app:has('~"Supervised"')).to_be(true)
	expect(app:error()).to_be_nil()
end)

test("composer default wave yields to a custom wallpaper", function()
	local app = mount("shell_fixture.luau")
	app:resize(1400, 900)
	app:frames(30)
	expect(app:has("#thread-home-wave")).to_be(true)
	app:set_state("shell_wallpaper_image", { path = "assets/art/plate-1-night.jpg", name = "night", w = 2100, h = 700, x = 0.5, y = 0.5, zoom = 1 })
	app:set_state("shell_wallpaper", "image")
	app:frames(30)
	expect(app:has("#thread-home-wave")).to_be(false)
	expect(app:has("#wallpaper-layer")).to_be(true)
	app:set_state("shell_wallpaper", "none")
	app:frames(30)
	expect(app:has("#thread-home-wave")).to_be(true)
	expect(app:error()).to_be_nil()
end)
