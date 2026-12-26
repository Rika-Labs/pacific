local BOX = 'role:textbox "Message"'

local function settle(app: any)
	app:frames(30)
end

local function thread(): any
	local app = mount("thread_fixture.luau")
	app:resize(1000, 800)
	app:command("go_s2")
	settle(app)
	return app
end

local function key_label(tree: string, mac: string, other: string): string
	return if tree:find(`img "{mac}"`, 1, true) then mac else other
end

local function rows(app: any): { string }
	local out = {}
	local inside = false
	for line in app:tree("#mention-launcher"):gmatch("[^\n]+") do
		if line:find('listbox "Results"', 1, true) then
			inside = true
		elseif inside and (line:find('img "Up Arrow"', 1, true) or line:find('img "Up"', 1, true)) then
			break
		elseif inside then
			local option = line:match('option "([^"]+)"')
			local heading = line:match('^%s*@%d+ text "(%u%a+)" %d+,%d+ %d+x16$')
			if option then
				table.insert(out, option)
			elseif heading then
				table.insert(out, `# {heading}`)
			end
		end
	end
	return out
end

local function count(app: any): string
	return app:tree("#mention-launcher"):match('text "(%d+ results?)"') or ""
end

test("`@` opens the launcher: what's typed and how many match, the scopes, the sections in order, the keys", function()
	local app = thread()
	app:command("drop_pictures")
	settle(app)
	app:type(BOX, "@")
	settle(app)
	local tree = app:tree("#mention-launcher")
	for _, tab in { "All", "Files", "Threads", "Attachments" } do
		expect(tree).to_contain(`tab "{tab}"`)
	end
	local shown = rows(app)
	local files, threads, attached = table.find(shown, "# Files"), table.find(shown, "# Threads"), table.find(shown, "# Attachments")
	expect(files ~= nil and threads ~= nil and attached ~= nil).to_be(true)
	expect((files :: number) < (threads :: number) and (threads :: number) < (attached :: number)).to_be(true)
	expect(shown).to_contain("zgx.png")
	expect(count(app)).never.to_be("")
	for _, key in { "Navigate", "Insert", "Switch tab" } do
		expect(tree).to_contain(`text "{key}"`)
	end
end)

test("Tab and Shift+Tab go through the scopes, each listing its own kind; the arrows move the light within it", function()
	local app = thread()
	app:command("drop_pictures")
	settle(app)
	app:type(BOX, "@")
	settle(app)
	app:key("Tab")
	settle(app)
	local files = rows(app)
	expect(files).to_contain("thread.rs")
	expect(files).never.to_contain("Long thread")
	expect(files).never.to_contain("# Files")
	app:key("Tab")
	settle(app)
	local threads = rows(app)
	expect(threads).to_contain("Long thread")
	expect(threads).never.to_contain("thread.rs")
	app:key("Tab")
	settle(app)
	local attached = rows(app)
	expect(attached).to_contain("zgx.png")
	expect(attached).never.to_contain("Long thread")
	app:key("Tab")
	settle(app)
	expect(rows(app)).to_contain("# Threads")
	app:key("shift+Tab")
	settle(app)
	expect(rows(app)).never.to_contain("Long thread")
	expect(rows(app)).to_contain("zgx.png")
	app:key("ArrowDown")
	app:key("Enter")
	settle(app)
	expect(app:text(BOX)).to_contain("photo.heic")
end)

test("an `@` before what's written, the caret back past it, lists the other threads too; a draft with none lists them once one is typed", function()
	local app = thread()
	app:fill(BOX, "@ please look")
	settle(app)
	app:key("cmd+ArrowUp")
	app:key("ArrowRight")
	settle(app)
	expect(rows(app)).to_contain("# Threads")
	expect(rows(app)).to_contain("Long thread")
	app:fill(BOX, "")
	settle(app)
	app:type(BOX, "see @")
	settle(app)
	expect(rows(app)).to_contain("Long thread")
end)

