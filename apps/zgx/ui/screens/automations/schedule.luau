-- Cron fields describe wall time in the schedule's zone. The service owns
-- timezone and DST resolution and supplies the actual nextRunAt instant.
local M = {}

export type Pattern = { frequency: string, hour: string, minute: string, weekday: string, day: string, custom: string }

function M.pattern(cron: string): Pattern
	local p = { frequency = "custom", hour = "09", minute = "00", weekday = "1", day = "1", custom = cron }
	local m, h, d, w = string.match(cron, "^(%d+) ([%d*]+) ([%d*]+) %* ([%d*]+)$")
	local minute, hour, day, weekday = tonumber(m), tonumber(h), tonumber(d), tonumber(w)
	if not minute or minute >= 60 then
		return p
	end
	if h == "*" and d == "*" and w == "*" then
		p.frequency = "hourly"
	elseif hour and hour < 24 then
		if d == "*" and w == "*" then
			p.frequency = "daily"
		elseif d == "*" and weekday and weekday <= 7 then
			p.frequency, p.weekday = "weekly", tostring(weekday % 7)
		elseif w == "*" and day and day >= 1 and day <= 31 then
			p.frequency, p.day = "monthly", tostring(day)
		end
		p.hour = string.format("%02d", hour)
	end
	p.minute = string.format("%02d", minute)
	return p
end

function M.cron(p: Pattern): string
	if p.frequency == "custom" then
		return p.custom:match("^%s*(.-)%s*$") or ""
	end
	local hour = if p.frequency == "hourly" then "*" else tostring(tonumber(p.hour))
	local day = if p.frequency == "monthly" then p.day else "*"
	local weekday = if p.frequency == "weekly" then p.weekday else "*"
	return `{tonumber(p.minute)} {hour} {day} * {weekday}`
end

type Matches = { [number]: boolean }

local function field(text: string, low: number, high: number, names: { string }?): Matches?
	if names then
		text = text:gsub("%w+", function(token: string): string
			local index = table.find(names, token)
			return if index then tostring(low + index - 1) else token
		end)
	end
	local found: Matches = {}
	for _, term in string.split(text, ",") do
		local base, step = term:match("^([^/]+)/(%d+)$")
		local stride = tonumber(step) or 1
		if stride < 1 or stride > 9007199254740991 then
			return nil
		end
		base = base or term
		local first, last = low, high
		if base:match("^%d+$") then
			first = tonumber(base) :: number
			last = if step then high else first
		elseif base ~= "*" then
			local a, b = base:match("^(%d+)%-(%d+)$")
			if not a then
				return nil
			end
			first, last = tonumber(a) :: number, tonumber(b) :: number
		end
		if first < low or last > high or first > last then
			return nil
		end
		for n = first, last, stride do
			found[n] = true
		end
	end
	return found
end

local MONTHS = string.split("JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC", " ")
local DAYS = string.split("SUN MON TUE WED THU FRI SAT", " ")
local DAY = 86400

-- Sample the next calendar days starting at midnight on the given date.
-- Use UTC arithmetic so the desktop's own zone cannot shift the examples.
function M.examples(cron: string, start: number): { string }?
	local parts = {}
	for part in cron:upper():gmatch("%S+") do
		table.insert(parts, part)
	end
	if #parts ~= 5 then
		return nil
	end
	local minutes = field(parts[1], 0, 59)
	local hours = field(parts[2], 0, 23)
	local days = field(parts[3], 1, 31)
	local months = field(parts[4], 1, 12, MONTHS)
	local weekdays = field(parts[5], 0, 7, DAYS)
	if not minutes or not hours or not days or not months or not weekdays then
		return nil
	end
	local restricted = parts[3]:sub(1, 1) ~= "*" and parts[5]:sub(1, 1) ~= "*"
	local result = {}
	for offset = 0, 366 * 8 do
		local d = os.date("!*t", start + offset * DAY) :: any
		local weekday = weekdays[d.wday - 1] or (d.wday == 1 and weekdays[7])
		local day = days[d.day]
		if months[d.month] and (if restricted then day or weekday else day and weekday) then
			for h = 0, 23 do
				if hours[h] then
					for m = 0, 59 do
						if minutes[m] then
							table.insert(result, string.format("%04d-%02d-%02d %02d:%02d", d.year, d.month, d.day, h, m))
							if #result == 3 then
								return result
							end
						end
					end
				end
			end
		end
	end
	return result
end

return M
