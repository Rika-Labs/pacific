local function settle(app: any)
	app:frames(30)
end

local function rested(app: any)
	app:wait("#never-shown", { timeout_ms = 900 })
	settle(app)
end

local function mounted(): any
	local app = mount("composer_place_fixture.luau")
	app:resize(900, 360)
	settle(app)
	return app
end

local function showing(app: any, sel: string): boolean
	if not app:has(sel) then
		return false
	end
	local first = string.match(app:tree(sel .. "[1]"), "[^\n]+") or ""
	return string.find(first, " hidden", 1, true) == nil
end

local function width(app: any, sel: string): number
	local first = string.match(app:tree(sel .. "[1]"), "[^\n]+") or ""
	return tonumber(string.match(first, " %-?%d+,%-?%d+ (%d+)x%d+")) or -1
end

local function existing(): any
	local app = mounted()
	app:set_state("test_place_fixed", { device = "Mac", name = "main", project = "pacific", worktree = false })
	settle(app)
	return app
end

test("composer place: wallpaper changes do not add an attached footer", function()
	local app = mounted()
	for _, art in { true, false, true } do
		app:set_state("test_place_art", art)
		settle(app)
		expect(app:count(".composer-tray")).to_be(0)
		expect(app:count(".composer-card")).to_be(1)
		expect(app:count(".composer-location")).to_be(1)
		expect(app:has("#composer-context")).to_be(false)
	end
	expect(app:error()).to_be(nil)
end)

test("composer place: where it runs leads, a worktree's glyph or a folder, then project › branch", function()
	local app = mounted()
	rested(app)
	expect(app:has("#composer-place-lead >> .place-lead-worktree")).to_be(true)
	expect(app:text("#composer-place-lead")).to_be("")
	expect(app:text("#composer-place-project[1]")).to_be("pacific")
	expect(showing(app, "#composer-place-branch")).to_be(true)
	expect(app:text("#composer-place-branch[1]")).to_be("pacific/create-readme-update-for-onboarding")
	app:set_state("test_place_checkout", "local")
	rested(app)
	expect(app:has("#composer-place-lead >> .place-lead-folder")).to_be(true)
	app:set_state("test_place_checkout", "worktree")
	app:set_state("test_place_project", "none")
	rested(app)
	expect(app:has("#composer-place-lead >> .place-lead-folder")).to_be(true)
	expect(app:text("#composer-place-project[1]")).to_be("No project")
	expect(showing(app, "#composer-place-branch")).to_be(false)
	expect(app:error()).to_be(nil)
end)