test("what's typed narrows every section at once", function()
	local app = thread()
	app:command("drop_pictures")
	settle(app)
	app:type(BOX, "@long")
	settle(app)
	local shown = rows(app)
	expect(shown).to_contain("Long thread")
	expect(shown).to_contain("Long messages")
	expect(shown).never.to_contain("thread.rs")
	expect(shown).never.to_contain("zgx.png")
	expect(shown).never.to_contain("# Files")
	expect(count(app)).to_be(`{#shown - 1} results`)
end)

test("each scope says when it has nothing, and when nothing matches", function()
	local app = thread()
	app:type(BOX, "@")
	settle(app)
	for _ = 1, 3 do
		app:key("Tab")
	end
	settle(app)
	expect(app:tree("#mention-launcher")).to_contain("Nothing attached to this message")
	app:type(BOX, "zzzz")
	settle(app)
	expect(app:tree("#mention-launcher")).to_contain("No attachments match “zzzz”")
	app:key("shift+Tab")
	settle(app)
	expect(app:tree("#mention-launcher")).to_contain("No threads match “zzzz”")
end)

test("a file picked goes as its mention, a thread as Pacific's thread link", function()
	local app = thread()
	app:type(BOX, "@thread.r")
	settle(app)
	app:key("Enter")
	settle(app)
	app:type(BOX, "and @long-t")
	settle(app)
	app:key("Enter")
	settle(app)
	expect(app:text(BOX)).to_contain("Long thread")
	app:key("Enter")
	settle(app)
	expect(app:wait('~"and"', { timeout_ms = 2000 })).to_be(true)
	local calls = app:state("calls")
	expect(calls).to_contain("pacific-file:")
	expect(calls).to_contain("[Long thread](pacific-chat:s1)")
end)

test("what's attached, picked, goes as its mention by name; removing it deletes its inline chip", function()
	local app = thread()
	app:command("drop_pictures")
	app:command("attach_passage")
	settle(app)
	app:type(BOX, "look at @zgx")
	settle(app)
	app:key("Enter")
	settle(app)
	expect(app:text(BOX)).to_contain("zgx.png")
	app:key("Enter")
	settle(app)
	expect(app:wait('~"look at"', { timeout_ms = 2000 })).to_be(true)
	expect(app:state("calls")).to_contain("look at [zgx.png](pacific-attachment:3)")
	app:command("drop_pictures")
	settle(app)
	app:type(BOX, "then @photo")
	settle(app)
	app:key("Enter")
	settle(app)
	app:hover('role:button "photo.heic"')
	app:frames(10)
	app:click('role:button "Remove photo.heic"')
	settle(app)
	app:type(BOX, "")
	app:key("End")
	app:key("Enter")
	settle(app)
	expect(app:wait('~"then"', { timeout_ms = 2000 })).to_be(true)
	local calls = app:state("calls")
	local second = string.match(calls, "send:s2:then.*$") or ""
	expect(second).to_contain("send:s2:then")
	expect(second).never.to_contain("photo.heic")
	expect(second).never.to_contain("](pacific-attachment:2)")
end)

local function said(app: any, id: string): string
	return app:tree(`#{id}`):match('text "([^"]*Look at[^"]*)"') or app:tree(`#{id}`)
end

test("an older prompt's \"(attachment: <name>)\" for what it carries is that one's chip; for what it doesn't, or other words, words", function()
	local app = thread()
	app:command("attachment_turn")
	settle(app)
	local words = said(app, "au1")
	expect(words).to_be("Look at zgx.png not (attachment: gone.png)")
	expect(said(app, "au2")).to_be("Also Look at (attachment: zgx.png) here")
end)

test("round trip: an attachment picked in the draft goes as its mention, and the sent bubble draws it as its chip", function()
	local app = thread()
	app:command("drop_pictures")
	settle(app)
	app:type(BOX, "Look at @zgx")
	settle(app)
	app:key("Enter")
	settle(app)
	app:key("Enter")
	settle(app)
	expect(app:wait('~"Look at"', { timeout_ms = 2000 })).to_be(true)
	expect(app:state("calls")).to_contain("Look at [zgx.png](pacific-attachment:3)")
	local tree = app:tree("#transcript")
	expect(tree).to_contain("Look at zgx.png")
	expect(tree).never.to_contain("pacific-attachment")
end)

