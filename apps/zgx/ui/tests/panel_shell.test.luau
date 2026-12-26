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

local function panel_open(app: any, id: string): boolean
	local s = ((app:state("panel_sessions") :: any) or {})[`thread:{id}`]
	return s ~= nil and s.active ~= nil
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

local function box(app: any, id: string): { x: number, y: number, w: number, h: number }?
	for line in app:tree("#shell"):gmatch("[^\n]+") do
		if line:find(` #{id} `, 1, true) or line:sub(-#id - 2) == ` #{id}` then
			local x, y, w, h = line:match(" (%-?%d+),(%-?%d+) (%d+)x(%d+)")
			if x then
				return { x = tonumber(x) :: number, y = tonumber(y) :: number, w = tonumber(w) :: number, h = tonumber(h) :: number }
			end
		end
	end
	return nil
end

local function show_thread(app: any, title: string)
	app:click(`#shell-sidebar >> role:button "{title}"`)
	app:frames(20)
end

local function toggle(app: any)
	app:click("#titlebar-split")
	app:frames(60)
end

local function open_kind(app: any, kind: string)
	app:click('role:button "New Tab"')
	expect(app:wait(`#panel-open-{kind}`, { timeout_ms = 15000 })).to_be(true)
	app:click(`#panel-open-{kind}`)
	expect(app:wait(".panel-tab", { timeout_ms = 15000 })).to_be(true)
	app:frames(30)
end

local function open_files_tab(app: any)
	open_kind(app, "files")
	expect(panel_width(app) > 700).to_be(true)
end

local function open_files_beside(app: any)
	open_files_tab(app)
	toggle(app)
	expect(panel_width(app) > 300 and panel_width(app) < 700).to_be(true)
end

test("Find from the thread opens thread Find when a hidden browser has Find open", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	show_thread(app, "Fix the build")
	open_kind(app, "browser")
	app:click(".panel-tab")
	app:command("shell.find")
	expect(app:wait('role:textbox "Find in page"')).to_be(true)
	app:click("#session-tab-a1")
	app:frames(60)
	expect(panel_width(app)).to_be(0)
	app:click('role:textbox "Message"')
	app:command("shell.find")
	app:frames(20)
	expect(app:state("thread.find.shown")).to_be(true)
end)

test("closing a thread's last tab goes back to the thread, a split tab easing shut; other threads keep theirs", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	expect(app:error()).to_be_nil()
	show_thread(app, "Write the docs")
	open_files_beside(app)
	show_thread(app, "Fix the build")
	open_files_beside(app)
	expect(panel_open(app, "a1")).to_be(true)
	expect(panel_open(app, "a2")).to_be(true)
	local open_w = panel_width(app)
	app:click(".panel-tab")
	app:key("cmd+w")
	expect(eventually(app, function(): boolean
		return not panel_open(app, "a1")
	end)).to_be(true)
	app:frames(3)
	local mid = panel_width(app)
	expect(mid > 0 and mid < open_w).to_be(true)
	expect(eventually(app, function(): boolean
		app:frames(5)
		return panel_width(app) == 0
	end)).to_be(true)
	expect(panel_open(app, "a2")).to_be(true)
	show_thread(app, "Write the docs")
	expect(eventually(app, function(): boolean
		app:frames(5)
		return panel_width(app) == open_w and app:has(".panel-tab")
	end)).to_be(true)
	show_thread(app, "Fix the build")
	expect(app:has(".panel-tab")).to_be(false)
end)

local function focused(app: any): string
	for line in app:tree():gmatch("[^\n]+") do
		if line:find(" focused", 1, true) then
			return line
		end
	end
	return ""
end

local function tab_reaches_panel(app: any, n: number): boolean
	for _ = 1, n do
		app:key("Tab")
		app:frames(4)
		local line = focused(app)
		if line:find("#panel-tab-", 1, true) or line:find("Resize sides", 1, true) then
			return true
		end
	end
	return false
end

test("a closed tab leaves nothing to Tab to: it comes back as it opens", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	show_thread(app, "Fix the build")
	expect(panel_open(app, "a1")).to_be(false)
	expect(panel_width(app)).to_be(0)
	expect(tab_reaches_panel(app, 60)).to_be(false)
	toggle(app)
	expect(tab_reaches_panel(app, 80)).to_be(true)
	app:key("Escape")
	app:click("#session-tab-a1")
	toggle(app)
	expect(panel_width(app)).to_be(0)
end)

local function home_made(app: any): boolean
	return app:tree("#shell", { all = true }):find("#panel-home-block", 1, true) ~= nil
end

test("a thread switched to makes no overview until it's opened, then has it at once", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	show_thread(app, "Fix the build")
	expect(home_made(app)).to_be(false)
	show_thread(app, "Write the docs")
	expect(home_made(app)).to_be(false)
	app:click("#titlebar-split")
	app:frames(1)
	expect(home_made(app)).to_be(true)
	expect(app:wait("#panel-empty", { timeout_ms = 15000 })).to_be(true)
	app:click("#titlebar-split")
	expect(eventually(app, function(): boolean
		app:frames(5)
		return panel_width(app) == 0 and not home_made(app)
	end)).to_be(true)
end)

test("closing a thread's last tab, the panel shuts on what it showed: no frame of its home", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	show_thread(app, "Fix the build")
	open_files_beside(app)
	expect(app:has("#files-pane")).to_be(true)
	app:click(".panel-tab")
	app:key("cmd+w")
	local seen = 0
	for _ = 1, 120 do
		app:frames(1)
		if panel_width(app) == 0 then
			break
		end
		seen += 1
		expect(app:has("#panel-empty")).to_be(false)
		expect(app:has("#files-pane")).to_be(true)
	end
	expect(seen > 3).to_be(true)
	expect(app:has(".panel-tab")).to_be(false)
end)

test("the last terminal keeps its state while the panel eases shut", function()
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	show_thread(app, "Fix the build")
	open_kind(app, "terminal")
	expect(eventually(app, function(): boolean
		local s = app:state("panel_sessions")["thread:a1"]
		return s ~= nil and s.tabs[1] ~= nil and s.tabs[1].terminal ~= nil
	end)).to_be(true)
	toggle(app)
	local open_w = panel_width(app)
	local terminal = app:state("panel_sessions")["thread:a1"].tabs[1].terminal
	app:click(".panel-tab")
	app:key("cmd+w")
	local mid = open_w
	for _ = 1, 120 do
		app:frames(1)
		mid = panel_width(app)
		if not panel_open(app, "a1") and mid < open_w then
			break
		end
	end
	expect(mid > 0 and mid < open_w).to_be(true)
	local tabs = app:state("panel_sessions")["thread:a1"].tabs
	expect(#tabs).to_be(0)
	expect(terminal).never.to_be_nil()
	expect(app:has("#panel-pane-tab1")).to_be(true)
	expect(eventually(app, function(): boolean
		app:frames(5)
		return panel_width(app) == 0 and not app:has("#panel-pane-tab1")
	end)).to_be(true)
end)

local function tree_w(app: any): number
	local b = box(app, "files-tree-beside")
	local pane = box(app, "files-pane")
	if not b or not pane or b.w == 0 then
		return 0
	end
	return math.max(0, math.min(b.x + b.w, pane.x + pane.w) - math.max(b.x, pane.x))
end

test("Files with no file and its tree put away shows the tree, never an empty file; a file chosen shows alone", function()
	local app = mount("shell_fixture.luau")
	app:resize(1440, 900)
	app:frames(30)
	show_thread(app, "Fix the build")
	open_files_tab(app)
	expect(tree_w(app) > 200).to_be(true)
	app:click('#files-pane >> role:button "Toggle File Tree"')
	for _ = 1, 30 do
		app:frames(1)
		expect(tree_w(app) > 200).to_be(true)
	end
	app:click('#files-pane >> role:treeitem "README.md"')
	expect(app:wait('#file-viewer-head >> "README.md"', { timeout_ms = 15000 })).to_be(true)
	expect(eventually(app, function(): boolean
		app:frames(5)
		return tree_w(app) == 0
	end)).to_be(true)
end)

test("switching the panel's tabs, Files or not, and its tree in or out, never moves the panel's width, wide or narrow", function()
	for _, size in { { 1440, 900 }, { 1100, 760 } } do
		local app = mount("shell_fixture.luau")
		app:resize(size[1], size[2])
		app:frames(30)
		show_thread(app, "Fix the build")
		open_files_beside(app)
		local w = panel_width(app)
		expect(w > 300).to_be(true)
		local function held(what: string, act: () -> ())
			act()
			for f = 1, 30 do
				app:frames(1)
				expect(`{size[1]}, {what}, frame {f}: {panel_width(app)}`).to_be(`{size[1]}, {what}, frame {f}: {w}`)
			end
		end
		open_kind(app, "browser")
		app:click("#titlebar-split")
		app:frames(60)
		-- The two panels start on opposite sides of their splits. With odd room the
		-- left gets the spare point. Each split must hold its exact width throughout.
		expect(math.abs(panel_width(app) - w) <= 1).to_be(true)
		w = panel_width(app)
		held("back to Files", function()
			app:click('#session-tabs >> role:tab "Files"')
		end)
		held("its tree toggled", function()
			app:click('#files-pane >> role:button "Toggle File Tree"')
		end)
		held("its tree toggled back", function()
			app:click('#files-pane >> role:button "Toggle File Tree"')
		end)
		expect(app:error()).to_be_nil()
	end
end)
