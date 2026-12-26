local Avatar = require("@self/avatar")
local FadeText = require("@self/fade_text")
local Icon = require("@self/icon")
local Menu = require("@self/menu")
local Surface = require("@self/surface")
local locale = require("@self/locale")

export type Props = {
	name: () -> string,
	display_name: (() -> string?)?,
	workspace: (() -> string?)?,
	id: (() -> string?)?,
	avatar: (() -> string?)?,
	on_user: (() -> ())?,
	on_settings: (() -> ())?,
	extra: ((close: () -> ()) -> Node)?,
}

return function(props: Props): Node
	local open = ui.use_state(false)
	local function close()
		open:set(false)
	end
	local function workspace(): string
		return (props.workspace and props.workspace()) or ""
	end
	local function show_menu()
		open:set(not open:peek())
	end
	local trigger = Surface {
		depth = "flat",
		selected = open,
		on_click = if props.on_settings or props.extra then show_menu else props.on_user,
		label = props.name,
		w_full = true,
		h = 32,
		border = 0,
		px = "$space.1",
		gap = "$space.2",
		items = "center",
		direction = "row",
		ui.div {
			class = "account-avatar",
			shrink = 0,
			w = 24,
			h = 24,
			ui.presence(function(): string
				return (if props.id then props.id() else nil) or props.name()
			end, function(seed: string): Node
				return Avatar { seed = seed, size = 24, label = props.name(), src = props.avatar }
			end),
		},
		ui.column {
			grow = 1,
			min_w = 0,
			FadeText {
				function(): string
					return (props.display_name and props.display_name()) or props.name()
				end,
				text_size = "$font.size.md",
				line_height = "$font.line.sm",
				weight = "$font.weight.medium",
				color = "$text.primary",
			},
			ui.show(function(): boolean
				return workspace() ~= ""
			end, FadeText { workspace, text_size = "$font.size.xs", line_height = "$font.line.xs", color = "$text.secondary" }),
		},
		if props.on_settings or props.extra then ui.div {
			color = "$text.tertiary",
			Icon { name = "alt-arrow-up", size = 14 },
		} else nil,
	}
	local menu = ui.popover(Menu.panel {
		open = open,
		label = locale.t("ds.account_row.menu"),
		placement = { side = "top", align = "start", offset = 4 },
		w = 224,
		anchor = trigger,
		build = function(): Node
			local function action(icon: Icon.Name, key: string, run: () -> (), shortcut: string?): Node
				return Menu.Row {
					role = "menuitem",
					icon = icon,
					label = locale.s(key),
					shortcut = shortcut,
					on_click = function()
						close()
						run()
					end,
				}
			end
			return ui.column {
				w_full = true,
				focus_group = "vertical",
				Menu.Group {
					if props.on_user then action("user-rounded", "ds.account_row.profile", props.on_user) else nil,
					if props.on_settings then action("settings", "ds.account_row.settings", props.on_settings, "cmd+,") else nil,
				},
				if props.extra then props.extra(close) else nil,
			}
		end,
	})
	return ui.column {
		w_full = true,
		shrink = 0,
		gap = "$space.2",
		ui.div { h = 0.5, w_full = true, bg = "$border.subtle", aria_hidden = true },
		menu,
	}
end
