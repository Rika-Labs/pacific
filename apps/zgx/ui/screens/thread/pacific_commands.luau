-- Pacific's own `/` commands, beside the agent's (crates/ui/src/composer.rs `WorkspaceCommand`, run by shell.rs): each does something in the window rather than goin

local locale = require("@ds/locale")

local M = {}

export type Command = { name: string, detail: string, thread: boolean }

M.CATALOG = {
	{ name = "model", detail = "Pacific: choose agent, model, and reasoning", thread = false },
	{ name = "new", detail = "Pacific: start a new conversation", thread = false },
	{ name = "resume", detail = "Pacific: search and open conversations", thread = false },
	{ name = "settings", detail = "Pacific: open settings", thread = false },
	{ name = "files", detail = "Pacific: open project files", thread = true },
	{ name = "terminal", detail = "Pacific: open a terminal", thread = true },
	{ name = "rename", detail = "Pacific: rename this conversation", thread = true },
	{ name = "stop", detail = "Pacific: stop the active run", thread = true },
} :: { Command }

function M.rows(taken: { [string]: boolean }, in_thread: boolean): { any }
	local out = {}
	for _, c in M.CATALOG do
		if c.thread and not in_thread then
			continue
		end
		local name = c.name
		while taken[name] do
			name = `pacific:{name}`
		end
		table.insert(out, {
			value = name,
			label = `/{name}`,
			detail = locale.s(`thread.pacific_commands.{c.name}`),
			icon = "command",
			consume = true,
			pacific = c.name,
		})
	end
	return out
end

function M.of_text(text: string, rows: { any }): string?
	local token = string.match(text, "^/([%w%./_:%-]+)%s*$")
	if not token then
		return nil
	end
	for _, r in rows do
		if r.pacific and r.value == token then
			return r.pacific
		end
	end
	return nil
end

function M.run(name: string, session: string?)
	local req: any = require
	if name == "model" then
		req("@app/screens/thread/shared").open_model_picker()
	elseif name == "new" then
		req("@app/screens/shell/route").new_thread()
	elseif name == "resume" then
		req("@app/screens/shell/view").palette:set(true)
	elseif name == "settings" then
		req("@app/screens/shell/route").settings()
	elseif name == "files" then
		req("@app/screens/panel").show_files()
	elseif name == "terminal" then
		req("@app/screens/panel").show_terminal()
	elseif name == "rename" and session then
		req("@app/screens/shell/sidebar").rename(session)
	elseif name == "stop" and session then
		req("@app/screens/thread/store").interrupt(session)
	end
end

return M
