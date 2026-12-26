-- A thread as the host keeps it (src/thread.rs): the session open in this window, its transcript and what streams into it, the models to choose from, and what can be

local Transcript = require("@ds/transcript")
local ds = require("@ds")
local shared = require("@app/screens/thread/shared")
local prefs = require("@app/screens/settings/prefs")
local route = require("@app/screens/shell/route")

local M = {}

export type Message = Transcript.Message
export type Draft = Transcript.Draft
export type Ask = {
	request: string,
	kind: "approval" | "question",
	approval: any?,
	question: any?,
}
export type Session = {
	id: string,
	state: string,
	title: string?,
	project: string?,
	device: string?,
	cwd: string?,
	harness: string?,
	agent: string?,
	model: string?,
	model_label: string?,
	effort: string?,
	fast: boolean?,
	options: { [string]: string }?,
	access: string?,
	plan: boolean?,
	running: boolean?,
	context: number?,
	context_tokens: number?,
	context_window: number?,
	ask: Ask?,
	queue: { any }?,
	todos: { any }?,
	tasks: { any }?,
	notice: any?,
}
export type Catalog = { state: string, harnesses: { ds.Harness }, models: { ds.Model } }
export type Request = {
	session: string?,
	text: string,
	attachments: { { kind: string, path: string, name: string } }?,
	appshots: { any }?,
	project: string?,
	device: string?,
	checkout: string?,
	branch: string?,
	harness: string?,
	model: string?,
	effort: string?,
	fast: boolean?,
	options: { [string]: string }?,
	access: string?,
	plan: boolean?,
	fresh: boolean?,
	cwd: string?,
	worktree: boolean?,
	message_id: string?,
}

M.session = ui.shared("thread.session", nil :: Session?)
M.messages = ui.shared("thread.messages", {} :: { Message })
M.draft = ui.shared("thread.draft", { id = "", text = "" } :: Draft)
M.catalog = ui.shared("thread.catalog", { state = "looking", harnesses = {}, models = {} } :: Catalog)

function M.offers_auto(model: string?): boolean
	if not model then
		return true
	end
	local harness = string.match(model, "^([^/]+)/")
	for _, h in (M.catalog:get() :: any).harnesses do
		if h.id == harness then
			return h.auto == true
		end
	end
	return true
end
local function quietly(p: any)
	p:after(function() end, function() end)
end

local watching = ui.shared("thread.watching", "")
function M.open(id: string?)
	local key = id or ""
	if watching:peek() == key then
		return
	end
	watching:set(key)
	ui.invoke("thread.open", id)
end
route.opening = function(id: string)
	M.open(id)
end

function M.creating(req: Request)
	ui.invoke("thread.creating", req)
end
function M.created(id: string)
	ui.invoke("thread.created", id)
end
function M.create_failed(id: string)
	ui.invoke("thread.create_failed", id)
end

function M.new_id(): string
	local hex = "0123456789abcdef"
	local out = {}
	for i = 1, 32 do
		local n = math.random(1, 16)
		if i == 13 then
			n = 5
		elseif i == 17 then
			n = 9 + (n % 4)
		end
		table.insert(out, string.sub(hex, n, n))
	end
	local s = table.concat(out)
	return `{string.sub(s, 1, 8)}-{string.sub(s, 9, 12)}-{string.sub(s, 13, 16)}-{string.sub(s, 17, 20)}-{string.sub(s, 21, 32)}`
end

function M.send(req: Request): any
	return ui.call("thread.send", req)
end

function M.warm(id: string, req: Request, typed: boolean): any
	local p = ui.call("thread.warm", { id = id, req = req, typed = typed })
	quietly(p)
	return p
end
function M.unwarm(id: string)
	quietly(ui.call("thread.unwarm", { id = id }))
end
function M.warm_cleared(id: string)
	quietly(ui.call("thread.warm_cleared", { id = id }))
end
function M.warm_taken(id: string)
	ui.invoke("thread.warm_taken", id)
end

export type Ref = { name: string, current: boolean, worktree: string? }

function M.refs(path: string, device: string?): any
	return ui.call("thread.refs", { path = path, device = device })
end

function M.paste_image(): any
	return ui.call("thread.paste_image", nil)
end

function M.remove_held(id: string, item: string, message: string?): any
	return ui.call("thread.remove_held", { id = id, item = item, message = message })
end

function M.retry(id: string, message: string)
	quietly(ui.call("thread.retry", { id = id, message = message }))
end

function M.interrupt(id: string)
	quietly(ui.call("thread.interrupt", id))
end

function M.approve(id: string, request: string, scope: string)
	quietly(ui.call("thread.respond", { id = id, request = request, decision = scope }))
end

function M.deny(id: string, request: string)
	quietly(ui.call("thread.respond", { id = id, request = request, decision = "deny" }))
end

function M.question_back(id: string, request: string): any
	return ui.call("thread.question_back", { id = id, request = request })
end

function M.answer(id: string, request: string, answer: { values: { string }, text: string })
	quietly(ui.call("thread.respond", {
		id = id,
		request = request,
		decision = "answer",
		values = answer.values,
		text = answer.text,
	}))
end

function M.configure(id: string, patch: { [string]: any })
	local args = table.clone(patch)
	args.id = id
	quietly(ui.call("thread.configure", args))
end

function M.queue_edit(id: string, item: string): any
	return ui.call("thread.queue_edit", { id = id, item = item })
end

function M.queue_finish(id: string, item: string, action: string, text: string?, attachments: { any }?): any
	return ui.call("thread.queue_finish", { id = id, item = item, action = action, text = text, attachments = attachments })
end

function M.queue(id: string, op: { [string]: any }, failed: (() -> ())?)
	local args = table.clone(op)
	args.id = id
	local call = ui.call("thread.queue", args)
	if failed then
		call:after(function() end, failed)
	else
		quietly(call)
	end
end

function M.insert(text: string, inline: boolean?)
	local now = shared.text:peek()
	local sep = if now == "" or inline or string.sub(now, -1) == "\n" then "" else "\n"
	shared.text:set(now .. sep .. text)
	shared.focus:add(1)
end

function M.load_catalog()
	ui.invoke("thread.catalog")
end

function M.respond_child(thread: string, request: string, decision: string, option: string?): any
	return ui.call("thread.respond_child", { thread = thread, request = request, decision = decision, option = option })
end

function M.stop_task(session: string, task: string): any
	return ui.call("thread.stop_task", { session = session, task = task })
end

function M.catalog_on(device: string?)
	ui.invoke("thread.catalog_on", { device = device })
end

function M.escape_thread(id: string, running: boolean): boolean
	if shared.let_go() then
		return true
	end
	if not prefs.escape_stops:peek() or not running then
		return false
	end
	M.interrupt(id)
	return true
end

function M.escape(): boolean
	if shared.let_go() then
		return true
	end
	if not prefs.escape_stops:peek() then
		return false
	end
	local now = route.current:peek()
	local s = M.session:peek()
	if now.name ~= "session" or not s or s.id ~= route.conversation:peek() or not s.running then
		return false
	end
	M.interrupt(s.id)
	return true
end

return M
