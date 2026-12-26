local M = {}

export type Trigger = { type: string, cron: string?, timezone: string? }
export type Automation = {
	id: string, name: string, prompt: string, projectId: string?, spaceId: string?,
	deviceId: string?, harness: string?, model: string?, threadMode: string, threadId: string?,
	enabled: boolean, triggers: { Trigger }, nextRunAt: number?, lastRunAt: number?,
}
export type Run = {
	id: string, automationId: string, status: string, threadId: string?,
	createdAt: number, error: string?, trigger: string?,
}

function M.call(action: string, body: any): any
	return ui.call("automations." .. action, body)
end

function M.has(a: Automation, kind: string): boolean
	for _, trigger in a.triggers do
		if trigger.type == kind then
			return true
		end
	end
	return false
end

return M
