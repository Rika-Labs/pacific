-- What a thread's reply draws a link as (ds/markdown `link_chip`), rather than as a link: one of its agent's skills (a link to its SKILL.md, wherever the agent keep

local FileLinks = require("@app/screens/thread/file_links")
local Invocations = require("@app/screens/thread/invocations")

return function(session: () -> any?): (target: string) -> { file: boolean?, skill: string? }?
	return function(target: string): { file: boolean?, skill: string? }?
		local s = session()
		local place: Invocations.Target? = if s and s.id then { thread = s.id, device = s.device } else nil
		local skill = Invocations.skill_of(target, if s then s.harness else nil, place)
		if skill then
			return { skill = skill }
		end
		if FileLinks.chip(target, if s then s.cwd else nil) then
			return { file = true }
		end
		return nil
	end
end
