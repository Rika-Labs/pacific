local Button = require("@self/button")
local Icon = require("@self/icon")
local FadeText = require("@self/fade_text")
local Tile = require("@self/tile")
local Dropdown = require("@self/dropdown")
local ModelPicker = require("@self/model_picker")
local Switch = require("@self/switch")
local Menu = require("@self/menu")
local IconButton = require("@self/icon_button").IconButton
local status = require("@self/status")
local markdown = require("@self/markdown_edit")
local DropOverlay = require("@self/drop_overlay")
local cargo = require("@self/composer_cargo")
local Lightbox = require("@self/lightbox")
local dock = require("@self/composer_dock")
local ask = require("@self/composer_ask")
local mentions = require("@self/composer_mentions")
local locale = require("@self/locale")
local Tooltip = require("@self/tooltip")
local VoiceWave = require("@self/voice_wave").VoiceWave
local context_usage = require("@self/context_usage")
local TextMetrics = require("@self/composer_metrics")
local Draft = require("@self/draft_text")
local Layout = require("@self/composer_layout")
local ComposerMotion = require("@self/composer_motion")
local EditorMenu = require("@self/editor_menu")
local ComposerAtoms = require("@self/composer_atoms")

type ViewGeometry = {
	height: number, header_height: number,
	text: { left: number, right: number, top: number, height: number },
	controls: Layout.Controls,
}

export type Usage = context_usage.Usage

export type Device = {
	value: string,
	label: string,
	cloud: boolean?,
	you: boolean?,
	offline: boolean?,
	description: string?,
	disabled: boolean?,
}
export type Notice = {
	tone: ("neutral" | "info" | "success" | "warning" | "danger")?,
	text: string,
	spinner: boolean?,
	action: string?,
	dismissable: boolean?,
	quiet: boolean?,
}
export type Answer = { values: { string }, text: string }
export type Fixed = {
	device: string?,
	name: string?,
	worktree: boolean,
	project: string?,
	hue: string?,
	src: string?,
	emoji: string?,
	cloud: boolean?,
	reach: string?,
}
export type Sizes = { rest: number, target: number, presented: number, active: boolean, ready: boolean, settling: boolean, context: number }
export type MoveTarget = { id: string, label: string, cloud: boolean?, stop_active: boolean? }
export type CloudActions = {
	warm_label: (() -> string?)?,
	keep_awake_label: (() -> string)?,
	keep_awake_active: (() -> boolean)?,
	on_keep_awake: (() -> ())?,
	move_targets: (() -> { MoveTarget })?,
	moving_busy: (() -> boolean)?,
	on_move: ((target: string, stop_active: boolean?) -> ())?,
	setup_busy: (() -> boolean)?,
	on_run_setup: (() -> ())?,
	on_view_log: ((hook: string) -> ())?,
}
export type Props = {
	on_sizes: ((sizes: Sizes) -> ())?,
	value: State<string>,
	placeholder: (string | Message)?,
	send_with: (() -> string)?,
	keep: string?,
	expanded: (boolean | () -> boolean)?,
	snap: State<number>?,
	running: State<boolean>?,
	access: State<string?>?,
	access_auto: (() -> boolean)?,
	plan: State<boolean>?,
	model: State<string?>,
	effort: State<string?>,
	fast: State<boolean>?,
	options: State<{ [string]: string }>?,
	harnesses: { ModelPicker.Harness } | State<{ ModelPicker.Harness }> | () -> { ModelPicker.Harness },
	models: { ModelPicker.Model } | State<{ ModelPicker.Model }> | () -> { ModelPicker.Model },
	models_loading: (() -> boolean)?,
	model_label: (() -> string?)?,
	default_model: (() -> string?)?,
	accounts: ((harness: string, model: string, provider: string?) -> { ModelPicker.Account }?)?,
	account_group: ((harness: string, provider: string?) -> ModelPicker.AccountGroup?)?,
	on_account: ((harness: string, id: string) -> ())?,
	on_accounts_open: (() -> ())?,
	context: (number | () -> number)?,
	usage: (() -> Usage?)?,
	device: State<string?>?,
	devices: ({ Device } | State<{ Device }> | () -> { Device })?,
	checkout: State<string?>?,
	branch: State<string?>?,
	branches: ({ Dropdown.Item } | State<{ Dropdown.Item }> | () -> { Dropdown.Item })?,
	branches_empty: ((query: string) -> Dropdown.Empty)?,
	branch_fixed: (() -> Fixed?)?,
	on_reach: ((reach: string) -> ())?,
	reach: State<string?>?,
	reach_default: (() -> string?)?,
	cloud_actions: CloudActions?,
	on_send: ((text: string) -> ())?,
	on_stop: (() -> ())?,
	on_escape: (() -> boolean)?,
	on_attach: (() -> ())?,
	menus_below: (boolean | () -> boolean)?,
	project: State<string?>?,
	projects: ({ Project } | State<{ Project }> | () -> { Project })?,
	on_new_project: (() -> ())?,
	on_setup: (() -> ())?,

	cargo: State<{ cargo.Item }>?,
	on_remove_cargo: ((id: string) -> ())?,
	on_retry_cargo: ((id: string) -> ())?,
	on_open_cargo: ((id: string) -> ())?,
	atoms: State<{ ComposerAtoms.AtomEntry }>?,
	cargo_chip: ((item: cargo.Item) -> ComposerAtoms.ChipSpec?)?,
	on_paste_text: ((text: string) -> boolean)?,
	on_paste_image: (() -> boolean)?,
	on_files: ((files: { any }) -> ())?,
	dropping: State<boolean>?,

	queue: State<{ dock.Queued }>?,
	can_steer: (boolean | () -> boolean)?,
	turn_running: (() -> boolean)?,
	on_queue_send: ((id: string) -> ())?,
	on_queue_edit: ((id: string) -> ())?,
	on_queue_remove: ((id: string) -> ())?,
	on_queue_reorder: ((from: number, to: number) -> ())?,
	on_queue_save: ((id: string) -> ())?,
	on_queue_cancel: ((id: string) -> ())?,
	todos: State<{ dock.Todo }>?,
	on_dismiss_todos: (() -> ())?,
	tasks: State<{ dock.Task }>?,
	on_stop_task: ((id: string) -> ())?,
	on_stop_all: (() -> ())?,
	on_open_task: ((id: string) -> ())?,
	on_answer_task: ((task: string, answer: string) -> ())?,
	tray: State<dock.Tray?>?,
	alerts: State<{ dock.Alert }>?,
	on_alert_action: ((id: string) -> ())?,
	on_dismiss_alert: ((id: string) -> ())?,
	aside: (() -> number?)?,
	on_pill_width: ((w: number?) -> ())?,

	question: State<ask.Question?>?,
	chosen: State<{ [string]: boolean }>?,
	on_pick: ((value: string) -> ())?,
	on_answer: ((answer: Answer) -> ())?,
	on_back: (() -> ())?,
	on_close_question: (() -> ())?,
	approval: State<ask.Approval?>?,
	on_approve: ((scope: "once" | "always") -> ())?,
	on_deny: (() -> ())?,
	can_always: (boolean | () -> boolean)?,

	notice: State<Notice?>?,
	on_notice_action: (() -> ())?,
	on_dismiss_notice: (() -> ())?,
	dictating: State<boolean>?,
	on_dictate: (() -> ())?,
	on_cancel_dictation: (() -> ())?,
	dictation: any?,
	disabled: (boolean | () -> boolean)?,
	mentions: any?,
	narrow: (() -> boolean)?,
	focus: State<number>?,
	toolbar_id: string?,
	drop_overlay: boolean?,
	open_model: State<number>?,
	model_open: State<boolean>?,
	mention_enabled: ((trigger: string) -> boolean)?,
	on_mention: ((item: any, trigger: string, token: string) -> ())?,
	mention_empty: { [string]: string }?,
	draft_key: (() -> any)?,
	mention_sections: { [string]: { { id: string, label: any } } }?,
}

local CHIP_H, CHIP_RADIUS = 28, "$radius.md"

local function head_gap(): number
	local v = ui.theme.get("pacific.composer.chip.below")
	return if type(v) == "number" then v else 12
end
local NARROW = 480
local VOICE_LIMIT, VOICE_WARN = 60, 10

local function read<T>(v: T | () -> T): T
	return if type(v) == "function" then (v :: () -> T)() else v :: T
end

local function worded(t: { [string]: any }, words: { [string]: string }): any
	local out = table.clone(t)
	for field, key in words do
		out[field] = locale.s(key)
	end
	return out
end

local function ACCESS(auto: boolean, chosen: string?): { Dropdown.Item }
	local items = {
		worded({ value = "supervised", icon = "access-supervised" }, {
			label = "ds.composer.access.supervised",
			description = "ds.composer.access.supervised_hint",
		}),
		worded({ value = "edits", icon = "access-edits" }, {
			label = "ds.composer.access.edits",
			description = "ds.composer.access.edits_hint",
		}),
	}
	if auto or chosen == "auto" then
		table.insert(items, worded({ value = "auto", icon = "shield-check", disabled = not auto }, {
			label = if auto then "ds.composer.access.auto" else "ds.composer.access.auto_unavailable",
			description = if auto then "ds.composer.access.auto_hint" else "ds.composer.access.auto_unavailable_hint",
		}))
	end
	table.insert(items, worded({ value = "full", icon = "access-full" }, {
		label = "ds.composer.access.full",
		description = "ds.composer.access.full_hint",
	}))
	return items
