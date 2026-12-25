local ds = require("@ds")
ds.setup()
local route = require("@app/screens/shell/route")
route.open_session("unresolved")

local Panel = require("@app/screens/panel")
ui.command { id = "test.new_thread", title = "New Thread", run = function()
	route.new_thread("none")
end }

return Panel.Panel { key = require("@app/screens/shell/view").own, project = route.project, session = route.session, w_full = true, h_full = true }
