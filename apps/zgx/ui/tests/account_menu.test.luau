local function box(app: any, target: string): any
	local line = app:tree(target):match("[^\n]+")
	local x, y, w, h = line:match(" (%-?[%d.]+),(%-?[%d.]+) ([%d.]+)x([%d.]+)")
	return { x = tonumber(x), y = tonumber(y), w = tonumber(w), h = tonumber(h) }
end

local function start(second_workspace: boolean?): any
	local app = mount("shell_fixture.luau")
	app:resize(1200, 800)
	app:frames(30)
	if second_workspace then
		app:set_state("settings_stub_second_workspace", true)
	end
	app:command("settings_stub.sign_in")
	app:frames(30)
	return app
end

local function open(app: any, scope: string)
	local target = `{scope} >> role:button "Ada"`
	local row = box(app, target)
	expect(row.h).to_be(32)
	local avatar = box(app, `{target} >> .account-avatar`)
	expect(avatar.h).to_be(24)
	expect(avatar.w).to_be(24)
	expect(avatar.y - row.y).to_be(4)
	expect(app:tree(target)).to_contain("Ada Lovelace")
	app:click(target)
	app:frames(30)
	local panel = box(app, 'role:dialog "Account menu"')
	expect(panel.w).to_be(224)
	expect(math.abs(panel.x - row.x) <= 0.5).to_be(true)
	expect(math.abs(row.y - panel.y - panel.h - 4) <= 0.5).to_be(true)
	for _, name in { "Profile", "Settings", "Appearance", "Sign out" } do
		expect(box(app, `role:menuitem "{name}"`).h).to_be(28)
	end
end

test("account menu opens upward at both sidebar feet and navigates to appearance and billing", function()
	local app = start()
	local foot = '#shell-sidebar >> role:button "Ada"'
	expect(app:tree(foot)).to_contain("Analytical Engines")
	open(app, "#shell-sidebar")
	expect(app:has('role:menuitem "Billing"')).to_be(false)
	expect(app:has('"Switch workspace"')).to_be(false)
	app:click('role:menuitem "Appearance"')
	app:frames(30)
	expect(app:state("shell_route_path")).to_be("/settings/appearance")
	app:command("cloud_stub.offer")
	app:frames(30)
	open(app, "#settings-nav")
	app:click('role:menuitem "Billing"')
	app:frames(30)
	expect(app:state("shell_route_path")).to_be("/settings/billing")
	expect(app:error()).to_be_nil()
end)

test("account menu sign out asks before leaving", function()
	local app = start()
	open(app, "#shell-sidebar")
	app:click('role:menuitem "Sign out"')
	app:frames(40)
	expect(app:has('role:dialog "Sign out of Pacific?"')).to_be(true)
	expect(table.find(app:state("settings_stub_calls"), "account.sign_out")).to_be_nil()
	app:key("Escape")
	app:frames(30)
	expect(table.find(app:state("settings_stub_calls"), "account.sign_out")).to_be_nil()
	expect(app:state("settings_sign_out_confirm")).to_be(false)
	expect(app:error()).to_be_nil()
end)

test("account menu switches among memberships and keeps the current one on failure", function()
	local app = start(true)
	for _, failed in { true, false } do
		open(app, "#shell-sidebar")
		expect(app:has('"Switch workspace"')).to_be(true)
		app:set_state("settings_stub_refuse", failed)
		app:click('role:checkbox "Research"')
		app:frames(30)
		local foot = app:tree('#shell-sidebar >> role:button "Ada"')
		expect(foot).to_contain(if failed then "Analytical Engines" else "Research")
	end
	expect(app:state("screens/onboarding/state.luau::last_org")).to_be("org_2")
	expect(app:error()).to_be_nil()
end)

test("account menu can be used from the keyboard", function()
	local app = start()
	open(app, "#shell-sidebar")
	app:key("ArrowDown")
	app:frames(10)
	app:key("Enter")
	app:frames(30)
	expect(app:state("shell_route_path")).to_be("/settings/general")
	expect(app:error()).to_be_nil()
end)
