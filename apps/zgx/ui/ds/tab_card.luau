-- A card with a tab attached to its top edge: one outline around both, the tab's feet curving into the card. What it holds lies over it.

export type Mark = { x: number, w: number }
export type Props = {
	tab: () -> Mark?,
	rise: () -> number,
	bg: (() -> string)?,
	edge: (() -> string)?,
	[any]: any,
}

local FOOT = 8
local EDGE = 1

local function corner(): number
	return (ui.theme.get("pacific.tabs.corner") :: number?) or 10
end
local function radius(): number
	return (ui.theme.get("pacific.inset.radius") :: number?) or 12
end

local function outline(w: number, h: number, rise: number, r: number, tab: Mark?, inset: number): any
	local p = ui.path()
	local left, right, top = inset, w - inset, rise + inset
	local bend = math.max(r - inset, 0)
	p:move(left, h)
	if tab then
		local x1, x2 = math.max(tab.x + inset, left), math.min(tab.x + tab.w - inset, right)
		local tr, up = math.max(corner() - inset, 0), inset
		local before, after = x1 - left, right - x2
		if before <= 1 then
			x1 = left
			p:line(left, up + tr)
		else
			local cr = math.min(bend, before / 2)
			local foot = math.min(FOOT, before - cr)
			p:line(left, top + cr)
			p:arc(left + cr, top + cr, cr, 180, 90)
			p:line(x1 - foot, top)
			p:arc(x1 - foot, top - foot, foot, 90, -90)
			p:line(x1, up + tr)
		end
		p:arc(x1 + tr, up + tr, tr, 180, 90)
		p:line(x2 - tr, up)
		p:arc(x2 - tr, up + tr, tr, 270, 90)
		if after <= 1 then
			p:line(right, h)
		else
			local cr = math.min(bend, after / 2)
			local foot = math.min(FOOT, after - cr)
			p:line(x2, top - foot)
			p:arc(x2 + foot, top - foot, foot, 180, -90)
			p:line(right - cr, top)
			p:arc(right - cr, top + cr, cr, 270, 90)
			p:line(right, h)
		end
	else
		p:line(left, top + bend)
		p:arc(left + bend, top + bend, bend, 180, 90)
		p:line(right - bend, top)
		p:arc(right - bend, top + bend, bend, 270, 90)
		p:line(right, h)
	end
	return p
end

local function edge_visible(color: string): boolean
	local resolved: any = color
	if string.sub(color, 1, 1) == "$" then
		resolved = ui.theme.get(string.sub(color, 2))
	end
	if resolved == nil then
		return false
	end
	if type(resolved) == "table" then
		local a = resolved[4]
		return type(a) ~= "number" or a > 0
	end
	local s = tostring(resolved)
	if #s == 9 and string.sub(s, 1, 1) == "#" and string.sub(s, 8, 9) == "00" then
		return false
	end
	return s ~= "transparent" and s ~= ""
end

return ui.component(function(props: Props): Node
	local rise = props.rise
	local r = radius()
	local function band(): number
		return rise() + r
	end
	local function bg(): string
		return if props.bg then props.bg() else "$pacific.inset.bg"
	end
	local function edge(): string
		return if props.edge then props.edge() else "$pacific.inset.edge"
	end
	local box: { [any]: any } = {}
	for k, v in props do
		if k ~= "tab" and k ~= "rise" and k ~= "bg" and k ~= "edge" and k ~= "children" then
			box[k] = v
		end
	end
	box.absolute = true
	box.pointer_events = "none"
	box[#box + 1] = ui.canvas {
		absolute = true,
		left = 0,
		right = 0,
		top = function(): number
			return ui.raw(-rise(), "the tab's rise over the card")
		end,
		h = band,
		draw = function(c: any, w: number, h: number)
			if w < 2 * r then
				return
			end
			local tab = props.tab()
			c:fill(outline(w, h, rise(), r, tab, 0), bg())
			local stroke = edge()
			if edge_visible(stroke) then
				c:stroke(outline(w, h, rise(), r, tab, EDGE / 2), stroke, EDGE)
			end
		end,
	}
	box[#box + 1] = ui.div {
		absolute = true,
		left = 0,
		right = 0,
		top = ui.raw(r, "under its corners"),
		bottom = 0,
		overflow = "hidden",
		ui.div {
			absolute = true,
			left = 0,
			right = 0,
			top = ui.raw(-r, "its own top edge, drawn with the tab instead"),
			bottom = 0,
			rounded = "$pacific.inset.radius",
			bg = bg,
			border = EDGE,
			border_color = edge,
		},
	}
	return ui.div(box)
end)
