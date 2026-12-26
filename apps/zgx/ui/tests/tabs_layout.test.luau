local function open(w: number?): any
	local app = mount("shell_fixture.luau")
	app:resize(w or 1400, 800)
	app:frames(30)
	app:click('#shell-sidebar >> role:button "Fix the build"')
	app:frames(30)
	return app
end

local function add(app: any, kind: string)
	app:click('role:button "New Tab"')
	expect(app:wait(`#panel-open-{kind}`, { timeout_ms = 5000 })).to_be(true)
	app:click(`#panel-open-{kind}`)
	app:frames(40)
end

local function box(app: any, target: string): { x: number, y: number, w: number, h: number }
	local x, y, w, h = (app:tree(target):match("[^\n]+") :: string):match(" (%-?%d+),(%-?%d+) (%d+)x(%d+)")
	return { x = tonumber(x) :: number, y = tonumber(y) :: number, w = tonumber(w) :: number, h = tonumber(h) :: number }
end

local function tabs(app: any, key: string?): any
	return ((app:state("panel_sessions") :: any) or {})[key or "thread:a1"] or { tabs = {} }
end

local function pane(app: any, id: string): { x: number, y: number, w: number, h: number }?
	for line in app:tree("#shell"):gmatch("[^\n]+") do
		if line:find(if id == "here" then " #shell-page-side " else ` #panel-pane-{id} `, 1, true) and not line:find(" hidden", 1, true) then
			local x, y, w, h = line:match(" (%-?%d+),(%-?%d+) (%d+)x(%d+)")
			if tonumber(w) == 0 then
				return nil
			end
			return { x = tonumber(x) :: number, y = tonumber(y) :: number, w = tonumber(w) :: number, h = tonumber(h) :: number }
		end
	end
	return nil
end

local function shown(app: any): string
	local out: { any } = {}
	local ids = { "here" }
	for _, t in tabs(app).tabs do
		table.insert(ids, t.id)
	end
	for _, id in ids do
		local p = pane(app, id)
		if p then
			table.insert(out, { id = id, x = p.x })
		end
	end
	table.sort(out, function(a, b)
		return a.x < b.x
	end)
	local names: { string } = {}
	for _, o in out do
		table.insert(names, o.id)
	end
	return table.concat(names, " ")
end

local function row(app: any): string
	local out: { string } = {}
	for line in app:tree("#session-tabs"):gmatch("[^\n]+") do
		local id = line:match("#panel%-tab%-(%w+) tab ")
		if id then
			table.insert(out, id)
		elseif line:find("#session%-tab%-[%w-]+ tab ") then
			table.insert(out, "here")
		end
	end
	return table.concat(out, " ")
end

local function split(app: any)
	app:click("#titlebar-split")
	app:frames(60)
end

local function tab(app: any, n: number): string
	return `#panel-tab-{tabs(app).tabs[n].id}`
end

local function pick(app: any, target: string, name: string)
	app:right_click(target)
	app:frames(20)
	app:click(`role:menuitem "{name}"`)
	app:frames(60)
end

local HERE = "#session-tab-a1"

