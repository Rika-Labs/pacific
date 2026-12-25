# Writing a Pacific template

A template is a whole interface for Pacific, like a WordPress theme. It's a folder holding any part of Pacific's own Luau app: `app.luau`, `screens/`, `ds/`, `assets/`. Pacific runs its window from its own app with your template laid over it, so any file you leave out is Pacific's own. One template is in use at a time. Colours are separate: the person picks a theme, and it's worn over whichever template runs (see Colours and themes). Agents make and change templates through Pacific's MCP tools; this guide is the whole reference.

## Pacific's templates

Two come with Pacific, listed first on the Templates page, by Pacific:

- **Pacific v3** (id `pacific`), the default. One row of tabs over one card: the thread's own tab, then Files, terminals, pages and the rest you open beside it. A tab opens over the whole view. Up to four can share the screen (`screens/shell/panes.luau`): the split button, a tab let go over a side's half, or its menu puts them side by side, joined in the row, and a drag with ⌘ held (Ctrl elsewhere) switches two sides. Threads can sit side by side too: drag one from the sidebar (or a pane's head) to a thread's edge, up to 6 (`screens/shell/split.luau`).
- **Pacific v2** (id `pacific-v2`), the single-page layout from before Pacific v3: one thread at a time, no cards. It's a template like yours, laying 8 files over the default (`ui/templates/pacific-v2/` in Pacific's source). Pacific installs it and updates it with each version, and it can't be deleted.

To make one from either, `create_template` with `from` set to its id.

## How it runs

- The window runs from `<data>/templates/.live/`: Pacific's own files (`.pacific/`) with the template in use on top.
- Saving a file rewrites only what changed, and the window reloads **in place**. State is kept wherever both versions have the module.
- **Fallback, per file:** a file that fails (to load, to build, or later) is replaced by Pacific's own copy of that file alone. You get one notice, and `template_status` names it with its error. Save it again to retry.
- **Fallback, whole:** if your `app.luau` fails, the whole window goes back to Pacific's own and the template shows as broken.
- **The way back from any template:** View → Use Pacific v3 (in the menu bar, or the bar Pacific draws at the window's top on Linux and Windows), Revert on a preview's toast, holding ⌥ as Pacific opens, or launching it with `--pacific-template`. Each starts **safe mode**: Pacific's own interface runs whatever `.active` says, the terminals templates opened are closed, and it stays so across launches until the person picks a template on Pacific's Templates page. A template that crashes Pacific at launch twice in a row starts it too.

## Preview until the person keeps it

A template is Pacific's own code, so it can do anything Pacific can, but only once the person has **kept** it in Pacific's own window. Until then it runs as a **preview**: it draws as it likes, under a toast Pacific draws ("Previewing <name>", with Keep and Revert), and Pacific refuses what would run a program or carry what it reads out of the window. It can't run a program, use a plugin's powers or your account, load a page, open a link, make a request or show a remote picture, change plugins, templates or files through Pacific, delete a thread or a project, sign an agent out or remove its account, disconnect GitHub, or send to agents or answer for them. Everything it draws and its own pictures work as they will once kept. What it saves with `ui.persist` is held: it reads what's saved, and what it writes is saved only if the person keeps it. A preview isn't a sandbox: its code still runs as the app's, and reads what the app reads. Keeping it brings all of this back, without a relaunch.

- Every template you make or switch to with these tools starts as a preview. So does one installed signed by this device, and one changed since it was kept: what the person keeps is the template's files as they were, so an edit after that is a preview again until they keep it again.
- Keep opens Pacific's own sheet in a window of its own. Only that window records the decision, in Pacific's app data, never the engine's. No tool, IPC call or plugin can keep a template for the person.
- Pacific says when the template in use changed without the person choosing it there.

The line this holds is agents that reach Pacific only through its MCP tools, and agents in their usual sandboxes, which can't write Pacific's app data (`~/Library/Application Support/…` on macOS). Code running unsandboxed as the person, with their shell, is already the person: it can write any of their files, this record included, and no template rule stands in its way.
- **Out of date:** a template is out of date when it was made from another version of Pacific. `template_status` lists the files whose Pacific original has changed since you copied them. Compare yours with `.pacific/`'s.

## The folder

`create_template` copies all of Pacific's app into the new folder. Keep what you change and delete the rest to inherit Pacific's (smaller templates stay current as Pacific updates).

```
pacific-template.json    id, name, description, author, version, pacific_version
theme.luau             your template's own theme and values, as data (see Colours and themes)
app.luau               the root: the window, built from the rest
screens/shell/         the window: init.luau (its frame), sidebar.luau, title_bar.luau,
                       session_tabs.luau (the row of tabs), page.luau (the page and its cards),
                       panes.luau (the tabs that share the screen: where each side stands,
                       its edges, ⌘-drag and drops), tab_menu.luau (a tab's menu),
                       split.luau (which threads sit side by side), settings.luau
                       (Settings' list), route.luau (where it is), appearance.luau
screens/thread/          a thread: home.luau (a new thread), session.luau, composer.luau, store.luau
screens/files/         the files pane
screens/panel/         a thread's tabs: state.luau (which are open, and which are joined),
                       groups.luau (the rules of a split), and each kind's page
screens/settings/      Settings' pages
ds/                    the design system: tokens.luau (Pacific's tokens), themes/*.json
                       (colours, type, spacing, radii per theme), and every component
assets/                icons and art
```

`describe_app` lists every screen: its module (`@app/screens/shell/sidebar`), its file, what it draws, and the elements it names (`#id`, `.class`).

**Never a template's**, whatever it holds (Pacific's own is used): `screens/plugins/`, `screens/templates/`, `account/`, `.luaurc`, and the window where plugins are allowed. That way a template can never sign you in, allow a plugin, or hide how to switch back.

