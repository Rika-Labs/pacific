local M = {}

export type Metrics = { radius: number, inset: number, pad: number, control: number, gap: number, group: number, bar_gap: number, blur: number }

local function n(token: string, fallback: number): number
	return (ui.theme.get(token) :: number?) or fallback
end

function M.metrics(): Metrics
	return {
		radius = n("pacific.island.radius", 12),
		inset = n("pacific.island.inset", 6),
		pad = n("pacific.island.pad", 4),
		control = n("pacific.island.control", 24),
		gap = n("pacific.island.gap", 2),
		group = n("pacific.island.group", 8),
		bar_gap = n("pacific.island.bar_gap", 5),
		blur = n("pacific.island.blur", 20),
	}
end

function M.thickness(): number
	local m = M.metrics()
	return m.control + m.pad * 2
end

function M.glass(props: { [any]: any }): { [any]: any }
	props.rounded = "$pacific.island.radius"
	props.bg = "$pacific.island.tint"
	props.backdrop_blur = "$pacific.island.blur"
	props.shadow = "$pacific.island.shadow"
	return props
end

return M