end

local function plan_row(plan: State<boolean>): Node
	local row: ContainerProps = {
		on_click = function()
			plan:toggle()
		end,
		Menu.glyph("map-arrow-right"),
		ui.column {
			grow = 1,
			min_w = 0,
			gap = "$pacific.space.hair",
			ui.text {
				locale.t("ds.composer.plan.mode"),
				text_size = "$font.size.md",
				line_height = "$font.line.md",
				weight = "$font.weight.medium",
				color = "$text.primary",
			},
			ui.text {
				locale.t("ds.composer.plan.hint"),
				text_size = "$font.size.sm",
				line_height = "$font.line.sm",
				color = "$text.tertiary",
				wrap = true,
			},
		},
		ui.div { self = "center", Switch { value = plan, label = locale.t("ds.composer.plan.mode") :: any } },
	}
	Menu.look(row, true)
	return ui.row(row)
end

type Choice = Dropdown.Item

local function CHECKOUTS(): { Choice }
	return {
	worded({ value = "local", icon = "folder" }, {
		label = "ds.composer.checkout.local",
		description = "ds.composer.checkout.local_hint",
	}),
	worded({ value = "worktree", icon = "worktree" }, {
		label = "ds.composer.checkout.worktree",
		description = "ds.composer.checkout.worktree_hint",
	}),
	}
end

local function REACHES(): { Choice }
	return {
	worded({ value = "devices", icon = "monitor" }, {
		label = "ds.composer.reach.devices",
		description = "ds.composer.reach.devices_hint",
	}),
	worded({ value = "isolated", icon = "shield-check" }, {
		label = "ds.composer.reach.isolated",
		description = "ds.composer.reach.isolated_hint",
	}),
	}
end

local function menu_row(props: ContainerProps): Node
	local row = table.clone(props)
	Menu.look(row)
	return ui.row(row)
end

local glyph = Menu.glyph

local function list_of(given: any): any
	if type(given) == "function" then
		local call: () -> any = given
		return call()
	elseif type(given) == "userdata" then
		local state: State<any> = given
		return state:get()
	end
	return given or {}
end

local function choice_mark(current: () -> Choice, ink: string?): Node
	return ui.presence(function(): string
		local c = current()
		return if c.hue or c.src or c.emoji then "tile" else "icon"
	end, function(kind: string): Node
		if kind == "tile" then
			return Tile {
				label = function(): string?
					return current().label
				end,
				hue = function(): string?
					return current().hue
				end,
				src = function(): string?
					return current().src
				end,
				emoji = function(): string?
					return current().emoji
				end,
				project = function(): string?
					return (current() :: any).project
				end,
				size = 18,
			}
		end
		return glyph(function(): Icon.Name
			return current().icon or "monitor"
		end, ink)
	end)
end

local function fixed_row(label: Message, current: () -> Choice): Node
	return ui.menu_item(Menu.look {
		label = label,
		disabled = true,
		cursor = "default",
		hover = {},
		active = {},
		choice_mark(current, "$text.disabled"),
		FadeText {
			function()
				return current().label
			end,
			text_size = "$font.size.md",
			color = "$text.disabled",
			grow = 1,
		},
	})
end

local function submenu(
	corridor: Menu.Corridor,
	label: Message,
	value: State<string?>,
	choices: { Choice } | () -> { Choice },
	fallback: number | () -> number,
	search: string?,
	actions: { Dropdown.Action }?,
	unlisted: ({ Choice } | () -> { Choice })?,
	on_choose: ((v: string) -> ())?
): Node
	local current_state = ui.computed(function(): Choice
		local v = value:get()
		local listed = list_of(choices) :: { Choice }
		for _, c in listed do
			if c.value == v then
				return c
			end
		end
		if unlisted then
			for _, c in list_of(unlisted) :: { Choice } do
				if c.value == v then
					return c
				end
			end
		end
		local at: number = if type(fallback) == "function" then fallback() else fallback
		return listed[at] or listed[1] or { value = "", label = "" }
	end)
	local function current(): Choice
		return current_state:get()
	end
	return Dropdown {
		corridor = corridor,
		on_choose = on_choose,
		value = value,
		items = choices,
		actions = actions,
		label = label :: any,
		search = search or false,
		width = 260,
		submenu = true,
		placement = { side = "right", align = "start", offset = 7 },
		trigger = function(menu: Dropdown.Menu): Node
			return ui.menu_item(Menu.look {
				label = label,
				bg = function()
					return if menu.open:get() then "$hover" else "#00000000"
				end,
				on_mount = menu.on_mount,
				on_click = menu.on_click,
				on_hover = menu.on_hover,
				on_pointer_move = menu.on_pointer_move,
				choice_mark(current),
				FadeText {
					function()
						return current().label
					end,
					text_size = "$font.size.md",
					color = "$text.primary",
					grow = 1,
				},
				ui.show(function()
					return current().warn == true
				end, ui.div {
					self = "center",
					shrink = 0,
					color = "$warning",
					Icon { name = "wifi-off", size = 12 },
				}),
				Menu.chevron(),
			})
		end,
	}
end

export type Project = {
	value: string,
	label: string,
	hue: string?,
	src: string?,
	emoji: string?,
	warn: boolean?,
	disabled: boolean?,
	description: string?,
	plain: boolean?,
	tag: string?,
}
local NO_PROJECT = "none"

local function on_cloud(device: State<string?>?, devices: any): boolean
	if not device or not devices then
		return false
	end
	local chosen = device:get()
	for _, d in list_of(devices) :: { Device } do
		if d.value == chosen then
			return d.cloud == true
		end
	end
	return false
end

local function device_choices(devices: any): { Choice }
	local out: { Choice } = {}
	for _, d in list_of(devices) :: { Device } do
		local icon: Icon.Name = if d.cloud then "cloud" else "monitor"
		table.insert(out, {
			value = d.value,
			label = d.label,
			icon = icon,
			tag = if d.you then locale.s("ds.composer.device.you") else nil,
			warn = d.offline,
			description = d.description,
			disabled = d.disabled,
		})
	end
	return out
end

local function project_choices(projects: any): { Choice }
	local out: { Choice } = {}
	for _, p in list_of(projects) :: { Project } do
		local icon: Icon.Name? = if p.hue or p.src or p.emoji then nil else "folder"
		table.insert(out, {
			value = p.value,
			label = p.label,
			hue = p.hue,
			src = p.src,
			emoji = p.emoji,
			icon = icon,
			warn = p.warn,
			disabled = p.disabled,
			description = p.description,
			tag = p.tag,
		})
	end
	return out
end

local function work_in(
	corridor: Menu.Corridor,
	project: State<string?>?,
	projects: ({ Project } | State<{ Project }> | () -> { Project })?,
	on_new_project: (() -> ())?,
	checkout: State<string?>?,
	device: State<string?>?,
	devices: ({ Device } | State<{ Device }> | () -> { Device })?,
	reach: State<string?>?,
	reach_default: (() -> string?)?
): Node
	local rows: { Node } = {
		Menu.Heading { locale.t("ds.composer.work_in") },
	}
	if device and devices then
		local choices_state = ui.computed(function() return device_choices(devices) end)
		local function choices(): { Choice }
			return choices_state:get()
		end
		table.insert(
			rows,
			ui.show(function(): boolean
				return #(list_of(devices) :: { Device }) > 0
			end, submenu(corridor, locale.t("ds.composer.device.label"), device, choices, 1, locale.s("ds.composer.device.search")))
		)
	end
	if project and projects then
		local choices_state = ui.computed(function() return project_choices(projects) end)
		local function choices(): { Choice }
			return choices_state:get()
		end
		local p = project
		table.insert(
			rows,
			submenu(corridor, locale.t("ds.composer.project.label"), project, choices, 1, locale.s("ds.composer.project.search"), {
				worded({
					icon = "close",
					on_click = function()
						p:set(NO_PROJECT)
					end,
					shown = function(): boolean
						return not on_cloud(device, devices)
					end,
				}, { label = "ds.composer.project.none_action" }),
				worded({ icon = "plus", on_click = on_new_project }, { label = "ds.composer.project.new" }),
			}, function(): { Choice }
				return { worded({ value = NO_PROJECT, icon = "folder" }, { label = "ds.composer.project.none" }) }
			end)
		)
	end
	if checkout then
		local function plain(): boolean
			if not project or not projects then
				return false
			end
			local v = project:get()
			for _, pr in list_of(projects) :: { Project } do
				if pr.value == v then
					return pr.plain == true
				end
			end
			return false
		end
		table.insert(
			rows,
			ui.show(function(): boolean
				return (project == nil or project:get() ~= NO_PROJECT) and not plain() and not on_cloud(device, devices)
			end, submenu(corridor, locale.t("ds.composer.checkout.label"), checkout, CHECKOUTS, 2))
		)
	end
	if reach and reach_default then
		table.insert(
			rows,
			ui.show(function(): boolean
				return on_cloud(device, devices) and reach_default() ~= nil
			end, submenu(corridor, locale.t("ds.composer.reach.label"), reach, REACHES, function(): number
				return if reach_default() == "isolated" then 2 else 1
			end))
		)
	end
	return ui.column { w_full = true, gap = "$pacific.list.gap", table.unpack(rows) }