local function open_now(app: any): boolean
	for line in app:tree():gmatch("[^\n]+") do
		if line:find("#mention-popover", 1, true) then
			return not line:find(" hidden", 1, true)
		end
	end
	return false
end
local function field_has_keys(app: any): boolean
	for line in app:tree():gmatch("[^\n]+") do
		if line:find(" focused", 1, true) then
			return line:find('textbox "Message"', 1, true) ~= nil
		end
	end
	return false
end

test("a tab clicked switches to it and the launcher stays, the draft keeping the keys", function()
	local app = thread()
	app:command("drop_pictures")
	settle(app)
	app:type(BOX, "look @")
	settle(app)
	local wants = { Files = "thread.rs", Threads = "Long thread", Attachments = "zgx.png", All = "# Threads" }
	for _, tab in { "Files", "Threads", "Attachments", "All" } do
		app:click(`role:tab "{tab}"`)
		settle(app)
		expect(`{tab}: {open_now(app)}`).to_be(`{tab}: true`)
		expect(rows(app)).to_contain(wants[tab])
		expect(field_has_keys(app)).to_be(true)
		expect(app:text(BOX)).to_be("look @")
	end
	app:key("Tab")
	app:frames(5)
	app:type(BOX, "")
	settle(app)
	expect(open_now(app)).to_be(true)
end)

test("a click on the launcher's blank room keeps it; a click on a row inserts it", function()
	local app = thread()
	app:type(BOX, "@")
	settle(app)
	for _, target in { '#mention-launcher >> "Navigate"', '#mention-launcher >> ~"results"', '#mention-launcher >> "Insert"' } do
		app:click(target)
		settle(app)
		expect(`{target}: {open_now(app)}`).to_be(`{target}: true`)
		expect(field_has_keys(app)).to_be(true)
	end
	app:click('role:option "Long thread"')
	settle(app)
	expect(app:text(BOX)).to_contain("Long thread")
	expect(field_has_keys(app)).to_be(true)
end)

local function place_ends(app: any): { [string]: number }
	local out: { [string]: number } = {}
	local row: string? = nil
	for line in app:tree("#mention-launcher"):gmatch("[^\n]+") do
		local option = line:match('option "([^"]+)"')
		if option then
			row = option
		else
			local x, w = line:match('^%s*@%d+ text "[^"]*" (%-?%d+),%-?%d+ (%d+)x%d+$')
			if row and x and tonumber(w) and (tonumber(w) :: number) > 12 and (tonumber(x) :: number) > 440 then
				out[row] = math.max(out[row] or 0, (tonumber(x) :: number) + (tonumber(w) :: number))
			end
		end
	end
	return out
end

test("every row is one line, what's at its end ending at the same place on each, and lighting a row moves nothing", function()
	local app = thread()
	app:type(BOX, "@")
	settle(app)
	local before = place_ends(app)
	local edge: number? = nil
	for name, ends in before do
		edge = edge or ends
		-- The accessibility tree rounds x and width independently.
		expect(math.abs(ends - edge) <= 1).to_be(true)
	end
	expect(edge ~= nil).to_be(true)
	app:key("ArrowDown")
	app:key("ArrowDown")
	settle(app)
	local after = place_ends(app)
	for name, ends in before do
		expect(`{name}: {after[name]}`).to_be(`{name}: {ends}`)
	end
	local tree = app:tree("#mention-launcher")
	local key = tree:match(`img "{key_label(tree, "↵", "Enter")}" (%-?%d+,%-?%d+ %d+x%d+)`)
	local x, w = (key or ""):match("^(%-?%d+),%-?%d+ (%d+)x")
	expect(math.abs((tonumber(x) or 0) + (tonumber(w) or 0) - (edge :: number)) <= 1).to_be(true)
end)