test("composer place: the project and branch retain their triggers in a narrow pane", function()
	local app = mounted()
	app:set_state("test_place_project", "atlas")
	app:set_state("test_place_w", 840)
	rested(app)
	expect(width(app, "#composer-place-project")).to_be(140)
	expect(width(app, "#composer-place-branch")).to_be(180)
	for _, w in { 440, 300, 240, 180 } do
		app:set_state("test_place_w", w)
		settle(app)
		expect(width(app, 'role:button "Project"') >= 22).to_be(true)
		expect(width(app, 'role:button "Branch"') >= 22).to_be(true)
	end
	expect(showing(app, "#composer-place-project")).to_be(false)
	expect(showing(app, "#composer-place-branch")).to_be(false)
	expect(app:has("#composer-place-lead >> .place-lead-worktree")).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("composer place: the context ring opens a card of the numbers, as Pacific writes them", function()
	local app = existing()
	app:hover("#composer-context")
	rested(app)
	expect(app:has("#composer-context-card")).to_be(true)
	expect(app:text("#composer-context-used")).to_be("408,389 / 1,000,000 tokens")
	expect(app:text("#composer-context-left")).to_be("591,611 tokens remaining")
	expect(app:has('#composer-context-card >> "41%"')).to_be(true)
	app:set_state("test_place_usage", { tokens = 1048576, window = 1000000 })
	settle(app)
	expect(app:text("#composer-context-left")).to_be("0 tokens remaining")
	expect(app:has('#composer-context-card >> "100%"')).to_be(true)
	app:set_state("test_place_usage", { window = 200000 })
	settle(app)
	expect(app:text("#composer-context-used")).to_be("200,000 token capacity")
	expect(app:text("#composer-context-left")).to_be("Waiting for context usage")
	expect(app:error()).to_be(nil)
end)

test("composer place: the context ring shows only once a window is reported", function()
	local app = existing()
	expect(showing(app, "#composer-context")).to_be(true)
	app:set_state("test_place_usage", nil)
	settle(app)
	expect(showing(app, "#composer-context")).to_be(false)
	app:set_state("test_place_usage", { tokens = 5417 })
	settle(app)
	expect(showing(app, "#composer-context")).to_be(false)
	app:set_state("test_place_usage", { tokens = 5417, window = 1048576 })
	settle(app)
	expect(showing(app, "#composer-context")).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("composer place: the metadata controls and context budget sit below a session", function()
	local app = existing()
	expect(app:has(".composer-location")).to_be(false)
	for _, sel in { 'role:button "Access"', 'role:button "Model"', "#composer-context" } do
		expect(app:tree(sel):match("x28") ~= nil).to_be(true)
	end
	expect(app:has('#composer-context >> "1.0M tokens"')).to_be(true)
end)

test("composer place: the context card is framed once, its layer hugging it", function()
	local app = existing()
	app:hover("#composer-context")
	rested(app)
	local function box(sel: string): { number }
		local first = string.match(app:tree(sel), "[^\n]+") or ""
		local x, y, w, h = string.match(first, " (%-?%d+),(%-?%d+) (%d+)x(%d+)")
		return { tonumber(x) or -1, tonumber(y) or -1, tonumber(w) or -1, tonumber(h) or -1 }
	end
	local layer = box('role:dialog "Tooltip"')
	local card = box("#composer-context-card")
	for i = 1, 4 do
		expect(math.abs(layer[i] - card[i]) <= 0.5).to_be(true)
	end
	expect(app:count('role:dialog "Tooltip" >> .hover-card-frame')).to_be(1)
	expect(app:error()).to_be(nil)
end)

test("composer place: new thread actions share the last line inside the card", function()
	local app = mounted()
	local function y(sel: string): number
		return tonumber(app:tree(sel):match(" %-?%d+,(%-?%d+) %d+x%d+")) or -1
	end
	local top = y('role:textbox "Message"') - 12
	expect(y('role:button "Branch"')).to_be(top - 32)
	expect(y('role:textbox "Message"')).to_be(top + 12)
	for _, sel in { 'role:button "Attach"', 'role:button "Access"', 'role:button "Model"', 'role:button "Dictate"' } do
		expect(y(sel)).to_be(top + 80)
	end
	expect(app:has('role:button "Send message"')).to_be(false)
	app:type('role:textbox "Message"', "hello")
	settle(app)
	expect(y('role:button "Send message"')).to_be(top + 80)
	expect(app:error()).to_be(nil)
end)

test("composer place: zgx's built-in menus take our menu tint and row wash", function()
	local app = mounted()
	for _, dark in { true, false } do
		app:set_state("test_place_dark", dark)
		app:frames(5)
		local t = app:state("test_place_menu_tokens") :: any
		expect(t.menu_bg).to_be(t.tint)
		expect(t.menu_hover).to_be(t.hover)
	end
	expect(app:error()).to_be(nil)
end)

local function chip_text(app: any, name: string): string
	local out = {}
	for line in app:tree(`role:button "{name}"`):gmatch("[^\n]+") do
		if not line:find(" hidden", 1, true) then
			local text = line:match('text "([^"]+)"') or line:match('#[%w%-]+ "([^"]+)"')
			if text then
				table.insert(out, text)
			end
		end
	end
	return table.concat(out, " ")
end

test("composer controls: short of room the effort goes before the model name", function()
	local app = mount("thread_fixture.luau")
	app:resize(800, 500)
	app:frames(60)
	expect(chip_text(app, "Model")).to_contain("High")
	app:resize(400, 500)
	settle(app)
	expect(chip_text(app, "Model")).never.to_contain("High")
	expect(chip_text(app, "Model")).to_contain("Opus")
	app:resize(240, 500)
	settle(app)
	expect(chip_text(app, "Model")).to_be("")
	expect(width(app, 'role:button "Access"')).to_be(28)
	app:resize(800, 500)
	settle(app)
	expect(chip_text(app, "Model")).to_contain("High")
	expect(app:error()).to_be_nil()
end)

test("composer place: project and device shortcuts update the draft location", function()
	local app = mounted()
	app:resize(900, 720)
	app:set_state("test_place_devices", {
		{ value = "fedora", label = "fedora", you = true },
		{ value = "mac", label = "Mac" },
	})
	app:set_state("test_place_device", "fedora")
	settle(app)
	app:click('role:button "Project"')
	settle(app)
	app:click('role:option "A Atlas Platform Monorepo"')
	settle(app)
	expect(app:state("test_place_project")).to_be("atlas")
	app:click('role:button "Device"')
	settle(app)
	app:click('role:option "Mac"')
	settle(app)
	expect(app:state("test_place_device")).to_be("mac")
	expect(app:error()).to_be_nil()
end)

test("composer place: Work in submenus open immediately on hover", function()
	local app = mounted()
	app:set_state("test_place_devices", {
		{ value = "fedora", label = "fedora", you = true },
		{ value = "mac", label = "Mac" },
	})
	app:set_state("test_place_device", "fedora")
	settle(app)
	app:click('role:button "Branch"')
	settle(app)
	app:hover('role:menuitem "Device"')
	expect(app:has('"Search devices…"')).to_be(true)
	expect(app:has('"Mac"')).to_be(true)
	app:hover('role:menuitem "Project"')
	expect(showing(app, '"Search devices…"')).to_be(false)
	expect(app:has('"Search projects…"')).to_be(true)
	expect(app:has('"Atlas Platform Monorepo"')).to_be(true)
	app:hover('role:menuitem "Checkout"')
	expect(showing(app, '"Search projects…"')).to_be(false)
	expect(app:has('"An isolated copy, on a branch of its own."')).to_be(true)
	app:hover('role:option "Local checkout Work in the project\'s own folder."')
	app:click('role:option "Local checkout Work in the project\'s own folder."')
	settle(app)
	expect(app:has("#composer-place-lead >> .place-lead-folder")).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("composer place: hover submenus close after leaving the row and panel", function()
	local app = mounted()
	app:click('role:button "Branch"')
	settle(app)
	app:hover('role:menuitem "Project"')
	expect(showing(app, '"Search projects…"')).to_be(true)
	app:hover('"Work in"')
	app:wait("#never-shown", { timeout_ms = 250 })
	expect(showing(app, '"Search projects…"')).to_be(false)
	app:hover('role:menuitem "Project"')
	app:hover('"Atlas Platform Monorepo"')
	app:wait("#never-shown", { timeout_ms = 250 })
	expect(showing(app, '"Search projects…"')).to_be(true)
	app:hover('role:menuitem "Project"')
	app:wait("#never-shown", { timeout_ms = 250 })
	expect(showing(app, '"Search projects…"')).to_be(true)
	app:hover('"Atlas Platform Monorepo"')
	app:hover('"Work in"')
	app:wait("#never-shown", { timeout_ms = 250 })
	expect(showing(app, '"Search projects…"')).to_be(false)
	expect(showing(app, '"Search branches…"')).to_be(true)
	expect(app:error()).to_be(nil)
end)

test("composer place: on Cloud, what its machine reaches stands in the checkout's place", function()
	local app = mounted()
	app:set_state("test_place_devices", {
		{ value = "fedora", label = "fedora", you = true },
		{ value = "cloud", label = "Cloud", cloud = true },
	})
	app:set_state("test_place_device", "fedora")
	settle(app)
	app:click('role:button "Branch"')
	settle(app)
	expect(app:has('role:menuitem "Checkout"')).to_be(true)
	expect(app:has('role:menuitem "Reaches"')).to_be(false)
	app:set_state("test_place_device", "cloud")
	settle(app)
	expect(showing(app, 'role:menuitem "Checkout"')).to_be(false)
	expect(showing(app, 'role:menuitem "Reaches"')).to_be(true)
	expect(app:has('"All devices"')).to_be(true)
	expect(app:has("#composer-place-lead >> .place-lead-cloud")).to_be(true)
	app:hover('role:menuitem "Reaches"')
	expect(app:has('"Only its own machine and the threads it starts."')).to_be(true)
	app:click('role:option "Isolated Only its own machine and the threads it starts."')
	settle(app)
	expect(app:state("test_place_reach")).to_be("isolated")
	expect(app:error()).to_be(nil)
end)

test("composer place: a new Cloud thread shows the account's default reach until one is picked", function()
	local app = mounted()
	app:set_state("test_place_devices", { { value = "cloud", label = "Cloud", cloud = true } })
	app:set_state("test_place_device", "cloud")
	app:set_state("test_place_reach_default", "isolated")
	settle(app)
	app:click('role:button "Branch"')
	settle(app)
	expect(showing(app, 'role:menuitem "Reaches"')).to_be(true)
	expect(app:has('"Isolated"')).to_be(true)
	expect(app:state("test_place_reach")).to_be(nil)
	expect(app:error()).to_be(nil)
end)

test("composer place: an existing thread's chip opens where it works, with nothing to change", function()
	local app = mounted()
	app:set_state("test_place_fixed", { device = "Mac", name = "main", worktree = true, project = "pacific", hue = "violet" })
	rested(app)
	expect(app:has("#composer-place-lead >> .place-lead-worktree")).to_be(true)
	app:click('role:button "Branch main"')
	settle(app)
	expect(app:has('"Work in"')).to_be(true)
	expect(app:has('role:menuitem "Device"')).to_be(true)
	expect(app:has('role:menuitem "Project"')).to_be(true)
	expect(app:has('role:menuitem "Checkout"')).to_be(true)
	app:hover('role:menuitem "Device"')
	app:click('role:menuitem "Device"')
	settle(app)
	expect(app:has('"Search devices…"')).to_be(false)
	app:hover('role:menuitem "Project"')
	expect(app:has('"Search projects…"')).to_be(false)
	expect(app:has('"Search branches…"')).to_be(false)
	expect(app:has('role:menuitem "Reaches"')).to_be(false)
	expect(app:error()).to_be(nil)
end)

test("composer place: an existing Cloud thread leads with Cloud's glyph, and its reach can change", function()
	local app = mounted()
	app:set_state("test_place_fixed", { device = "Cloud", name = "main", worktree = false, project = "pacific", cloud = true, reach = "devices" })
	rested(app)
	expect(app:has("#composer-place-lead >> .place-lead-cloud")).to_be(true)
	app:click('role:button "Branch main"')
	settle(app)
	expect(app:has('role:menuitem "Checkout"')).to_be(false)
	expect(showing(app, 'role:menuitem "Reaches"')).to_be(true)
	expect(app:has('"All devices"')).to_be(true)
	app:hover('role:menuitem "Reaches"')
	app:click('role:option "Isolated Only its own machine and the threads it starts."')
	settle(app)
	expect(app:state("test_place_reach_picked")).to_be("isolated")
	expect(app:error()).to_be(nil)
end)

test("composer place: an edge that can't keep a reach offers no choice of it", function()
	local app = mounted()
	app:set_state("test_place_devices", { { value = "cloud", label = "Cloud", cloud = true } })
	app:set_state("test_place_device", "cloud")
	app:set_state("test_place_reach_default", nil)
	settle(app)
	app:click('role:button "Branch"')
	settle(app)
	expect(app:has('role:menuitem "Device"')).to_be(true)
	expect(showing(app, 'role:menuitem "Reaches"')).to_be(false)
	expect(app:error()).to_be(nil)
end)

test("composer place: Work in submenus keep a slight gap from the parent dropdown", function()
	local app = mounted()
	app:set_state("test_place_devices", {
		{ value = "fedora", label = "fedora", you = true },
		{ value = "mac", label = "Mac" },
	})
	app:set_state("test_place_device", "fedora")
	settle(app)
	app:click('role:button "Branch"')
	settle(app)
	app:hover('role:menuitem "Device"')
	settle(app)
	local function rect(sel: string): (number, number, number, number)
		local first = string.match(app:tree(sel), "[^\n]+") or ""
		local x, y, w, h = string.match(first, " (%-?%d+),(%-?%d+) (%d+)x(%d+)")
		return tonumber(x) or -1, tonumber(y) or -1, tonumber(w) or -1, tonumber(h) or -1
	end
	local px, _, pw = rect(".dropdown-panel[1]")
	local sx, _, sw = rect(".dropdown-panel[2]")
	local gap = if sx < px then px - (sx + sw) else sx - (px + pw)
	expect(gap >= 1 and gap <= 4).to_be(true)
	expect(app:error()).to_be(nil)
end)
