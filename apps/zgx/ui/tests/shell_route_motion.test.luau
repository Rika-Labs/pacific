local function eventually(app: any, ok: () -> boolean, ms: number?): boolean
	local tries = math.ceil((ms or 15000) / 50)
	for _ = 1, tries do
		if ok() then
			return true
		end
		app:wait('"never shown, only waited past"', { timeout_ms = 50 })
	end
	return ok()
end

local function panel_width(app: any): number
	local most = 0
	for line in app:tree("#shell-files"):gmatch("[^\n]+") do
		if line:find(" #panel-pane-", 1, true) and not line:find(" hidden", 1, true) then
			most = math.max(most, tonumber(line:match(" %-?%d+,%-?%d+ (%d+)x%d+")) or 0)
		end
	end
	return most
end

local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	expect(app:error()).to_be_nil()
	return app
end

local function settled(app: any): number
	local last = -1
	expect(eventually(app, function(): boolean
		app:frames(5)
		local w = panel_width(app)
		local still = w == last
		last = w
		return still
	end)).to_be(true)
	return last
end

local function show_thread(app: any, title: string)
	app:click(`#shell-sidebar >> role:button "{title}"`)
end

test("switching to a thread with its panel open or closed lands at once, no step", function()
	local app = open()
	show_thread(app, "Fix the build")
	app:frames(20)
	app:click("#titlebar-split")
	local open_w = settled(app)
	expect(open_w > 300).to_be(true)
	show_thread(app, "Write the docs")
	app:frames(1)
	expect(panel_width(app)).to_be(0)
	show_thread(app, "Fix the build")
	app:frames(1)
	expect(panel_width(app)).to_be(open_w)
	app:click('#titlebar >> role:button "New thread"')
	app:frames(1)
	expect(panel_width(app)).to_be(0)
	show_thread(app, "Fix the build")
	app:frames(1)
	expect(panel_width(app)).to_be(open_w)
end)

test("the person's own toggle of the panel still eases open and shut", function()
	local app = open()
	show_thread(app, "Fix the build")
	app:frames(20)
	app:click("#titlebar-split")
	app:frames(3)
	local mid = panel_width(app)
	local open_w = settled(app)
	expect(mid > 0 and mid < open_w).to_be(true)
	app:click("#titlebar-split")
	app:frames(3)
	local closing = panel_width(app)
	expect(closing > 0 and closing < open_w).to_be(true)
end)

test("arriving at a thread whose panel is open at a chosen width, it's that width from the first frame", function()
	local app = open()
	app:resize(1283, 800)
	app:frames(30)
	show_thread(app, "Fix the build")
	app:frames(20)
	app:click("#titlebar-split")
	settled(app)
	app:click('#shell-threads >> role:slider "Resize sides"')
	for _ = 1, 12 do
		app:key("ArrowRight")
	end
	local chosen = settled(app)
	for _ = 1, 3 do
		show_thread(app, "Write the docs")
		expect(settled(app)).to_be(0)
		show_thread(app, "Fix the build")
		local seen = {}
		local wrong = false
		for _ = 1, 20 do
			app:frames(1)
			local w = panel_width(app)
			table.insert(seen, tostring(w))
			wrong = wrong or w ~= chosen
		end
		if wrong then
			error(`arrived at {table.concat(seen, " ")}, chosen {chosen}`)
		end
	end
end)

test("arriving after the window resized on a thread with no panel, the panel stands at its width from the first frame", function()
	local app = open()
	app:resize(1400, 800)
	app:frames(30)
	show_thread(app, "Fix the build")
	app:frames(20)
	app:click("#titlebar-split")
	settled(app)
	app:click('#shell-threads >> role:slider "Resize sides"')
	for _ = 1, 4 do
		app:key("ArrowLeft")
	end
	settled(app)
	for _, w in { 1150, 1000, 1300 } do
		show_thread(app, "Write the docs")
		expect(settled(app)).to_be(0)
		app:resize(w, 800)
		app:frames(10)
		show_thread(app, "Fix the build")
		local seen = {}
		for _ = 1, 20 do
			app:frames(1)
			table.insert(seen, panel_width(app))
		end
		local final = settled(app)
		for i, v in seen do
			if v ~= final then
				error(`at {w}: frame {i} {v}, settling at {final} ({table.concat(seen, " ")})`)
			end
		end
	end
end)

local function width_of(app: any, id: string): number?
	for line in app:tree("#shell"):gmatch("[^\n]+") do
		if line:find(` #{id} `, 1, true) and not line:find(" hidden", 1, true) then
			return tonumber(line:match(" %-?%d+,%-?%d+ (%d+)x%d+"))
		end
	end
	return nil
end
test("a split tab's content keeps one width as it opens and closes", function()
	local app = open()
	show_thread(app, "Fix the build")
	app:frames(20)
	local CONTENT, PAGE = "panel-empty", "shell-page-side"
	local function widths(click: string): { [string]: { number } }
		app:click(click)
		local seen: { [string]: { number } } = { [CONTENT] = {}, [PAGE] = {} }
		for _ = 1, 30 do
			app:frames(1)
			for id, list in seen do
				local w = width_of(app, id)
				if w and list[#list] ~= w then
					table.insert(list, w)
				end
			end
		end
		return seen
	end
	local opening = widths("#titlebar-split")
	expect(table.concat(opening[CONTENT], ", ")).to_be(tostring(opening[CONTENT][1]))
	expect(#opening[PAGE] > 4).to_be(true)
	local rest = opening[CONTENT][1]
	local closing = widths("#titlebar-split")
	expect(table.concat(closing[CONTENT], ", ")).to_be(tostring(rest))
	expect(panel_width(app)).to_be(0)
	expect(width_of(app, CONTENT)).to_be_nil()
end)

test("a tab over the whole view, split, eases beside its thread, never past where it ends", function()
	local app = open()
	show_thread(app, "Fix the build")
	app:frames(20)
	app:click('role:button "New Tab"')
	app:frames(20)
	app:click("#panel-open-browser")
	app:frames(2)
	local whole = panel_width(app)
	expect(whole > 800).to_be(true)
	app:click("#titlebar-split")
	local last, steps = whole, 0
	for _ = 1, 40 do
		app:frames(1)
		local w = panel_width(app)
		expect(w <= last).to_be(true)
		if w < last then
			steps += 1
		end
		last = w
	end
	expect(steps > 4).to_be(true)
	expect(last < 600).to_be(true)
end)
