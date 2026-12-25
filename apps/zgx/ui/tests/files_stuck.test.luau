local function open(): any
	local app = mount("shell_fixture.luau")
	app:resize(1440, 900)
	app:frames(30)
	app:click('#shell-sidebar >> role:button "Fix the build"')
	app:frames(20)
	app:click('role:button "New Tab"')
	app:frames(20)
	app:click("#panel-open-files")
	app:frames(60)
	app:click('role:treeitem "README.md"')
	expect(app:wait('#file-viewer-head >> "README.md"', { timeout_ms = 15000 })).to_be(true)
	app:frames(60)
	return app
end

local function tree_shows(app: any): boolean
	return app:tree("#files-tree-beside"):match("[^\n]+"):find(" hidden", 1, true) == nil
end

local function toggles(app: any)
	for i = 1, 4 do
		local was = tree_shows(app)
		app:click('role:button "Toggle File Tree"')
		app:frames(60)
		expect(`press {i}: {tree_shows(app)}`).to_be(`press {i}: {not was}`)
	end
end

test("with a file open, the sidebar button shows and hides the tree, in full view and in a split", function()
	local app = open()
	toggles(app)
	app:click("#titlebar-split")
	app:frames(60)
	toggles(app)
	expect(app:error()).to_be_nil()
end)

test("the sidebar button is the topmost thing where it stands, whether the tree is out or not", function()
	local app = open()
	app:click('role:button "Toggle File Tree"')
	app:frames(60)
	local pane = app:tree("#files-pane")
	local button, viewer = pane:find('button "Toggle File Tree"', 1, true), pane:find("#file-viewer-head", 1, true)
	expect(button ~= nil and viewer ~= nil and button > viewer).to_be(true)
end)

test("with the tree away, a click on a folder above the file brings it back", function()
	local app = open()
	if tree_shows(app) then
		app:click('role:button "Toggle File Tree"')
		app:frames(60)
	end
	expect(tree_shows(app)).to_be(false)
	app:click('role:button "Show Atlas in the tree"')
	app:frames(60)
	expect(tree_shows(app)).to_be(true)
end)