## The rules

Pacific's interface is written in zgx. A template that follows these stays fast, keeps people's place and survives updates.

1. **Values live in the theme.** Colours, type, spacing, radii and shadows are tokens (a raw colour doesn't follow the person's theme): `$text.primary`, `$space.3`, `$radius.lg`, and Pacific's own under `$pacific.…` (declared in `ds/tokens.luau`). Change the look through tokens first; every component follows. A value you only change goes in `theme.luau`'s `tokens` (see Colours and themes), not a copy of `ds/tokens.luau` or `ds/themes/*.json`, so you inherit the rest of those files as Pacific changes them. A deliberate raw value is `ui.raw(value, "why")`. `zgx lint` flags any other.
2. **Corners are concentric.** Anything inside a rounded box takes its radius less the inset between them, hover washes and selections included. `control.nest(outer, inset…)` in `ds/control.luau` works it out.
3. **Data changes in place.** A list is a keyed `ui.each` with its row as state (`function(item, i, row)`), so rows stay theirs as others come and go. A value that changes is read through a function or a state bound to its prop. `ui.presence`/`ui.switch` are for real swaps (loading, empty, one page to another), keyed by which kind shows, **never by data**: a key made from data rebuilds the part on every change, losing focus and scroll.
4. **Reloads are cheap and quiet.** A reload rebuilds nodes but keeps keyed state. Nothing should animate or call the engine just because a reload happened. An effect owns what it makes: a timer started in an effect stops when the effect runs again.
5. **Keep Pacific's element names.** Plugins place by `#id` and `.class` (`describe_elements`). The stable ones are `#sidebar`, `.session-row`, `#session-header`, `.message`, `#chat-composer`, `#new-chat-background`, `.file-row`, `.file-tab`, `.panel-tab` and the `.md-*` blocks. Keep them, with what they `provide`, wherever you redraw those parts, and plugins keep working on your template. A plugin aimed at one you dropped says "Not shown in this template".
6. **Every save must parse.** A file with a syntax error falls back to Pacific's. A broken `ds/` file can take whole screens with it. Write a file whole, then save.

## Colours and themes

The theme is the person's choice, not the template's. They pick one for light and one for dark on Pacific's Themes page (Settings → Themes: Pacific's built-in themes, VS Code themes they import, and each template's own), and it's worn over whichever template runs. So your template works with every theme, and no theme needs a template.