end

local function fixed_work_in(corridor: Menu.Corridor, fixed: () -> Fixed?, on_reach: ((reach: string) -> ())?, cloud_actions: CloudActions?): Node
	local f_state = ui.computed(function(): Fixed
		return fixed() or { worktree = false }
	end)
	local function f(): Fixed
		return f_state:get()
	end
	local rows: { Node } = {
		Menu.Heading { locale.t("ds.composer.work_in") },
		ui.show(function(): boolean
			return f().device ~= nil
		end, fixed_row(locale.t("ds.composer.device.label"), function(): Choice
			local it = f()
			return { value = it.device or "", label = it.device or "", icon = if it.cloud then "cloud" else "monitor" }
		end)),
		fixed_row(locale.t("ds.composer.project.label"), function(): Choice
			local it = f()
			if it.project then
				return { value = it.project, label = it.project, hue = it.hue, src = it.src, emoji = it.emoji }
			end
			return worded({ value = NO_PROJECT, icon = "folder" }, { label = "ds.composer.project.none" })
		end),
		ui.show(function(): boolean
			local it = f()
			return it.project ~= nil and not it.cloud
		end, fixed_row(locale.t("ds.composer.checkout.label"), function(): Choice
			return CHECKOUTS()[if f().worktree then 2 else 1]
		end)),
	}
	if on_reach then
		local reach = ui.use_state(nil :: string?)
		ui.effect(function()
			local now = f().reach
			if reach:peek() ~= now then
				reach:set(now)
			end
		end)
		table.insert(
			rows,
			ui.show(function(): boolean
				return f().cloud == true and f().reach ~= nil
			end, submenu(corridor, locale.t("ds.composer.reach.label"), reach, REACHES, 1, nil, nil, nil, on_reach))
		)
	end
	if cloud_actions then
		if cloud_actions.warm_label then
			local warm_label = cloud_actions.warm_label
			table.insert(
				rows,
				ui.show(function(): boolean
					return f().cloud == true and warm_label() ~= nil
				end, ui.row {
					px = "$space.2",
					py = "$pacific.space.hair",
					gap = "$space.2",
					items = "center",
					ui.div { color = "$accent", Icon { name = "check-circle", size = 12 } },
					ui.text {
						function(): string
							return warm_label() or ""
						end,
						text_size = "$font.size.xs",
						color = "$text.secondary",
					},
				})
			)
		end
		if cloud_actions.on_keep_awake and cloud_actions.keep_awake_label then
			local on_keep_awake = cloud_actions.on_keep_awake
			local keep_awake_label = cloud_actions.keep_awake_label
			local keep_awake_active = cloud_actions.keep_awake_active
			table.insert(
				rows,
				ui.show(function(): boolean
					return f().cloud == true
				end, ui.menu_item(Menu.look {
					label = keep_awake_label,
					on_click = on_keep_awake,
					glyph("clock-circle", function(): string
						return if keep_awake_active and keep_awake_active() then "$accent" else "$text.secondary"
					end),
					ui.text {
						keep_awake_label,
						text_size = "$font.size.md",
						color = function(): string
							return if keep_awake_active and keep_awake_active() then "$accent" else "$text.primary"
						end,
						grow = 1,
					},
				}))
			)
		end
		if cloud_actions.move_targets and cloud_actions.on_move then
			local move_targets = ui.computed(cloud_actions.move_targets)
			local on_move = cloud_actions.on_move
			local moving_busy = cloud_actions.moving_busy
			table.insert(
				rows,
				ui.show(function(): boolean
					return #move_targets:get() > 0
				end, ui.column {
					w_full = true,
					gap = "$pacific.list.gap",
					Menu.Rule {},
					ui.each(move_targets, function(_t: MoveTarget, _i: number, t: State<MoveTarget>): Node
						return ui.menu_item(Menu.look {
							label = function(): string
								return t:get().label
							end,
							disabled = function(): boolean
								return moving_busy ~= nil and moving_busy()
							end,
							on_click = function()
								local cur = t:peek()
								if cur then
									on_move(cur.id, cur.stop_active)
								end
							end,
							glyph(function(): Icon.Name
								return if t:get().cloud then "cloud" else "laptop"
							end, "$text.secondary"),
							ui.text {
								function(): string
									return if moving_busy and moving_busy()
										then locale.s("thread.cloud_machine.moving_chat")
										else t:get().label
								end,
								text_size = "$font.size.md",
								color = "$text.primary",
								truncate = true,
								grow = 1,
							},
						})
					end, {
						key = function(t: MoveTarget): string
							return t.id
						end,
						w_full = true,
					}),
				})
			)
		end
		if cloud_actions.on_run_setup or cloud_actions.on_view_log then
			local setup_busy = cloud_actions.setup_busy
			local on_run_setup = cloud_actions.on_run_setup
			local on_view_log = cloud_actions.on_view_log
			table.insert(
				rows,
				ui.show(function(): boolean
					return f().cloud == true
				end, ui.column {
					w_full = true,
					gap = "$pacific.list.gap",
					Menu.Rule {},
					if on_run_setup
						then ui.menu_item(Menu.look {
							label = locale.t("thread.cloud_machine.run_setup_again"),
							disabled = function(): boolean
								return setup_busy ~= nil and setup_busy()
							end,
							on_click = on_run_setup,
							glyph("refresh", "$text.secondary"),
							ui.text {
								function(): string
									return if setup_busy and setup_busy()
										then locale.s("thread.cloud_machine.running_setup")
										else locale.s("thread.cloud_machine.run_setup_again")
								end,
								text_size = "$font.size.md",
								color = "$text.primary",
								grow = 1,
							},
						})
						else nil,
					if on_view_log
						then ui.menu_item(Menu.look {
							label = locale.t("thread.cloud_machine.view_setup_log"),
							on_click = function()
								on_view_log("setup")
							end,
							glyph("file-code", "$text.secondary"),
							ui.text {
								locale.t("thread.cloud_machine.view_setup_log"),
								text_size = "$font.size.md",
								color = "$text.primary",
								grow = 1,
							},
						})
						else nil,
					if on_view_log
						then ui.menu_item(Menu.look {
							label = locale.t("thread.cloud_machine.view_resume_log"),
							on_click = function()
								on_view_log("resume")
							end,
							glyph("terminal", "$text.secondary"),
							ui.text {
								locale.t("thread.cloud_machine.view_resume_log"),
								text_size = "$font.size.md",
								color = "$text.primary",
								grow = 1,
							},
						})
						else nil,
				})
			)
		end
	end
	return ui.column { w_full = true, gap = "$pacific.list.gap", table.unpack(rows) }
end

local function ring(used: number | () -> number, usage: (() -> Usage?)?, side: () -> string, width: () -> number): Node
	local function fraction(): number
		if usage then
			return context_usage.fraction(usage()) or 0
		end
		return math.clamp(if type(used) == "function" then used() else used, 0, 1)
	end
	local function build(at: string?): Node
		return ui.row {
			id = "composer-context",
			h = CHIP_H,
			px = "$pacific.space.tight",
			items = "center",
			rounded = CHIP_RADIUS,
			hover = { bg = "$hover" },
			focusable = usage ~= nil,
			label = locale.t("ds.composer.context_used"),
			tooltip = if usage then context_usage.Card { usage = usage } else nil,
			tooltip_placement = if at then { side = at, align = "end", offset = 8 } else nil,
			tooltip_delay = 150,
			context_usage.Ring { fraction = fraction },
			if usage then ui.show(function()
				return width() >= 590
			end, ui.text {
				function(): string
					local u = usage()
					local n = if u then u.window or 0 else 0
					local amount = if n >= 1000000 then string.format("%.1fM", n / 1000000)
						elseif n >= 1000 then string.format("%.0fK", n / 1000) else context_usage.grouped(n)
					return locale.s("ds.composer.context.budget", { n = amount })
				end,
				ml = "$space.2", text_size = "$font.size.xs", color = "$text.secondary",
			}) else nil,
		}
	end
	if not usage then
		return build(nil)
	end
	return ui.presence(side, build)
end

-- Truncate long names before collapsing the selector to its icon.
local function place_button(menu: Dropdown.Menu, label: any, id: string, name: () -> string,
	icon: () -> Icon.Name, visible: () -> boolean, limit: number, lead: boolean?): Node
	return ui.button {
		label = label,
		h = 26, px = "$space.1", gap = "$space.1",
		items = "center", min_w = 24, rounded = CHIP_RADIUS,
		text_size = "$font.size.sm", weight = "$font.weight.medium",
		bg = function() return if menu.open:get() then "$hover" else "#00000000" end,
		color = "$text.secondary",
		hover = { color = "$text.primary" },
		active = { bg = "$pressed" },
		on_click = menu.toggle,
		if lead then ui.presence(icon, function(kind: string): Node
			return ui.div { class = `place-lead-{kind}`, Icon { name = kind :: Icon.Name, size = 14 } }
		end, { id = "composer-place-lead", shrink = 0, w = 14, h = 14 })
		else Icon { name = icon, size = 14 },
		ui.show(visible, FadeText {
			name, id = id, roll = true, min_w = 0, max_w = limit, shrink = 1, fade = 14,
		}),
		ui.show(visible, Icon { name = "alt-arrow-down", size = 10 }),
	}
end

