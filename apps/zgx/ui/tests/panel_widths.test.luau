local PANE_LEAST = 300

local function width(app: any): number
	local most = 0
	for line in app:tree("#shell-files"):gmatch("[^\n]+") do
		if line:find(" #panel-pane-", 1, true) and not line:find(" hidden", 1, true) then
			most = math.max(most, tonumber(line:match(" %-?%d+,%-?%d+ (%d+)x%d+")) or 0)
		end
	end
	return most
end
local function route(app: any): string
	return tostring(app:state("shell_route_path"))
end
local function open_panel(app: any)
	app:click("#titlebar-split")
	app:frames(60)
end
local function widen(app: any, steps: number)
	app:click('role:slider "Resize sides"')
	app:frames(5)
	for _ = 1, steps do
		app:key("shift+ArrowLeft")
	end
	app:frames(40)
end

test("a plugin's page splits as a session does, and resized on either the other follows", function()
	local app = mount("shell_fixture.luau")
	app:resize(1400, 800)
	app:frames(30)
	app:click('#shell-sidebar >> role:button "Fix the build"')
	app:frames(20)
	open_panel(app)
	expect(width(app) >= PANE_LEAST).to_be(true)

	app:command("plugin_page")
	app:frames(30)
	expect(route(app)).to_be("/plugin/fixture/board")
	app:click('role:button "New Tab"')
	expect(app:wait("#panel-open-browser", { timeout_ms = 15000 })).to_be(true)
	app:click("#panel-open-browser")
	app:frames(30)
	open_panel(app)
	local on_page = width(app)
	expect(on_page >= PANE_LEAST).to_be(true)
	app:command("fixture.back")
	app:frames(60)
	expect(route(app)).to_be("/session/a1")
	expect(`session {width(app)}`).to_be(`session {on_page}`)

	app:command("fixture.forward")
	app:frames(60)
	expect(route(app)).to_be("/plugin/fixture/board")
	widen(app, 2)
	local widened = width(app)
	expect(widened > on_page).to_be(true)
	app:command("fixture.back")
	app:frames(60)
	expect(`session {width(app)}`).to_be(`session {widened}`)

	widen(app, 1)
	local again = width(app)
	expect(again > widened).to_be(true)
	app:command("fixture.forward")
	app:frames(60)
	expect(`page {width(app)}`).to_be(`page {again}`)
end)

test("a side narrowed never stands under its least as the window narrows", function()
	local app = mount("shell_fixture.luau")
	app:resize(1400, 800)
	app:frames(30)
	app:click('#shell-sidebar >> role:button "Fix the build"')
	app:frames(20)
	open_panel(app)
	app:click('role:slider "Resize sides"')
	app:frames(5)
	for _ = 1, 10 do
		app:key("shift+ArrowRight")
		app:frames(20)
	end
	app:frames(40)
	expect(width(app) >= PANE_LEAST).to_be(true)
	local w = 1400
	while w > 700 do
		w -= 25
		app:resize(w, 800)
		app:frames(4)
		local now = width(app)
		if now > 1 then
			expect(`{w}: {now >= PANE_LEAST - 0.5}`).to_be(`{w}: true`)
		end
	end
end)
