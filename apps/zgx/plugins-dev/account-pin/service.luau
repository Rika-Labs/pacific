local pacific = require("./pacific")("account-pin")

local PROVIDER = "claude-code"

local function fewest(): (string?, string?)
	local accounts = pacific.accounts({ provider = PROVIDER }):await()
	local count: { [string]: number } = {}
	for _, pin in pacific.pins({ provider = PROVIDER }):await() do
		count[pin.account] = (count[pin.account] or 0) + 1
	end
	local best: any = nil
	for _, a in accounts do
		if a.pinnable and not a.signed_out and (best == nil or (count[a.account] or 0) < (count[best.account] or 0)) then
			best = a
		end
	end
	if best == nil then
		return nil, nil
	end
	return best.account, best.email
end

pacific.on("run.preparing", function(e)
	local account, email = fewest()
	if account == nil then
		return nil
	end
	pacific.emit("pinned", { thread = e.thread, to = email or account })
	return { account = account }
end, { provider = PROVIDER })

pacific.on("account.unpinned", function(e)
	if e.reason == "removed" then
		pacific.emit("lost", { account = e.account, thread = e.thread })
	end
end, { provider = PROVIDER })
