export type Props = {
	value: State<boolean>,
	size: ("sm" | "md")?,
	label: Label?,
	on_change: ((on: boolean) -> ())?,
}

local motion = require("@self/motion")

local SMALL = { w = 28, h = 16, knob = 12, inset = 2 }
local REGULAR = { w = 40, h = 24, knob = 18, inset = 3 }

return function(props: Props): Node
	local value = props.value
	local size = if props.size == "sm" then SMALL else REGULAR
	local function flip()
		value:toggle()
		if props.on_change then
			props.on_change(value:peek())
		end
	end
	return ui.div {
		role = "switch",
		checked = value,
		label = props.label,
		focusable = true,
		cursor = "pointer",
		focus = { outline = 1, outline_offset = 1, outline_color = "$focus.ring" },
		on_click = flip,
		on_key = function(e)
			if e.key == " " or e.key == "Enter" then
				flip()
				return true
			end
			return false
		end,
		w = size.w,
		h = size.h,
		shrink = 0,
		relative = true,
		rounded = "$radius.full",
		bg = ui.tween(value, { from = "$pacific.switch.track", to = "$pacific.switch.on", duration = 180 }),
		ui.div {
			id = "switch-knob",
			absolute = true,
			left = size.inset,
			top = size.inset,
			w = size.knob,
			h = size.knob,
			rounded = "$radius.full",
			bg = "$pacific.switch.knob",
			shadow = "$pacific.switch.knob_lift",
			x = motion.spring(value, { from = 0, to = size.w - size.knob - size.inset * 2, stiffness = 420, damping = 30 }),
		},
	}
end