- **Draw with tokens** (rule 1). A theme sets every colour token (`$text.primary`, `$accent`, `$border`, `$pacific.window`, `$pacific.syntax.*` and the rest) through `ds/palettes`. A raw colour, `ui.raw` included, stays as written under every theme.
- **A theme of your own** goes in `theme.luau` at the template's root: `return { name = "Ink", dark = { … }, light = { … } }`, a palette for each scheme you have, in `ds/palettes`' shape: `background`, `raised`, `text`, `muted`, `faint`, `accent`, `danger`, `warning`, `success`, `syntax` (12 colours: comment, keyword, string, number, type, function, property, variable, punctuation, tag, attribute, invalid) and, if you like, `shell`, `card`, `terminal` and `ansi` (16). It must be data: a table of strings, numbers and tables, no code. Pacific reads it as data to list it on the Themes page as your template's theme.
- **Values of your own** go in the same file's `tokens`, in a theme file's `tokens` shape: nested tables or dotted keys, and a value can refer to other tokens (`"{text.secondary}"`, `"alpha({accent}, 0.2)"`). They're your template's shape, not its colours, so they're worn in both schemes over whichever theme the person chose. A `theme.luau` with only `tokens` adds no theme to the Themes page.

  ```lua
  return {
      tokens = {
          font = { sans = "System Font" },
          pacific = { menu = { blur = 24 } },
          ["pacific.dropdown.chip.ink"] = "{text.secondary}",
      },
  }
  ```
- **Themes of the person's own** are made with the theme tools (`create_theme`, docs/themes.md), not with a template.
- **It's a suggestion.** Your theme is worn for a scheme only while the person hasn't chosen one for that scheme. A theme with only `dark` fills only dark. Anyone can pick it on the Themes page and wear it with any template.
- A copied `ds/themes/pacific-{light,dark}.json` still sets the rest of the look (type, spacing, radii, glass), and its colours show wherever no theme is worn.

Pacific's built-in themes used to be templates (`theme-<key>`, colour-only). They aren't any more: a launch moves anyone on one to the default template with that theme chosen, and removes the folders Pacific wrote for them. A folder of yours under such an id is never touched.

## The loop

1. **`create_template { id, name, from? }`**: a copy of Pacific's app (or of another template). Its reply gives the folder, its files, a short map, and a link to this guide.
2. **`use_template { id }`**: the window switches to it, live, as a preview (see above): ask the person to keep it when it's ready, or before it needs what a preview can't do.
3. **Edit and save.** Each save shows at once in the window.
4. **`template_status { id }`**:
   - whether it's in use;
   - `root_error`: what broke `app.luau`, if anything;
   - `file_errors`: each file that fell back, with its error;
   - `out_of_date`: the files whose Pacific original changed;
   - how many files it has, and how many it inherits.
5. **Fix and save again.** A fallen-back file is retried as you save it.

`list_templates` shows them all with their status: ok, errors, out_of_date or broken. `delete_template` sets one aside. Pacific's own (`pacific`) can't be deleted.

## Three examples

### Restyle the sidebar's rows through tokens

A selected row in the sidebar is a flat surface (`ds/surface.luau`, `depth = "flat"`). Its fill is the token `pacific.selected.flat.bg`, and the gap between rows is `pacific.list.gap`. Set both in your template's `theme.luau` and every flat selection and list follows, under every theme:

```lua
-- theme.luau
return {
	tokens = {
		pacific = {
			list = { gap = 4 },                                -- was 2: rows breathe
			selected = { flat = { bg = "alpha({accent}, 0.18)" } }, -- an accent wash, not the neutral one
		},
	},
}
```

Keep only `theme.luau` in the template, plus `pacific-template.json`. Everything else inherits Pacific's, so it stays current. For more, copy `ds/sidebar.luau` too: its constants (row heights, paddings) are at the top. Keep `class = "session-row"` and its `provide = { session = … }` so plugins still find each row.

### Restyle the tabs, the split and the sidebar

These have values of their own, so a template changes them without a copy of any file. Set the ones you want in `theme.luau`'s `tokens`:

