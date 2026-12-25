-- The thread page: a new thread (`Home`), a session (`Session(id)`) and the window's one composer (`Composer`), which travels between them.

local function part(path: string, what: string): any
	local ok, loaded = pcall(function()
		return (require :: any)(path)
	end)
	if ok and loaded ~= nil then
		return loaded
	end
	print(`pacific-zgx: {path} didn't load: {loaded}`)
	return function(): Node
		return ui.column {
			w_full = true,
			h_full = true,
			items = "center",
			justify = "center",
			ui.text { ui.t("thread.init.couldnt_show", { what = function(): string
				return ui.t(what):get()
			end }), literal = true, color = "$text.tertiary", text_size = "$font.size.sm" },
		}
	end
end

return {
	Home = part("@app/screens/thread/home", "thread.init.home"),
	Session = part("@app/screens/thread/session", "thread.init.session"),
	Composer = part("@app/screens/thread/composer", "thread.init.composer"),
	store = require("@app/screens/thread/store"),
	shared = require("@app/screens/thread/shared"),
	open_model_picker = function(): boolean
		return require("@app/screens/thread/shared").open_model_picker()
	end,
}
