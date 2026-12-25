local M = {}

function M.setup()
	ui.theme.tokens { palette = require("@self/palette") }
	local material = require("@self/material")
	local locale = require("@self/locale")
	ui.effect(function()
		local through = material.menus_see_through()
		ui.theme.tokens {
			menu = {
				bg = if through then "{pacific.menu.tint}" else "{pacific.menu.solid}",
				hover = "{hover}",
			},
		}
	end)
	ui.theme.tokens {
		pacific = {
			space = { hair = 2, tight = 6, snug = 10 },
			dropdown = { chip = { ink = "{text.tertiary}", ink_hover = "{text.secondary}", detail = "{text.disabled}" } },
			inset = {
				gap = 4,
				radius = "{radius.xl}",
				bg = "{surface.raised}",
				edge = "#00000000",
				edge_hover = "{border.strong}",
				dim = "alpha({background}, 0.4)",
				dim_hover = "alpha({background}, 0.2)",
				pane_dim = "alpha({background}, 0.3)",
				focus_edge = "#00000000",
				drop = "alpha({accent}, 0.14)",
				drop_edge = "alpha({accent}, 0.7)",
			},
			panel = { tint = "{pacific.inset.bg}" },
			sidebar = { tint = "{pacific.inset.bg}", solid = "{pacific.inset.bg}", bg = "#00000000", edge = "#00000000" },
			tabs = {
				height = 32,
				width = 180,
				radius = "{radius.lg}",
				corner = 10,
				pad_left = 10,
				pad_right = 6,
				label = 160,
				group = { bg = "{hover}", edge = "#00000000", divider = "{border.strong}", inset = 2, dim = 0.6 },
			},
			list = { gap = 2 },
			icon_button = {
				sm = 22,
				md = 24,
				lg = 28,
				glyph = { sm = 14, md = 16, lg = 16 },
				radius = "{radius.lg}",
			},
			bar = { hover = "{hover}", pressed = "{pressed}", ink = "{text.secondary}" },
			tab = { w = 112, gap = 3, size = 11.5, selected = "{pacific.selected.flat.bg}", hover = "{hover}" },
			tree = "alpha({text.primary}, 0.12)",
			title = "alpha({text.primary}, 0.85)",
			edge = "{border.subtle}",
			highlight = "0 0 0 0 #00000000",
			lift = "{shadow.sm}",
			well = { edge = "{border.subtle}", inset = "0 0 0 0 #00000000" },
			selected = {
				bg = "{selection.item}",
				ring = "{border}",
				highlight = "0 0 0 0 #00000000",
				lift = "0 0 0 0 #00000000",
				flat = { bg = "{selection.item}" },
			},
			menu = {
				tint = "{surface.overlay}",
				solid = "{surface.overlay}",
				shadow = "{shadow.lg}",
				popover_shadow = if locale.platform() == "macos" then "0 10 14 0 #00000052" else "{pacific.menu.shadow}",
				selected = "{pacific.selected.flat.bg}",
				danger = "alpha({danger}, 0.14)",
				row = 28,
				heading = 24,
				glyph = { box = 18, size = 16 },
				width = 232,
				launcher = { width = 440, min_width = 320, tab = 24, time = 40, key = 18 },
				blur = 16,
			},
			island = {
				radius = 12,
				inset = 6,
				pad = 4,
				control = 24,
				gap = 2,
				group = 8,
				bar_gap = 5,
				tint = "{pacific.menu.tint}",
				blur = 20,
				shadow = "{shadow.sm}",
			},
			composer = {
				tint = "{surface.raised}",
				solid = "{surface.overlay}",
				edge = "{border}",
				shadow = "{shadow.lg}",
				rest = "0 0 0 0 #00000000",
				radius = 26,
				text = 14,
				line = 22,
				caret = "{accent}",
				caret_width = 2,
				chip = {
					h = 40,
					glyph = 18,
					hollow = 2,
					cross = "{pressed}",
					thumb = 56,
					max = 214,
					gap = "{space.2}",
					inset = 16,
					top = 16,
					below = 12,
					bg = "{pacific.secondary.bg}",
					edge = "{border}",
					scrim = "#00000073",
					scrim_ink = "#ffffff",
				},
				tray = {
					tint = "{pacific.menu.tint}",
					solid = "{pacific.menu.solid}",
					edge = "{border}",
					blur = "{pacific.menu.blur}",
					radius = 16,
					step = 16,
					tuck = 10,
					header = 32,
					row = 32,
					body = 216,
				},
				deck = {
					inset = 10,
					tab = 30,
					thumb = "{pacific.menu.selected}",
				},
				option = { h = 36, key = 20, ring = "{accent}" },
				token = { trigger = "{text.tertiary}", file = "{text.primary}", action = "{accent}", weight = 500 },
				voice = { h = 28, ink = "{accent}", bg = "{pacific.secondary.bg}" },
			},
			glyph = { stroke = 1.1667 },
			code = { wash = "{pacific.secondary.bg}" },
			editor = {
				size = 13,
				line = 20,
				current = "alpha({text.primary}, 0.03)",
				bracket = "alpha({text.primary}, 0.14)",
				match = "alpha({warning}, 0.16)",
				match_current = "alpha({warning}, 0.55)",
				reveal = "alpha({accent}, 0.22)",
				selection = "alpha({accent}, 0.28)",
				fold = "alpha({text.primary}, 0.08)",
				status = 26,
			},
			match = { ink = "{text.primary}", wash = "alpha({accent}, 0.2)" },
			palette = { tint = "{surface.overlay}", solid = "{pacific.menu.solid}" },
			visual = {
				text = {
					xs = { size = 12, line = 16 },
					sm = { size = 13, line = 20 },
					body = { size = "{pacific.prose.size}", line = "{pacific.prose.line}" },
					lg = { size = 16, line = 24 },
					xl = { size = "{pacific.prose.h2.size}", line = "{pacific.prose.h2.line}" },
					xxl = { size = "{pacific.prose.h1.size}", line = "{pacific.prose.h1.line}" },
				},
				series = {
					teal = "{palette.teal.500}",
					amber = "{palette.amber.500}",
					rose = "{palette.rose.500}",
					violet = "{palette.violet.500}",
					lime = "{palette.lime.500}",
					sky = "{palette.sky.500}",
				},
			},
			prose = {
				size = 15,
				line = 24,
				h1 = { size = 22, line = 30 },
				h2 = { size = 18, line = 26 },
				h3 = { size = 15, line = 24 },
				small = { size = 14, line = 20 },
				code = {
					size = 13,
					line = 20,
					inline = 13.5,
					bg = "alpha({text.primary}, 0.04)",
					edge = "{border.subtle}",
				},
				measure = 660,
				bubble = { bg = "{pacific.secondary.bg}", radius = 16 },
				thumb = { w = 120, h = 84, radius = 10 },
				picture = {
					w = 660,
					h = 420,
					place = 1.6,
					radius = 12,
					min = 64,
					tall = 0.5,
					wide = 5,
					tray = { inset = 4, row = 300 },
					control = { inset = 6 },
					thumb = { w = 240, h = 160 },
				},
			},
			effort = {
				none = "#8b8b93",
				minimal = "#8a9fa5",
				low = "#7d9bb8",
				medium = "#8d86d8",
				high = "#b47ec2",
				xhigh = "#cda34d",
				max = "#d9845a",
			},
			pr = { open = "{success}", merged = "{accent}", closed = "{danger}", draft = "{text.tertiary}" },
			git = {
				modified = "{warning}",
				added = "{success}",
				untracked = "{success}",
				renamed = "{accent}",
				deleted = "{danger}",
				conflict = "{danger}",
			},
			drop = { scrim = "#00000066" },
			files = {
				guide = "alpha({text.primary}, 0.24)",
				drop = "alpha({accent}, 0.14)",
				checker = "alpha({text.primary}, 0.06)",
				head = 40,
				stack = 48,
				tree = 288,
				view = 360,
				light = 1,
				dark = 0,
			},
			status = {
				working = "{info}",
				connecting = "{info}",
				waiting = "{text.tertiary}",
				input = "{accent}",
				approval = "{warning}",
				plan = "{accent}",
				done = "{success}",
				failed = "{danger}",
				limited = "{warning}",
				dot = {
					working = "{info}",
					connecting = "{info}",
					waiting = "{text.tertiary}",
					input = "{accent}",
					approval = "{warning}",
					plan = "{accent}",
					done = "{success}",
					failed = "{danger}",
					limited = "{warning}",
				},
			},
			slider = { track = "{surface.sunken}", tint = 0.14, ring = 0.3 },
			segmented = { thumb = "{pacific.selected.flat.bg}" },
			switch = {
				track = "{surface.sunken}",
				on = "{accent}",
				knob = "#ffffff",
				knob_lift = "{shadow.sm}",
			},
			primary = { bg = "{text.primary}", hover = "{text.primary}", active = "{text.primary}", text = "{background}" },
			secondary = { bg = "{hover}", hover = "{pressed}", active = "{pressed}" },
			accent = { active = "{accent.hover}" },
			destructive = { bg = "{danger}", hover = "{danger}", active = "{danger}", text = "#ffffff" },
			focus = { ring = "{focus.ring}", width = 2, offset = 1, error = "alpha({danger}, 0.5)" },
			disabled = 0.4,
			field = {
				bg = "{surface.sunken}",
				hover = "{surface.sunken}",
				edge = "{border}",
				edge_hover = "{border.strong}",
				edge_focus = "alpha({accent}, 0.7)",
				edge_error = "alpha({danger}, 0.7)",
				placeholder = "{text.tertiary}",
				glass = "{pacific.field.bg}",
				glass_hover = "{pacific.field.hover}",
				line = 20,
			},
			check = { bg = "{pacific.field.bg}", edge = "{border.strong}", on = "{accent}", mark = "{accent.text}" },
			tone = {
				neutral = { ink = "{text.secondary}", wash = "{pacific.secondary.bg}", edge = "{border}" },
				accent = { ink = "{accent}", wash = "alpha({accent}, 0.14)", edge = "alpha({accent}, 0.3)" },
				info = { ink = "{info}", wash = "alpha({info}, 0.12)", edge = "alpha({info}, 0.28)" },
				success = { ink = "{success}", wash = "alpha({success}, 0.12)", edge = "alpha({success}, 0.28)" },
				warning = { ink = "{warning}", wash = "alpha({warning}, 0.12)", edge = "alpha({warning}, 0.28)" },
				danger = { ink = "{danger}", wash = "alpha({danger}, 0.12)", edge = "alpha({danger}, 0.28)" },
			},
			badge = { wash = 0.12, ink = 0.9, lit = { wash = 0.22, ink = 1 } },
			review = { approved = "{success}", changes = "{danger}", commented = "{text.secondary}", pending = "{warning}" },
			checks = { passing = "{success}", failing = "{danger}", running = "{warning}" },
			diff = {
				added = "{success}",
				removed = "{danger}",
				comment_wash = "alpha({accent}, 0.14)",
				sticky = { tint = "alpha({background}, 0.12)", solid = "{popover.bg}", blur = 24 },
			},
			dialog = {
				tint = "{surface.overlay}",
				solid = "{pacific.menu.solid}",
				shadow = "{shadow.lg}",
				stage = "0 0 0 0 #00000000",
				radius = 16,
				scrim = "{backdrop}",
				sm = 380,
				md = 460,
				lg = 560,
				sheet = 400,
			},
			toast = { width = 340 },
			lightbox = { inset = 40, foot = 72, island_inset = 16, blur = 24, scrim = "{backdrop}", shadow = "{pacific.dialog.stage}" },
			settings = {
				measure = 640,
				row = 52,
				control = 240,
				card = "{surface.base}",
				tint = "{pacific.settings.card}",
				note = "{pacific.settings.card}",
				comment = "{pacific.settings.card}",
				edge = "{border.subtle}",
				rule = "{border.subtle}",
			},
			hero = { measure = 440 },
			form = { measure = 360, list = 480 },
			option = { bg = "{surface.base}", edge = "{border}", ring = "{accent}" },
			display = { size = 40, line = 46 },
			window = "{surface.base}",
			wall = {
				scrim = "alpha({pacific.window}, 0)",
				veil = "alpha({pacific.window}, 0.56)",
				shadow = "{pacific.card.shadow}",
			},
			card = {
				paper = "#f1efe8",
				ink = "#161616",
				muted = "#55534e",
				faint = "#9a978e",
				violet = "#5a46c8",
				rule = "#16161633",
				light = "#ffffff",
				pill = "#16161680",
				edge = "#0000001f",
				caption = "{text.tertiary}",
				mono = "{font.mono}",
				size = { name = 34, tagline = 12, number = 12, mark = 16, tag = 11, caption = 11, badge = 10 },
				shadow = "0 24 48 0 #0000004d",
				radius = 16,
				glow = 0.5,
			},
			mark = { bg = "#ffffff", border = "#ffffffcc" },
			scene = {
				words = "#ffffff",
				pill = {
					tint = "#ffffff",
					hover = "#ededed",
					active = "#e2e2e2",
					edge = "#ffffff",
					ink = "#0a0a0a",
					blur = 18,
				},
			},
			syntax = {
				text = "{text.primary}",
				keyword = "{accent}",
				string = "{success}",
				escape = "{warning}",
				regex = "{info}",
				number = "{warning}",
				constant = "{warning}",
				comment = "{text.tertiary}",
				["function"] = "{info}",
				macro = "{accent}",
				type = "{info}",
				variable = "{danger}",
				property = "{text.primary}",
				attribute = "{warning}",
				label = "{danger}",
				operator = "{text.secondary}",
				punctuation = "{text.tertiary}",
				tag = "{danger}",
				heading = "{accent}",
				link = "{info}",
				url = "{text.tertiary}",
				emphasis = "{text.primary}",
				strong = "{text.primary}",
				quote = "{text.secondary}",
				inserted = "{success}",
				deleted = "{danger}",
				hunk = "{accent}",
				meta = "{text.secondary}",
			},
		},
	}
	ui.theme.tokens {
		pacific = {
			prose = {
				marker = "{text.tertiary}",
				quote_rail = "{border.strong}",
				code_wash = "{pacific.code.wash}",
			},
			accented = {
				ink = "{accent}",
				find = "alpha({accent}, 0.18)",
				find_current = "alpha({accent}, 0.45)",
				rail = "alpha({accent}, 0.6)",
				code_wash = "alpha({accent}, 0.12)",
			},
		},
	}
	ui.effect(function()
		local kind = ui.theme.kind()
		local dark = not (kind == "light" or kind == "high-contrast-light")
		local glass = material.see_through()
		local well = if dark then "#000000" else "#ffffff"
		ui.theme.tokens {
			pacific = {
				chip = {
					bg = if dark then "#ffffff17" else "#00000017",
					well = well .. (if glass then "52" else "29"),
					glyph = "{text.secondary}",
				},
			},
		}
	end)
	ui.theme.load("ds/themes/pacific-dark.json")
	ui.theme.load("ds/themes/pacific-light.json")
	local palettes = require("@self/palettes")
	local ok, own = pcall(require, "@app/theme")
	if ok then
		ui.effect(function()
			palettes.wear(palettes.slots(own), palettes.template_tokens(own))
		end)
	else
		palettes.wear(nil)
	end
	ui.theme.follow_system(palettes.scheme)
	ui.effect(function()
		local kind = ui.theme.kind()
		local dark = not (kind == "light" or kind == "high-contrast-light")
		ui.theme.tokens {
			pacific = {
				inset = {
					bg = if dark then "alpha({text.primary}, 0.035)" else "#ffffffa6",
					active = if dark then "alpha({text.primary}, 0.06)" else "#ffffffd9",
					inactive = if dark then "alpha({text.primary}, 0.035)" else "#ffffffa6",
					dim = "#00000000",
					dim_hover = "#00000000",
					pane_dim = "#00000000",
				},
			},
		}
	end)
	local control = require("@self/control")
	local ok, corner = pcall(ui.shared, "window.corner_radius", nil :: number?)
	if ok then
		ui.effect(function()
			local radius = (corner :: any):get()
			if type(radius) ~= "number" then
				return
			end
			local gap = (ui.theme.get("pacific.inset.gap") :: number?) or 4
			local card = math.max(0, radius - gap)
			ui.theme.tokens {
				pacific = {
					inset = { radius = card, inner_radius = math.max(0, card - 1) },
				},
			}
		end)
	end
	ui.effect(function()
		local chip = control.nest("$pacific.composer.radius", 1, "$pacific.composer.chip.inset")
		local option = control.nest("$pacific.composer.radius", 1, control.nest("$pacific.composer.chip.inset", 8))
		local tray_row = control.nest("$pacific.composer.tray.radius", 1, "$space.1")
		ui.theme.tokens {
			pacific = {
				menu = { row_radius = control.nest("$radius.lg", 1, "$space.1") },
				inset = { inner_radius = control.nest("$pacific.inset.radius", 1) },
				tag = { remove_radius = control.nest("$radius.md", 3) },
				composer = {
					chip = { radius = chip },
					option = { radius = option, key_radius = control.nest(option, "$space.2") },
					tray = { row_radius = tray_row, thumb_radius = control.nest(tray_row, "$space.1") },
				},
			},
		}
	end)
end

return M