local VOICE = ui.shader([[
fn fill(input: FillInput) -> vec4<f32> {
 let ink = input.params[0];
 let n = floor(input.size.x / 4.0);
 let x = input.p.x / input.size.x * n;
 let i = floor(x);
 let fx = fract(x);
 if (fx < 0.2 || fx > 0.8) { return vec4(0.0); }
 let t = input.time;
 let a1 = 0.5 + 0.5 * sin(i * 1.71 + t * 7.3);
 let a2 = 0.5 + 0.5 * sin(i * 0.37 - t * 2.9 + 1.3);
 let env = 0.55 + 0.45 * sin(t * 1.9 + i * 0.11);
 let h = 0.12 + 0.88 * a1 * a2 * env;
 let y = abs(input.p.y / input.size.y - 0.5) * 2.0;
 let a = clamp((h - y) * input.size.y * 0.5 * input.scale, 0.0, 1.0);
 return vec4(ink.rgb, ink.a * a);
}
]], { fps = 30 })

local lightboxes = 0

return ui.component(function(props: Props): Node
	local value = props.value
	local running = props.running
	local spoken = props.dictation
	if spoken then
		props.dictating, props.on_cancel_dictation = spoken.dictating, spoken.cancel
	end
	local field = if spoken then spoken.editor else ui.ref()
	local pill = ui.ref()

	local function kept<T>(key: string, initial: T): State<T>
		return if props.keep then ui.state(`composer:{props.keep}:{key}`, initial) else ui.use_state(initial)
	end
	local pill_w = kept("pill_w", 0)
	local has_chips = ui.computed(function()
		return props.atoms ~= nil and props.atoms:len() > 0
	end)
	local function editor_line(): number
		local _ = ui.theme.current:get()
		local line = ((ui.theme.get("pacific.composer.text") :: number?) or 14) * 1.2
		-- Inline file chips need room for their 17pt icon and vertical padding.
		return if has_chips:get() then math.max(22, line) else line
	end
	local metrics = TextMetrics.use {
		value = value,
		keep = props.keep,
		editor = field,
		width = function(peek: boolean?): number
			return Layout.measurement(if peek then pill_w:peek() else pill_w:get()).width
		end,
		estimate = function(line_height: number): Layout.Sample?
			local line = editor_line()
			if math.abs(line - line_height) > 0.01 then
				return nil
			end
			local capped = Layout.capped_lines(line_height)
			return Layout.estimate_lines(1 + #value:find("\n", { limit = capped - 1 }), line_height)
		end,
	}
	local head_h_seen = kept("head_h", 0)
	local trailing_seen = kept("trailing_w", 0)
	local function measure(into: State<number>, axis: "w" | "h"): (size: Size, _el: Element) -> ()
		return function(size: Size, _el: Element)
			local v = if axis == "w" then size.w else size.h
			if math.abs(into:peek() - v) >= 0.5 then
				into:set(v)
			end
		end
	end

	local function has_text(): boolean
		return Draft.has_text(value)
	end
	local function disabled(): boolean
		return read(props.disabled) == true
	end
	local function access_blocked(): boolean
		return props.access ~= nil
			and props.access_auto ~= nil
			and props.access:get() == "auto"
			and not props.access_auto()
	end
	local function dictating(): boolean
		return props.dictating ~= nil and props.dictating:get()
	end
	local function question(): ask.Question?
		return if props.question then props.question:get() else nil
	end
	local function approval(): ask.Approval?
		return if props.approval then props.approval:get() else nil
	end
	local function asking(): boolean
		return question() ~= nil or approval() ~= nil
	end
	local function has_cargo(): boolean
		return props.cargo ~= nil and #props.cargo:get() > 0
	end
	local function picked(): number
		local n = 0
		if props.chosen then
			for _, on in props.chosen:get() do
				if on then
					n += 1
				end
			end
		end
		return n
	end
	local function can_answer(): boolean
		return picked() > 0 or has_text()
	end
	local function answer()
		local q = question()
		if not q or not can_answer() then
			return
		end
		local values: { string } = {}
		if props.chosen then
			for _, o in q.options do
				if props.chosen:peek()[o.value] then
					table.insert(values, o.value)
				end
			end
		end
		if props.on_answer then
			props.on_answer({ values = values, text = value:peek() })
		end
		value:set("")
	end
	local function send()
		if spoken and spoken.before_send() then
			return
		end
		local text = value:peek()
		if asking() then
			answer()
			return
		end
		if not string.find(text, "%S") and not has_cargo() then
			return
		end
		if access_blocked() then
			return
		end
		if props.on_send then
			props.on_send(text)
		end
		value:set("")
	end
	if spoken then
		spoken.send = send
	end
	local function stopping(): boolean
		return running ~= nil and running:get() and not has_text() and not has_cargo() and not asking() and not dictating()
	end

	local m = mentions.use {
		field = field,
		value = value,
		atoms = props.atoms,
		sources = props.mentions or {},
		enabled = props.mention_enabled,
		empty = props.mention_empty,
		on_choose = props.on_mention,
		key = props.draft_key,
		sections = props.mention_sections,
		in_view = function(): boolean
			return (pill_w:get() or 0) > 0
		end,
	}
	if props.atoms then
		local atoms_state = props.atoms
		ComposerAtoms.bind_editor(atoms_state, field)
		ui.effect(function()
			local _ = ui.theme.current:get()
			local cur = ComposerAtoms.live(atoms_state)
			if #cur > 0 then
				atoms_state:set(ComposerAtoms.restyle(cur))
			end
		end)
	end
	if props.focus then
		local focus = props.focus
		ui.effect(function()
			if focus:get() <= 0 then
				return
			end
			local el = field:peek()
			if el then
				el:focus()
				local n = #value:peek()
				el:set_selection_bytes(n, n)
			end
		end)
	end

	local narrow = props.narrow or function(): boolean
		local w = pill_w:get()
		return (if w > 0 then w else 1000) < NARROW
	end

	local previous_text_expanded = ui.use_state(read(props.expanded) == true)
	local function layout_input(): Layout.Input
		local _ = ui.theme.current:get()
		return {
			width = pill_w:get(),
			sample = metrics.sample:get(),
			trailing_width = trailing_seen:get(),
			header_height = head_h_seen:get(),
			header_gap = head_gap(),
			expanded = read(props.expanded) == true,
			cargo = has_cargo(),
			asking = asking(),
			dictating = dictating(),
			multiline = Draft.multiline(value),
		}
	end
	local target_geometry = ui.use_state(Layout.calculate(layout_input(), previous_text_expanded:peek()))
	ui.effect(function()
		local next = Layout.calculate(layout_input(), previous_text_expanded:peek())
		ui.batch(function()
			previous_text_expanded:set(next.next_text_expanded)
			if not Layout.same_target(target_geometry:peek(), next) then
				target_geometry:set(next)
			end
		end)
	end)
	ui.effect(function()
		local w = pill.width
		if w ~= nil and math.abs(pill_w:peek() - w) >= 0.5 then
			pill_w:set(w)
		end
	end)
	local settlement = ui.computed(function()
		local metrics_now = metrics.result:get()
		local actual = pill.height
		return { revision = metrics_now.revision,
			status = if metrics_now.status == "ready" and actual ~= nil
				and math.abs(actual - target_geometry:get().height) < 0.5 then "ready" else "pending" }
	end)
	local transition = ComposerMotion.use(target_geometry, props.snap, settlement)
	local frame_geometry = transition.frame
	local editor_height = ui.computed(function(): number
		return ComposerMotion.editor_height(
			frame_geometry:get(),
			transition.destination:get(),
			metrics.pending:get(),
			pill_w:peek()
		)
	end)
	local editor_width = ui.computed(function(): Length
		local g = frame_geometry:get()
		local dest = transition.destination:get()
		local live = if math.abs(g.text.left - dest.text.left) > 0.01
			or math.abs(g.text.right - dest.text.right) > 0.01
			then pill_w:get()
			else nil
		return ComposerMotion.editor_width(g, dest, live) or "100%"
	end)
	local view_geometry = ui.computed(function(): ViewGeometry
		local g = frame_geometry:get()
		local clip_h = ComposerMotion.clip_height(g, transition.destination:get())
		-- The second line can arrive a frame before the card starts expanding.
		-- Give it enough room without moving the editor back and forth.
		local height = math.max(g.height, g.text.top + clip_h + Layout.BORDER * 2)
		return { height = height, header_height = g.header_height,
			text = { left = g.text.left, right = g.text.right, top = g.text.top, height = clip_h },
			controls = g.controls }
	end)
	local function presented(select: (ViewGeometry) -> number): () -> number
		return function(): number
			return select(view_geometry:get())
		end
	end

	local side_thread = props.expanded == nil
	local function home(): boolean
		return read(props.expanded) == true
	end
	local sendable = ui.computed(function()
		return has_text() or has_cargo() or dictating()
	end)
	local function ready_to_send(): boolean
		return sendable:get()
	end
	local function voice_primary(): boolean
		return not ready_to_send() and not stopping()
	end
	local cancel_voice = Button {
		tone = "ghost", rounded = CHIP_RADIUS, size = "sm", icon = true,
		label = locale.t("ds.composer.cancel_dictation"),
		on_click = props.on_cancel_dictation,
		Icon { name = "close", size = 16 },
	}
	local function attach(): Node
		return Button {
			tone = "ghost", rounded = CHIP_RADIUS, size = "sm", icon = true,
			label = locale.t("ds.composer.attach"),
			disabled = disabled,
			on_click = props.on_attach,
			Icon { name = "plus", size = 16 },
		}
	end
	local function side(): string
		local below = props.menus_below
		local on = if type(below) == "function" then below() else below == true
		return if on then "bottom" else "top"
	end
	-- Leave space for the action buttons even with a long model name.
	local function model_fold(): number
		local width = pill_w:get()
		if width <= 0 then return 0 end
		if width < 270 then return 2 end
		return if width < 430 then 1 else 0
	end

	local model = ui.presence(side, function(at: string): Node
		return ModelPicker {
			model = props.model,
			effort = props.effort,
			fast = props.fast,
			options = props.options,
			harnesses = props.harnesses :: any,
			models = props.models :: any,
			loading = props.models_loading,
			model_label = props.model_label,
			default_model = props.default_model,
			accounts = props.accounts,
			account_group = props.account_group,
			on_account = props.on_account,
			on_accounts_open = props.on_accounts_open,
			placement = { side = at, align = "start", offset = 6 },
			open_with = props.open_model,
			showing = props.model_open,
			fold = model_fold,
			composer = true,
		}
	end)

	local function access(): Node?
		if not props.access then return nil end
		local plan = props.plan
		local opener = ui.ref()
		local active: Dropdown.Menu? = nil
		return Dropdown {
			on_escape = if side_thread then nil else function(): boolean
				local menu = active
				if not menu or not menu.open:peek() then return false end
				menu.open:set(false)
				ui.after(0, function()
					local button = opener:peek()
					if button then button:focus() end
				end)
				return true
			end,
			fold = function() return if pill_w:get() < 370 then 2 else 0 end,
			detail = if plan then function() return if plan:get() then locale.s("ds.composer.plan.short") else "" end else nil,
			trigger = if side_thread then nil else function(menu: Dropdown.Menu): Node
				active = menu
				return Button {
					ref = opener,
					tone = "ghost", size = "sm", icon = true, rounded = CHIP_RADIUS,
					label = locale.t("ds.composer.access.label"),
					tooltip = function()
						local chosen = props.access and props.access:get()
						for _, item in ACCESS(props.access_auto ~= nil and props.access_auto(), chosen) do
							if item.value == chosen then
								return if plan and plan:get() then locale.s("ds.composer.plan.mode") .. " · " .. item.label else item.label
							end
						end
						return locale.s("ds.composer.access.label")
					end,
					on_click = menu.toggle,
					color = function()
						return if plan and plan:get() then "$accent" else "$text.secondary"
					end,
					Icon { name = "tuning", size = 16 },
				}
			end,
			value = props.access,
			items = function(): { Dropdown.Item }
				local chosen = props.access and props.access:get()
				return ACCESS(props.access_auto ~= nil and props.access_auto(), chosen)
			end,
			tone = "chip",
			label = locale.t("ds.composer.access.label") :: any,
			search = false,
			width = 300,
			extra = if plan then plan_row(plan) else nil,
			placement = { side = "bottom", align = "start", offset = 6 },
		}
	end
	local mic = ui.show(dictating, Button {
		tone = "accent",
		rounded = CHIP_RADIUS,
		size = "sm",
		icon = true,
		label = locale.t("ds.composer.stop_dictating"),
		on_click = props.on_dictate,
		ui.div { w = 10, h = 10, rounded = ui.raw(3, "the stop glyph's corner"), bg = "$accent.text" },
	}, Button {
		tone = "ghost",
		rounded = CHIP_RADIUS,
		bg = function() return if voice_primary() then "$accent" else "#00000000" end,
		color = function() return if voice_primary() then "$accent.text" else "$text.secondary" end,
		size = "sm",
		icon = true,
		label = locale.t("ds.composer.dictate"),
		disabled = disabled,
		on_click = props.on_dictate,
		Icon { name = "microphone", size = 16 },
	})
	local function send_control(): Node
		return Button {
			tone = "accent",
			rounded = CHIP_RADIUS,
			size = "sm",
			icon = true,
			label = function()
				return locale.s(if running and running:get() then "ds.composer.queue_message" else "ds.composer.send_message")
			end,
			disabled = function()
				return disabled() or access_blocked() or not ready_to_send()
			end,
			on_press = if spoken then spoken.on_send_press else nil,
			on_click = send,
			Icon { name = "arrow-up", size = 14 },
		}
	end
	local send_button = ui.show(
		access_blocked,
		ui.div {
			relative = true,
			send_control(),
			ui.div {
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				tooltip = Tooltip { locale.t("ds.composer.send_auto_unavailable") },
			},
		},
		send_control()
	)
	local stop_button = Button {
		rounded = CHIP_RADIUS,
		size = "sm",
		icon = true,
		label = locale.t("ds.composer.stop"),
		on_click = props.on_stop,
		ui.div { w = 10, h = 10, rounded = ui.raw(3, "the stop glyph's corner"), bg = "$pacific.primary.text" },
	}
	local function ask_controls(): Node
		return ui.row {
			gap = "$space.2",
			items = "center",
			ui.show(function()
				local q = question()
				return q ~= nil and (q.page or 1) > 1
			end, Button { locale.t("ds.composer.back"), size = "sm", tone = "ghost", on_click = props.on_back }),
			ui.show(function()
				return question() ~= nil
			end, Button {
				size = "sm",
				rounded = CHIP_RADIUS,
				label = function()
					local q = question()
					return locale.s(if q and q.pages and (q.page or 1) < q.pages then "ds.composer.next" else "ds.composer.submit")
				end,
				disabled = function()
					return not can_answer()
				end,
				on_click = answer,
				ui.text {
					function()
						local q = question()
						return locale.s(if q and q.pages and (q.page or 1) < q.pages then "ds.composer.next" else "ds.composer.submit")
					end,
				},
			}),
			ui.show(function()
				return approval() ~= nil
			end, ui.row {
				gap = "$space.2",
				items = "center",
				Button { locale.t("ds.composer.deny"), size = "sm", tone = "ghost", on_click = props.on_deny },
				ui.show(
					function(): boolean
						local always = props.can_always
						if type(always) == "function" then
							return always()
						end
						return always ~= false
					end,
					Button {
						locale.t("ds.composer.always_allow"),
						size = "sm",
						tone = "secondary",
						on_click = function()
							if props.on_approve then
								props.on_approve("always")
							end
						end,
					}
				),
				Button {
					locale.t("ds.composer.allow"),
					size = "sm",
					rounded = CHIP_RADIUS,
					on_click = function()
						if props.on_approve then
							props.on_approve("once")
						end
					end,
				},
			}),
		}
	end

	local voice_seconds = ui.use_state(0)
	if props.dictating then
		local since = 0
		local stop: (() -> ())? = nil
		ui.effect(function()
			if props.dictating:get() then
				since = os.time()
				voice_seconds:set(0)
				if stop then
					stop()
				end
				stop = ui.every(500, function()
					voice_seconds:set(os.time() - since)
				end)
			elseif stop then
				stop()
				stop = nil
			end
		end)
	end
	local function clock(): string
		local s = voice_seconds:get()
		return `{s // 60}:{string.format("%02d", s % 60)}`
	end
	local function voice_track(): Node
		local track_w = ui.ref()
		return ui.div {
			absolute = true,
			left = presented(function(g) return g.controls.voice.left end),
			right = presented(function(g) return g.controls.voice.right end),
			bottom = presented(function(g) return g.controls.voice.bottom end),
			h = "$pacific.composer.voice.h",
			ref = track_w,
			overflow = "hidden",
			rounded = "$radius.full",
			pointer_events = "none",
			ui.presence(function(): string?
				return if dictating() then `on:{ui.theme.current:get()}` else nil
			end, function(_k: string): Node
				return ui.row {
					absolute = true,
					right = 0,
					top = 0,
					bottom = 0,
					w = function(): number
						return track_w.width or 0
					end,
					pl = "$space.3",
					pr = "$space.3",
					gap = "$space.2",
					items = "center",
					rounded = "$radius.full",
					bg = "$pacific.composer.voice.bg",
					ui.div {
						w = 8,
						h = 8,
						shrink = 0,
						rounded = "$radius.full",
						bg = "$pacific.composer.voice.ink",
						opacity = ui.loop { from = 0.35, to = 1, duration = 900, fps = 30 },
					},
					if spoken and spoken.levels and spoken.phase then VoiceWave { levels = spoken.levels, phase = spoken.phase } else ui.div {
						grow = 1,
						h = 16,
						min_w = 24,
						bg_shader = VOICE,
						shader_clock = true,
						shader_params = { ui.theme.get("pacific.composer.voice.ink"), { 0, 0, 0, 0 }, { 0, 0, 0, 0 }, { 0, 0, 0, 0 } },
					},
					ui.text {
						clock,
						shrink = 0,
						tabular = true,
						font = "$font.mono",
						text_size = "$font.size.xs",
						color = function()
							return if VOICE_LIMIT - voice_seconds:get() <= VOICE_WARN then "$warning" else "$text.secondary"
						end,
					},
				}
			end, {
				enter = { opacity = { 0, 1 }, x = { 40, 0 }, duration = 320, ease = "out(3)" },
				exit = { opacity = 0, x = 40, duration = 200, ease = "out(3)" },
			}),
		}
	end

	local dropping = props.dropping or ui.use_state(false)

	local cargo_lightbox = props.cargo ~= nil and not props.on_open_cargo
	local cargo_strip: Node? = nil
	if props.cargo then
		local items = props.cargo :: State<{ cargo.Item }>
		local group: string? = nil
		local open_image: ((string) -> ())? = nil
		if cargo_lightbox then
			lightboxes += 1
			local g = `composer{lightboxes}`
			group = g
			open_image = function(id: string)
				local images: { Lightbox.Item } = {}
				local at = nil
				for _, c in items:peek() do
					if (c.kind == "image" or c.kind == "appshot") and c.src and c.src ~= "" then
						table.insert(images, { src = c.src, name = c.name, path = (c :: any).path, key = c.id })
						if c.id == id then
							at = #images
						end
					end
				end
				if at then
					Lightbox.open(images, at, g)
				end
			end
		end
		cargo_strip = ui.show(
			function(): boolean
				return not asking()
			end,
			cargo.Strip {
				items = items,
				on_remove = props.on_remove_cargo,
				on_retry = props.on_retry_cargo,
				on_open = props.on_open_cargo or open_image,
				drag_item = if props.atoms and props.cargo_chip
					then function(item: cargo.Item): any?
						local spec = (props.cargo_chip :: (cargo.Item) -> ComposerAtoms.ChipSpec?)(item)
						if not spec then
							return nil
						end
						return { kind = "cargo_chip", spec = spec }
					end
					else nil,
				drag_preview = if props.atoms and props.cargo_chip
					then function(payload: any): Node
						return ComposerAtoms.chip_preview(if type(payload) == "table" and payload.spec then payload.spec.data else nil)
					end
					else nil,
				source = if group
					then function(item: cargo.Item): { [string]: any }?
						local radius = ui.theme.get("pacific.composer.chip.radius")
						return Lightbox.source(group, item.id, if type(radius) == "number" then radius else 0)
					end
					else nil,
			}
		)
	end

	local head: Node = ui.column {
		on_resize = function(size: Size)
			local v = if has_cargo() or asking() then size.h else 0
			if math.abs(head_h_seen:peek() - v) >= 0.5 then
				head_h_seen:set(v)
			end
		end,
		absolute = true,
		left = 0,
		right = 0,
		top = 0,
		w_full = true,
		ui.presence(function(): string?
			local q = question()
			if q then
				return `question:{q.text}:{q.page or 1}:{if q.multi then 1 else 0}`
			elseif approval() then
				return "approval"
			end
			return nil
		end, function(key: string): Node
			local kind = string.match(key, "^(%a+)")
			if kind == "question" then
				local q = question() :: ask.Question
				return ask.Question {
					question = q,
					chosen = props.chosen or ui.use_state({} :: { [string]: boolean }),
					on_pick = props.on_pick,
					on_close = props.on_close_question,
					closes_on_escape = function()
						return (q.page or 1) <= 1 and not can_answer()
					end,
				}
			end
			return ask.Approval { approval = approval() :: ask.Approval }
		end, {
			w_full = true,
			enter = { opacity = { 0, 1 }, duration = 200, ease = "outCubic" },
			exit = { opacity = 0, duration = 120 },
		}),
		cargo_strip,
	}

	local function placeholder(): string
		if question() then
			return locale.s(if picked() > 0 then "ds.composer.placeholder.answer_picked" else "ds.composer.placeholder.answer")
		elseif approval() then
			return locale.s("ds.composer.placeholder.instead")
		end
		local own = props.placeholder :: any
		if own == nil then
			return locale.s("ds.composer.placeholder.default")
		end
		return if type(own) == "string" then own else own:get()
	end

	local function to_draft()
		local el = field:peek()
		if el then
			el:focus()
			local n = #value:peek()
			el:set_selection_bytes(n, n)
		end
	end

	local hovered_atom: any = nil
	local drag_restore_sel: { number }? = nil
	local drop_restore_sel: { number }? = nil
	local function accepts_chip_drop(payload: any): boolean
		return props.atoms ~= nil
			and type(payload) == "table"
			and (payload.kind == "composer_atom" or payload.kind == "cargo_chip")
	end
	local function on_chip_drag_over(_payload: any, p: any)
		local el = field:peek()
		if not el then
			return
		end
		if drop_restore_sel == nil then
			local a, b = el:selection_bytes()
			if a ~= nil and b ~= nil then
				drop_restore_sel = { a, b }
			end
		end
		local at = ui.editor.offset_at(el, p.x, p.y)
		if at ~= nil then
			local atoms_state = props.atoms
			if atoms_state then
				at = ComposerAtoms.snap_byte(value:peek(), atoms_state:peek(), at)
			end
			el:focus()
			el:set_selection_bytes(at, at)
		end
	end
	local function on_chip_drag_leave()
		local sel = drop_restore_sel
		drop_restore_sel = nil
		local el = field:peek()
		if sel and el then
			el:set_selection_bytes(sel[1], sel[2])
		end
	end
	local function on_chip_drop(payload: any, p: any)
		drop_restore_sel = nil
		drag_restore_sel = nil
		local atoms_state = props.atoms
		if not atoms_state or type(payload) ~= "table" then
			return
		end
		local el = field:peek()
		local at = if el and p then ui.editor.offset_at(el, p.x, p.y) else nil
		if at == nil then
			at = #value:peek()
		end
		if payload.kind == "composer_atom" and type(payload.id) == "string" then
			ComposerAtoms.move_atom(el, value, atoms_state, payload.id, at)
		elseif payload.kind == "cargo_chip" and type(payload.spec) == "table" then
			local after = ComposerAtoms.insert_at(el, value, atoms_state, at, at, payload.spec, true)
			if el then
				el:focus()
				el:set_selection_bytes(after, after)
			end
		end
	end

	local surface = ui.div {
		class = "composer-surface",
		ref = pill,
		on_resize = measure(pill_w, "w"),
		relative = true,
		w_full = true,
		h = presented(function(g) return g.height end),
		overflow = "hidden",
		rounded = "$radius.lg",
		border = Layout.BORDER,
		border_color = "#00000000",
		on_file_hover = if props.on_files or props.drop_overlay ~= false
			then function(inside: boolean)
				dropping:set(inside)
			end
			else nil,
		on_file_drop = if props.on_files or props.drop_overlay ~= false
			then function(files: { any })
				dropping:set(false)
				if props.on_files then
					props.on_files(files)
				end
			end
			else nil,
		drop_when = if props.atoms then accepts_chip_drop else nil,
		on_drag_over = if props.atoms then on_chip_drag_over else nil,
		on_drag_leave = if props.atoms then on_chip_drag_leave else nil,
		on_drop = if props.atoms then on_chip_drop else nil,
		ui.div {
			absolute = true,
			left = 0,
			right = 0,
			top = 0,
			bottom = 0,
			cursor = "text",
			focus_on_press = false,
			on_press = to_draft,
		},
		ui.div {
			absolute = true, left = 0, right = 0, top = 0,
			h = presented(function(g) return g.header_height end),
			overflow = "hidden",
			head,
		},
		ui.div {
			absolute = true,
			left = presented(function(g) return g.text.left end),
			right = presented(function(g) return g.text.right end),
			top = presented(function(g) return g.text.top end),
			h = presented(function(g) return g.text.height end),
			overflow = "hidden",
			ui.textarea(EditorMenu.on({
				ref = field,
				value = value,
				atoms = props.atoms,
				atom_style = if props.atoms
					then { bg = "$pacific.chip.bg", color = "$text.primary", padding = { 2, 7, 2.4 }, radius = 5 }
					else nil,
				on_atom_hover = if props.atoms
					then function(atom: any)
						hovered_atom = atom
					end
					else nil,
				on_atom_press = if props.atoms
					then function(atom: any)
						if atom then
							hovered_atom = atom
						end
						return true
					end
					else nil,
				on_drag = if props.atoms
					then function()
						if not hovered_atom then
							return nil
						end
						local el = field:peek()
						if el then
							local a, b = el:selection_bytes()
							if a ~= nil and b ~= nil then
								drag_restore_sel = { a, b }
							end
						end
						return {
							kind = "composer_atom",
							id = hovered_atom.id,
							data = hovered_atom.data,
							style = hovered_atom.style,
						}
					end
					else nil,
				drag_preview = if props.atoms
					then function(payload: any): Node
						return ComposerAtoms.chip_preview(if type(payload) == "table" then payload.data else nil)
					end
					else nil,
				drag_preview_anchor = if props.atoms then { 0.5, 0.5 } else nil,
				drag_preview_offset = if props.atoms then { 0, -4 } else nil,
				on_drag_end = if props.atoms
					then function(_payload: any, accepted: boolean?)
						local sel = drag_restore_sel
						drag_restore_sel = nil
						if not accepted and sel then
							local el = field:peek()
							if el then
								el:set_selection_bytes(sel[1], sel[2])
							end
						end
					end
					else nil,
				drop_when = if props.atoms then accepts_chip_drop else nil,
				on_drag_over = if props.atoms then on_chip_drag_over else nil,
				on_drag_leave = if props.atoms then on_chip_drag_leave else nil,
				on_drop = if props.atoms then on_chip_drop else nil,
				label = locale.t("ds.composer.message"),
				placeholder = placeholder,
				placeholder_color = "$text.tertiary",
				read_only = disabled,
				absolute = true,
				left = 0,
				top = 0,
				w = function(): Length
					return editor_width:get()
				end,
				h = function(): number
					return editor_height:get()
				end,
				px = 0,
				py = 0,
				border = 0,
				rounded = 0,
				bg = "#00000000",
				focus = { border = 0, outline = 0 },
				wrap = true,
				text_size = "$pacific.composer.text",
				line_height = editor_line,
				weight = "$font.weight.regular",
				letter_spacing = -0.28,
				color = "$text.primary",
				caret_color = "$pacific.composer.caret",
				caret_width = ui.theme.get("pacific.composer.caret_width"),
				highlight = mentions.highlight,
				active_descendant = m.descendant,
				on_caret = if spoken
					then function(line, column, anchor, focus)
						m.on_caret(line, column, anchor, focus)
						spoken.on_caret()
					end
					else m.on_caret,
				on_change = if spoken then spoken.on_change else nil,
				on_focus = function()
					m.on_focus(true)
					if spoken and spoken.on_focus then
						spoken.on_focus()
					end
				end,
				on_blur = function()
					m.on_focus(false)
					if spoken and spoken.on_blur then
						spoken.on_blur()
					end
				end,
				on_key_up = if spoken then spoken.on_key_up else nil,
				on_paste = function(e)
					if e.files and #e.files > 0 and props.on_files then
						props.on_files(e.files)
						return true
					end
					if e.text and props.on_paste_text then
						return props.on_paste_text(e.text)
					end
					if e.text == nil and props.on_paste_image then
						return props.on_paste_image()
					end
					return false
				end,
				on_key = function(e)
					if spoken and spoken.on_key and spoken.on_key(e) then
						return true
					end
					if dictating() and e.key == "Escape" then
						if props.on_cancel_dictation then
							props.on_cancel_dictation()
						end
						return true
					end
					if m.keys(e) then
						return true
					end
					local q = question()
					if q then
						local d = string.match(e.key, "^(%d)$")
						if d and not has_text() and not e.cmd and not e.ctrl and not e.alt then
							local o = q.options[tonumber(d) :: number]
							if o and props.on_pick then
								props.on_pick(o.value)
							end
							return true
						end
						if e.key == "Escape" then
							if (q.page or 1) > 1 and props.on_back then
								props.on_back()
							elseif not can_answer() and props.on_close_question then
								props.on_close_question()
							end
							return true
						end
					end
					if e.key == "Escape" and not e.shift and not e.cmd and not e.alt then
						if props.on_escape and props.on_escape() then
							return true
						end
						local el = field:peek()
						if el then
							el:blur()
							return true
						end
						return false
					end
					local enter_breaks = props.send_with ~= nil and props.send_with() == "mod_enter" and not e.cmd
					if e.key == "Enter" and not e.shift and not enter_breaks then
						if e.cmd and not has_text() and not has_cargo() and props.queue and props.on_queue_send then
							local list = props.queue:peek()
							local newest = list[#list]
							if newest then
								props.on_queue_send(newest.id)
								return true
							end
						end
						if stopping() then
							return true
						end
						send()
						return true
					end
					if e.key == "Enter" and (e.shift or enter_breaks) then
						local el = field:peek()
						if el then
							local a, b = el:selection_bytes()
							local from, to, text = nil, nil, nil
							if a and b then
								from, to, text = markdown.newline(value:peek(), a, b)
							end
							if from and to and text then
								el:set_selection_bytes(from, to)
								el:replace_selection(text)
								return true
							end
						end
					end
					return false
				end,
			}, { takes_paste = props.on_paste_image ~= nil or props.on_files ~= nil })),
		},
		ui.div {
			absolute = true,
			left = presented(function(g) return g.controls.leading.left end),
			bottom = presented(function(g) return g.controls.leading.bottom end),
			ui.show(dictating, cancel_voice),
		},
		voice_track(),
		ui.row {
			on_resize = measure(trailing_seen, "w"),
			absolute = true,
			right = presented(function(g) return g.controls.trailing.right end),
			bottom = presented(function(g) return g.controls.trailing.bottom end),
			h = presented(function(g) return g.controls.trailing.height end),
			items = "center",
			gap = "$space.2",
			ui.show(asking, ask_controls()),
			ui.show(function()
				return not asking()
			end, ui.row {
				items = "center",
				gap = "$space.1",
				ui.show(function() return not home() and not dictating() end, attach()),
				if spoken then spoken.mic(voice_primary) else mic,
				ui.show(stopping, stop_button),
				ui.show(ready_to_send, send_button),
			}),
		},
		if props.drop_overlay ~= false
			then DropOverlay {
				shown = function(): boolean
					return dropping:get()
				end,
			}
			else nil,
	}

	local location: Node? = nil
	local machine: Node? = nil
	local function width(): number
		local w = pill_w:get()
		return if w > 0 then w else 712
	end
	do
		if props.branch then
			local checkout = props.checkout
			local picker_corridor = if checkout or props.device or props.project then Menu.corridor() else nil
			local function head_node(): Node?
				return if picker_corridor
					then work_in(
						picker_corridor,
						props.project,
						props.projects :: any,
						props.on_new_project,
						checkout,
						props.device,
						props.devices :: any,
						props.reach,
						props.reach_default
					)
					else nil
			end
			local project = props.project
			local function in_project(): boolean
				return project == nil or project:get() ~= NO_PROJECT
			end
			local chosen_project_state = ui.computed(function(): Project?
				if not project or not props.projects or not in_project() then
					return nil
				end
				local v = project:get()
				for _, pr in list_of(props.projects) :: { Project } do
					if pr.value == v then
						return pr
					end
				end
				return nil
			end)
			local function chosen_project(): Project?
				return chosen_project_state:get()
			end
			local branch_state = props.branch :: State<string?>
			local branch_name_state = ui.computed(function(): string
				local v = branch_state:get()
				for _, item in list_of(props.branches) :: { Dropdown.Item } do
					if item.value == v then
						return item.label
					end
				end
				return v or locale.s("ds.composer.branch.no_ref")
			end)
			local function branch_name(): string
				return branch_name_state:get()
			end
			local function runs_in(): Icon.Name?
				if on_cloud(props.device, props.devices) then
					return "cloud"
				end
				local chosen = chosen_project()
				if not in_project() or (chosen and chosen.plain) then
					return nil
				end
				return if checkout and checkout:get() == "local" then nil else "worktree"
			end
			local chosen_device_state = ui.computed(function(): string?
				if not props.device or not props.devices then
					return nil
				end
				local v = props.device:get()
				for _, d in list_of(props.devices) :: { Device } do
					if d.value == v then
						return d.label
					end
				end
				return nil
			end)
			local function chosen_device(): string?
				return chosen_device_state:get()
			end
			local function project_name(): string
				local current = chosen_project()
				return if current then current.label else locale.s("ds.composer.project.none")
			end
			local project_picker = if project and props.projects then Dropdown {
				value = project,
				label = locale.t("ds.composer.project.label") :: any,
				search = locale.s("ds.composer.project.search"),
				items = function() return project_choices(props.projects) end,
				actions = {
					{ icon = "close", label = locale.t("ds.composer.project.none_action"),
						shown = function() return not on_cloud(props.device, props.devices) end,
						on_click = function() project:set(NO_PROJECT) end },
					{ icon = "plus", label = locale.t("ds.composer.project.new"), on_click = props.on_new_project },
				},
				width = 280,
				trigger = function(menu: Dropdown.Menu): Node
					return place_button(menu, locale.t("ds.composer.project.label"), "composer-place-project", project_name,
						function() return runs_in() or "folder" end, function() return width() >= 248 end, 140, true)
				end,
			} else nil
			local device_picker = if props.device and props.devices then Dropdown {
				value = props.device,
				label = locale.t("ds.composer.device.label") :: any,
				search = locale.s("ds.composer.device.search"),
				items = function() return device_choices(props.devices) end,
				width = 260,
				trigger = function(menu: Dropdown.Menu): Node
					return place_button(menu, locale.t("ds.composer.device.label"), "composer-place-device",
						function() return chosen_device() or locale.s("ds.composer.device.label") end,
						function() return if on_cloud(props.device, props.devices) then "cloud" else "laptop" end,
						function() return width() >= 390 end, 152)
				end,
			} else nil
			local picker = Dropdown {
				value = props.branch,
				label = locale.t("ds.composer.branch.label") :: any,
				search = locale.s("ds.composer.branch.search"),
				items = (props.branches or {}) :: any,
				empty = props.branches_empty,
				list_when = in_project,
				width = 280,
				placement = { side = "bottom", align = "end", offset = 4 },
				corridor = picker_corridor,
				head = head_node(),
				trigger = function(menu: Dropdown.Menu): Node
					if side_thread then
						return ui.button {
							label = locale.t("ds.composer.branch.label"), h = CHIP_H, min_w = 22,
							px = "$space.1", gap = "$space.1", items = "center",
							rounded = CHIP_RADIUS, bg = "#00000000", color = "$text.secondary",
							hover = { bg = "$hover" }, on_click = menu.toggle,
							Icon { name = function() return runs_in() or "folder" end, size = 14 },
							ui.show(function() return width() >= 330 end, FadeText {
								function() return if in_project() then project_name() .. " › " .. branch_name() else project_name() end,
								text_size = "$font.size.sm", max_w = 144, min_w = 0, roll = true,
							}),
						}
					end
					return place_button(menu, locale.t("ds.composer.branch.label"), "composer-place-branch",
						branch_name, function() return "git-branch" end,
						function() return in_project() and width() >= 300 end, 180)
				end,
			}
			location = if side_thread then nil else ui.row {
				class = "composer-location",
				h = 32, pb = "$pacific.space.tight", px = "$space.3", gap = "$space.1",
				items = "center", w_full = true,
				project_picker,
				if device_picker then ui.show(function()
					return #(list_of(props.devices) :: { Device }) > 0
				end, device_picker) else nil,
				if props.on_setup then ui.show(in_project, Button {
					tone = "ghost", size = "xs", rounded = CHIP_RADIUS,
					label = locale.t("ds.composer.setup"),
					on_click = props.on_setup,
					Icon { name = "magic-stick", size = 14 },
					ui.show(function() return width() >= 570 end, ui.text { locale.t("ds.composer.setup") }),
				}) else nil,
				ui.div { grow = 1 },
				picker,
			}
			local fixed_raw = props.branch_fixed
			local fixed_state = if fixed_raw then ui.computed(fixed_raw) else nil
			local fixed: (() -> Fixed?)? = if fixed_state
				then function(): Fixed?
					return fixed_state:get()
				end
				else nil
			local static_corridor = if fixed then Menu.corridor() else nil
			machine = if fixed and static_corridor
				then Dropdown {
					value = ui.use_state(nil :: string?),
					label = locale.t("ds.composer.branch.label") :: any,
					items = {},
					search = false,
					list_when = function(): boolean
						return false
					end,
					width = 280,
					corridor = static_corridor,
					head = fixed_work_in(static_corridor, fixed, props.on_reach, props.cloud_actions),
					trigger = function(menu: Dropdown.Menu): Node
						return place_button(menu, function(): string
							local f = fixed()
							return locale.s("ds.composer.branch.fixed", { name = if f and f.name then f.name else "" })
						end, "composer-place-device", function(): string
							local f = fixed()
							return if f then f.device or f.project or f.name or "" else ""
						end, function(): Icon.Name
							local f = fixed()
							return if f and f.cloud then "cloud" elseif f and f.worktree then "worktree" else "laptop"
						end, function() return width() >= 400 end, 160, true)
					end,
				}
				else nil
			if machine and fixed then
				machine = ui.show(function() return fixed() ~= nil end, machine, if side_thread then picker else nil)
			elseif side_thread then
				machine = picker
			end
		end
	end

	local toolbar = ui.row {
		id = props.toolbar_id,
		absolute = true,
		left = function() return if home() then 38 else 6 end,
		right = function() return if home() then 12 + trailing_seen:get() else 6 end,
		bottom = function() return if home() then 8 else 1 end,
		h = CHIP_H,
		items = "center",
		ui.div {
			absolute = true, left = 0, right = 0, top = 0, bottom = 0,
			focus_on_press = false,
			on_press = to_draft,
		},
		ui.row {
			hook = "thread.composer.toolbar.start",
			pointer_events = "none",
			gap = "$space.1",
			items = "center", min_w = 0, grow = 1, overflow = "hidden",
			if side_thread then access() elseif props.access then ui.show(home, access() :: Node) else nil,
			if side_thread then machine else nil,
			ui.div { min_w = 0, shrink = 1, model },
			if not side_thread and machine then ui.show(function() return not home() end, machine) else nil,
			if not side_thread and props.access then ui.show(function() return not home() end, access() :: Node) else nil,
		},
		ui.row {
			hook = "thread.composer.toolbar.end",
			pointer_events = "none",
			items = "center", shrink = 0,
			if props.usage then ui.show(function(): boolean
				local u = (props.usage :: () -> Usage?)()
				return not home() and u ~= nil and u.window ~= nil and u.window > 0
			end, ring(0, props.usage, side, width))
			elseif props.context then ring(props.context, nil, side, width)
			else nil,
		},
	}

	local trays: Node? = nil
	local tray_pill: Node? = nil
	local NOTICE = "\0notice"
	local alerts: any = props.alerts
	if props.notice then
		local notice = props.notice
		alerts = ui.computed(function(): { dock.Alert }
			local out: { dock.Alert } = {}
			local n = notice:get()
			if n then
				local tone: dock.AlertTone = if n.tone == "danger" then "danger" elseif n.tone == "warning" then "warning" else "info"
				table.insert(out, {
					id = NOTICE,
					tone = tone,
					title = n.text,
					action = n.action,
					spinner = n.spinner,
					dismissable = n.dismissable == true,
					quiet = n.quiet == true,
				})
			end
			if props.alerts then
				for _, x in props.alerts:get() do
					table.insert(out, x)
				end
			end
			return out
		end)
	end
	if props.queue or props.todos or props.tasks or alerts then
		trays, tray_pill = dock.parts {
			queue = props.queue,
			can_steer = props.can_steer,
			turn_running = props.turn_running,
			on_queue_send = props.on_queue_send,
			on_queue_edit = props.on_queue_edit,
			on_queue_remove = props.on_queue_remove,
			on_queue_reorder = props.on_queue_reorder,
			on_queue_save = props.on_queue_save,
			on_queue_cancel = props.on_queue_cancel,
			todos = props.todos,
			live = function()
				return running ~= nil and running:get()
			end,
			on_dismiss_todos = props.on_dismiss_todos,
			tasks = props.tasks,
			on_stop_task = props.on_stop_task,
			on_stop_all = props.on_stop_all,
			on_open_task = props.on_open_task,
			on_answer_task = props.on_answer_task,
			open = props.tray,
			narrow = narrow,
			aside = props.aside,
			alerts = alerts,
			on_alert_action = function(id: string)
				if id == NOTICE then
					if props.on_notice_action then
						props.on_notice_action()
					end
				elseif props.on_alert_action then
					props.on_alert_action(id)
				end
			end,
			on_dismiss_alert = function(id: string)
				if id == NOTICE then
					if props.on_dismiss_notice then
						props.on_dismiss_notice()
					end
				elseif props.on_dismiss_alert then
					props.on_dismiss_alert(id)
				end
			end,
			on_pill_width = props.on_pill_width,
		}
	end

	local footer_size, deck_size, outer_size = ui.ref(), ui.ref(), ui.ref()
	local body = ui.column {
		w_full = true,
		relative = true,
		opacity = function(): number
			return if disabled() then (ui.theme.get("pacific.disabled") :: number?) or 0.4 else 1
		end,
		if location then ui.show(home, location) else nil,
		ui.column {
			w_full = true,
			shrink = 0,
			relative = true,
			ui.div {
				absolute = true,
				left = 0,
				right = 0,
				top = 0,
				bottom = 0,
				pointer_events = "none",
				rounded = "$radius.lg",
				class = "composer-card",
				bg = "$pacific.composer.solid",
				shadow = "$pacific.composer.shadow",
			},
			ui.column { ref = deck_size, w_full = true, shrink = 0, trays },
			ui.popover(m.popover(surface)),
		},
		ui.div {
			ref = footer_size, w_full = true, shrink = 0,
			h = function() return if home() then 0 else 30 end,
		},
		ui.show(function() return not home() or not (asking() or dictating()) end, toolbar),
		ui.show(function() return home() and not asking() and not dictating() end,
			ui.div { absolute = true, left = 8, bottom = 8, attach() }),
		if tray_pill
			then ui.row {
				absolute = true,
				left = 0,
				right = 0,
				justify = "center",
				top = ui.raw(-(dock.PILL_H + dock.PILL_GAP), "the pill's height and its gap over the composer"),
				h = dock.PILL_H,
				pointer_events = "none",
				tray_pill,
			}
			else nil,
	}

	if props.on_sizes then
		local on_sizes = props.on_sizes
		local rest = ui.computed(function(): number
			local _ = ui.theme.current:get()
			return Layout.calculate({
				width = pill_w:peek(), sample = nil, trailing_width = trailing_seen:get(),
				header_height = 0, header_gap = 0, expanded = read(props.expanded) == true,
				cargo = false, asking = false, dictating = false, multiline = false,
			}, false).height
		end)
		local ready = ui.computed(function(): boolean
			return settlement:get().status == "ready"
		end)
		local target_h = ui.computed(function(): number
			return target_geometry:get().height
		end)
		local last: Sizes? = nil
		ui.effect(function()
			local footer_h, deck_h, actual = footer_size.height, deck_size.height, outer_size.height
			local context = if props.snap then props.snap:get() else 0
			if footer_h == nil or deck_h == nil or not actual or actual <= 0 then
				return
			end
			local row_h = if location and home() then 32 else footer_h
			local sizes: Sizes = { rest = rest:get() + row_h + deck_h, target = target_h:get() + row_h + deck_h,
				presented = actual, active = transition.active:get(), ready = ready:get(),
				settling = transition.settling:get(), context = context }
			local was = last
			if was and was.rest == sizes.rest and was.target == sizes.target and was.presented == sizes.presented
				and was.active == sizes.active and was.ready == sizes.ready and was.settling == sizes.settling
				and was.context == sizes.context then
				return
			end
			last = sizes
			on_sizes(sizes)
		end)
	end

	return ui.column {
		ref = outer_size,
		w_full = true,
		gap = 0,
		body,
		if cargo_lightbox then Lightbox.Host() else nil,
	}
end)