| Token (under `pacific.`) | What it is | Pacific's |
|---|---|---|
| `sidebar.bg`, `sidebar.edge` | the sidebar's fill and its edge | clear: the window's background shows |
| `tabs.height`, `tabs.width` | a tab's height and uniform width; the page makes room for a taller one | 32, 180 |
| `tabs.pad_left`, `tabs.pad_right` | the room before a tab's icon, and after its × | 10, 6 |
| `tabs.label` | fallback max text width where a tab isn't fixed-width | 160 |
| `tabs.radius` | a tab's corners | `{radius.lg}` |
| `tabs.corner` | the curve where the tab showing meets its page | 10 |
| `tabs.group.bg`, `tabs.group.edge`, `tabs.group.divider` | the tray round tabs that share the screen, its edge, and the line between two | `{hover}`, clear, `{border.strong}` |
| `tabs.group.inset`, `tabs.group.dim` | the tray's room round the tab in front, and how much a joined tab with no room on screen shows (0 to 1) | 2, 0.6 |
| `inset.radius`, `inset.edge`, `inset.focus_edge` | a side's corners, its edge, and the edge of the one in use in a split | `{radius.xl}`, clear, clear |
| `inset.gap` | the room between two sides | 4 |
| `inset.drop`, `inset.drop_edge` | where a tab or a side would land | the accent, faint |
| `island.bar_gap` | the uniform gap between the top-left sidebar controls (toggle, New thread, Search, view options) | 5 |
| `menu.popover_shadow` | the shadow on anchored popovers and menus (compact non-zero CSS shadow on macOS so AppKit doesn't draw a native window rim border and doesn't clamp popovers below top-bar triggers) | `0 10 14 0 #00000052` (dark) / `0 8 14 0 #0000001c` (light) on macOS, `{pacific.menu.shadow}` elsewhere |

```lua
-- theme.luau: taller tabs, and a sidebar of its own colour
return {
	tokens = {
		pacific = {
			tabs = { height = 38, pad_left = 14, pad_right = 10 },
			sidebar = { bg = "alpha({accent}, 0.08)", edge = "{border.subtle}" },
		},
	},
}
```

A theme (colours only) can give the sidebar a colour as well: `sidebar` in its palette (docs/themes.md). To change how the tabs or the split work, not only how they look, copy `session_tabs.luau`, `panes.luau` or `page.luau` from `screens/shell/`.

### Replace the new-thread page

`screens/thread/home.luau` is what shows under the composer on a new thread. Keep its `id`, its `hook` and its slot (plugins put greetings there) and its file drop (dropping a file on it attaches it):

```lua
-- screens/thread/home.luau
local shared = require("@app/screens/thread/shared")

local function Home(): Node
	local zone = shared.drop_zone("home")
	return ui.column {
		id = "thread-home",
		hook = "thread.home",
		w_full = true,
		h_full = true,
		min_h = 0,
		items = "center",
		justify = "center",
		gap = "$space.3",
		on_file_hover = zone.on_file_hover,
		on_file_drop = zone.on_file_drop,
		drop_when = zone.drop_when,
		on_drag_over = zone.on_drag_over,
		on_drag_leave = zone.on_drag_leave,
		on_drop = zone.on_drop,
		ui.text { "What are we building?", text_size = "$font.size.xl", weight = "$font.weight.semibold", color = "$text.primary" },
		ui.text { "Ask anything. Drop files to attach them.", color = "$text.tertiary" },
		ui.slot("thread.home", { w_full = true, items = "center", gap = "$space.3", mb = "$space.8" }),
	}
end

return Home
```

Save it with the template in use, and the next new thread shows it. If it fails, Pacific's own page shows in its place and `template_status` says why.

## Sharing

`export_template { id, path }` saves a template as one `.pacific-template` file, signed with this device's key (the person's Pacific account vouches for it, as for their plugins). It holds the template's own files and its `preview.png`; the files no template may replace (`screens/plugins/`, `screens/templates/`, `account/`, `.luaurc`) are left out.

`import_template { path }` checks the signature over every file before anything is written; an unsigned or changed package is refused. One signed on this device installs at once, as a preview until the person keeps it. Anyone else's waits for the person: a template runs as Pacific's own code with all its powers, so they allow it in Pacific's own consent window, which shows who signed it. No tool can allow it for them; the reply says `needs_consent`. Protected files in a package are never installed (`ignored` names them). Once installed, `list_templates` shows it with `imported.author`.

A template installed from a link is checked there for a newer version, signed by the same key. Only a later version is taken. One whose files differ from what's installed (anything but its `preview.png`) waits in Pacific's consent window like a new import, and replaces the installed one only once the person allows it there.