test("every kind of tab opens over the whole view, beside its thread's tab in one row; a click on that goes back", function()
	local app = open()
	expect(shown(app)).to_be("here")
	local page = pane(app, "here") :: any
	for n, kind in { "browser", "files", "terminal", "side-thread" } do
		add(app, kind)
		local id = tabs(app).tabs[n].id
		expect(`{kind}: {shown(app)}`).to_be(`{kind}: {id}`)
		local p = pane(app, id) :: any
		expect(p.x).to_be(page.x)
		expect(p.w).to_be(page.w)
	end
	expect(row(app)).to_be("here tab1 tab2 tab3 tab4")
	local thread, first = box(app, HERE), box(app, tab(app, 1))
	expect(first.x >= thread.x + thread.w).to_be(true)
	expect(first.y).to_be(thread.y)
	local last, new = box(app, tab(app, 4)), box(app, 'role:button "New Tab"')
	expect(new.x >= last.x + last.w and new.x <= last.x + last.w + 12).to_be(true)
	app:click(HERE)
	app:frames(5)
	expect(shown(app)).to_be("here")
	expect(#tabs(app).tabs).to_be(4)
	app:click(tab(app, 1))
	app:frames(5)
	expect(shown(app)).to_be("tab1")
	expect(app:error()).to_be_nil()
end)

test("a tab stands on the card it opens: its foot is the card's top", function()
	local app = open()
	local tab, page = box(app, "#session-tab-a1"), box(app, "#shell-page")
	local gap = page.y - (tab.y + tab.h)
	expect(gap >= 0 and gap <= 3).to_be(true)
	expect(tab.x >= page.x - 1).to_be(true)
end)

test("Split view shows a tab and the last one beside it, no tab moving; again, it's back over the whole view", function()
	local app = open()
	add(app, "browser")
	local whole = (pane(app, "tab1") :: any).w
	local before = row(app)
	split(app)
	expect(shown(app)).to_be("here tab1")
	expect(row(app)).to_be(before)
	local page, files = pane(app, "here") :: any, pane(app, "tab1") :: any
	expect(page.w > 300 and files.w > 300).to_be(true)
	expect(math.abs(page.w - files.w) <= 1).to_be(true)
	expect(page.x + page.w <= files.x).to_be(true)
	expect(app:has(".tab-group")).to_be(true)
	expect(app:tree("#titlebar-split")).to_contain("Full view")
	split(app)
	expect(shown(app)).to_be("tab1")
	expect((pane(app, "tab1") :: any).w).to_be(whole)
	expect(app:has(".tab-group")).to_be(false)
	expect(app:tree("#titlebar-split")).to_contain("Split view")
end)

test("a split stays as it is while another tab is shown, and a click on either of its tabs brings it back", function()
	local app = open()
	add(app, "browser")
	split(app)
	add(app, "terminal")
	expect(shown(app)).to_be(tabs(app).tabs[2].id)
	app:click(tab(app, 1))
	app:frames(60)
	expect(shown(app)).to_be("here tab1")
	app:click(tab(app, 2))
	app:frames(60)
	expect(shown(app)).to_be(tabs(app).tabs[2].id)
	app:click(HERE)
	app:frames(60)
	expect(shown(app)).to_be("here tab1")
	local lit, thread = box(app, "#session-tab-chosen"), box(app, HERE)
	expect(lit.x >= thread.x and lit.x + lit.w <= thread.x + thread.w).to_be(true)
end)

test("three and four tabs share the screen, side by side in the row's order", function()
	local app = open(2000)
	add(app, "browser")
	add(app, "files")
	add(app, "terminal")
	app:click(HERE)
	app:frames(10)
	for _, id in { "tab1", "tab2", "tab3" } do
		pick(app, `#panel-tab-{id}`, "Split with Current Tab")
	end
	expect(shown(app)).to_be("here tab1 tab2 tab3")
	expect(row(app)).to_be("here tab1 tab2 tab3")
	local total, last = 0, nil :: any
	for _, id in { "here", "tab1", "tab2", "tab3" } do
		local p = pane(app, id) :: any
		expect(p.w >= 300).to_be(true)
		if last then
			expect(p.x >= last.x + last.w).to_be(true)
		end
		total += p.w
		last = p
	end
	expect(total > 1600).to_be(true)
	expect(app:count(".tab-group")).to_be(1)
	expect(app:error()).to_be_nil()
end)

test("there can be two splits: a tab is in one at most, and each comes back whole", function()
	local app = open()
	add(app, "browser")
	split(app)
	add(app, "files")
	add(app, "terminal")
	split(app)
	expect(shown(app)).to_be(`{tabs(app).tabs[2].id} {tabs(app).tabs[3].id}`)
	expect(app:count(".tab-group")).to_be(2)
	app:click(HERE)
	app:frames(60)
	expect(shown(app)).to_be("here tab1")
	app:click(tab(app, 3))
	app:frames(60)
	expect(shown(app)).to_be(`{tabs(app).tabs[2].id} {tabs(app).tabs[3].id}`)
end)

test("a tab's menu switches sides, moves it along the row, and takes it out of its split", function()
	local app = open()
	add(app, "browser")
	add(app, "terminal")
	pick(app, tab(app, 2), "Move Left")
	expect(row(app)).to_be("here tab2 tab1")
	pick(app, "#panel-tab-tab2", "Move Right")
	expect(row(app)).to_be("here tab1 tab2")
	app:click(HERE)
	app:frames(10)
	pick(app, "#panel-tab-tab1", "Split with Current Tab")
	expect(shown(app)).to_be("here tab1")
	pick(app, "#panel-tab-tab1", "Switch Sides")
	expect(shown(app)).to_be("tab1 here")
	expect(row(app)).to_be("tab1 here tab2")
	pick(app, HERE, "Switch Sides")
	expect(shown(app)).to_be("here tab1")
	pick(app, "#panel-tab-tab1", "Remove from Split")
	expect(app:has(".tab-group")).to_be(false)
	expect(#tabs(app).tabs).to_be(2)
	expect(app:error()).to_be_nil()
end)

test("closing a tab goes to what was shown before it: the tab before, then the thread", function()
	local app = open()
	add(app, "browser")
	add(app, "files")
	app:click(tab(app, 1))
	app:frames(10)
	app:click(tab(app, 2))
	app:frames(10)
	app:key("cmd+w")
	app:frames(60)
	expect(#tabs(app).tabs).to_be(1)
	expect(shown(app)).to_be("tab1")
	app:click(tab(app, 1))
	app:key("cmd+w")
	app:frames(60)
	expect(#tabs(app).tabs).to_be(0)
	expect(shown(app)).to_be("here")
end)

test("closing a tab in a split leaves the others as they were, with the room it had", function()
	local app = open(2000)
	add(app, "browser")
	add(app, "terminal")
	app:click(HERE)
	app:frames(10)
	pick(app, tab(app, 1), "Split with Current Tab")
	pick(app, tab(app, 2), "Split with Current Tab")
	expect(shown(app)).to_be("here tab1 tab2")
	local was = (pane(app, "here") :: any).w
	app:click(tab(app, 1))
	app:key("cmd+w")
	app:frames(60)
	expect(shown(app)).to_be("here tab2")
	expect((pane(app, "here") :: any).w > was).to_be(true)
	expect(row(app)).to_be("here tab2")
	expect(app:count(".tab-group")).to_be(1)
end)

test("each thread has tabs of its own, and shows them as they were left", function()
	local app = open()
	add(app, "browser")
	split(app)
	app:click('#shell-sidebar >> role:button "Write the docs"')
	app:frames(30)
	expect(pane(app, "here")).never.to_be_nil()
	expect(app:has(".panel-tab")).to_be(false)
	expect(app:has(".tab-group")).to_be(false)
	app:click('#shell-sidebar >> role:button "Fix the build"')
	app:frames(5)
	expect(shown(app)).to_be("here tab1")
end)

test("the + menu lists what a tab can be, by name and letter, and opens right under the + button", function()
	local app = open()
	local plus = box(app, 'role:button "New Tab"')
	app:click('role:button "New Tab"')
	app:frames(20)
	local menu = app:tree("#panel-menu")
	for _, id in { "overview", "browser", "files", "terminal", "side-thread", "fork" } do
		expect(menu).to_contain(`#panel-open-{id}`)
	end
	local dialog = box(app, 'role:dialog "New Tab"')
	expect(math.abs(dialog.x - plus.x) <= 4).to_be(true)
	expect(dialog.y - plus.y - plus.h).to_be(4)
	expect(box(app, "#panel-open-browser").h).to_be(28)
	app:key("Escape")
	app:frames(20)
	expect(app:tree("#panel-menu"):match("[^\n]+")).to_contain(" hidden")
end)

test("all tabs have the exact same width regardless of title length", function()
	local app = open(1600)
	app:command("long_titles")
	app:frames(10)
	for _, kind in { "overview", "browser", "files", "terminal" } do
		add(app, kind)
	end
	local first = box(app, HERE)
	expect(first.w).to_be(180)
	for i = 1, 4 do
		local b = box(app, tab(app, i))
		expect(b.w).to_be(first.w)
		expect(b.h).to_be(first.h)
	end
	app:click('#titlebar >> role:button "New thread"')
	app:frames(30)
	expect(box(app, "#page-tab").w).to_be(first.w)
	expect(app:error()).to_be_nil()
end)

test("with more tabs than fit, the plus stays in the window and the newest tab is in view", function()
	local app = open(900)
	for _ = 1, 8 do
		add(app, "terminal")
	end
	app:frames(40)
	local bar = box(app, "#session-tabs-scroll")
	local plus = box(app, '#session-tabs >> role:button "New Tab"')
	expect(plus.w > 0 and plus.x + plus.w <= 900).to_be(true)
	expect(plus.x >= bar.x + bar.w - 1).to_be(true)
	local last = box(app, "#panel-tab-tab8")
	expect(last.x >= bar.x - 1 and last.x + last.w <= bar.x + bar.w + 1).to_be(true)
	expect(app:count(".panel-tab")).to_be(8)
	app:click('#session-tabs >> role:button "New Tab"')
	app:frames(30)
	expect(app:count('role:dialog "New Tab"')).to_be(1)
	local menu = box(app, 'role:dialog "New Tab"')
	expect(menu.y - plus.y - plus.h).to_be(4)
	expect(app:error()).to_be_nil()
end)

test("a window too narrow for two shows the active one whole, and both again as it widens", function()
	local app = open(1000)
	app:click('role:button "Toggle sidebar"')
	app:frames(60)
	add(app, "browser")
	split(app)
	expect(shown(app)).to_be("here tab1")
	app:resize(600, 800)
	app:frames(60)
	expect(shown(app)).to_be("tab1")
	expect((pane(app, "tab1") :: any).w > 560).to_be(true)
	app:click(HERE)
	app:frames(60)
	expect(shown(app)).to_be("here")
	app:resize(1000, 800)
	app:frames(60)
	expect(shown(app)).to_be("here tab1")
	expect(app:error()).to_be_nil()
end)

test("too narrow for the whole split, as many as fit show, the active one always among them", function()
	local app = open(2000)
	for _, kind in { "browser", "files", "terminal" } do
		add(app, kind)
	end
	app:click(HERE)
	app:frames(10)
	for _, id in { "tab1", "tab2", "tab3" } do
		pick(app, `#panel-tab-{id}`, "Split with Current Tab")
	end
	app:click(HERE)
	app:resize(1000, 800)
	app:frames(60)
	expect(shown(app)).to_be("here tab1")
	app:click("#panel-tab-tab3")
	app:frames(60)
	expect(shown(app)).to_be("tab2 tab3")
	expect(row(app)).to_be("here tab1 tab2 tab3")
	app:resize(2000, 800)
	app:frames(60)
	expect(shown(app)).to_be("here tab1 tab2 tab3")
end)

test("the edge between two sides moves with the keys, and a double-click makes them even", function()
	local app = open(1600)
	add(app, "browser")
	split(app)
	local even = (pane(app, "here") :: any).w
	app:click('role:slider "Resize sides"')
	app:key("Right")
	app:key("Right")
	app:frames(40)
	expect((pane(app, "here") :: any).w > even).to_be(true)
	app:double_click('role:slider "Resize sides"')
	app:frames(60)
	expect(math.abs((pane(app, "here") :: any).w - even) <= 1).to_be(true)
end)

test("clicking the thread you're in, in the sidebar, shows it: out of a file over the whole view, and beside one left as it is", function()
	local app = open()
	local thread = '#shell-sidebar >> role:button "Fix the build"'
	add(app, "files")
	expect(shown(app)).to_be("tab1")
	app:click(thread)
	app:frames(40)
	expect(shown(app)).to_be("here")
	split(app)
	app:click("#panel-tab-tab1")
	app:frames(20)
	app:click(thread)
	app:frames(40)
	expect(shown(app)).to_be("here tab1")
	expect(tabs(app).active).to_be(nil)
end)
