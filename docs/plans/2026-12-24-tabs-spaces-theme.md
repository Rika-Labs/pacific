# Tabs, split screen, the sidebar and spaces: everything asked for on 2026-12-24

This is the whole list, in one place. Each line is ticked once it works and has a test. Lines marked *(tests only)* were
not tried by hand in the running app; the rest were.

The rule over all of it: it is the **default Pacific look**, and every part of it can be overridden. Colours and sizes are
theme tokens (a theme can change them), and the layout is ordinary interface code (a template can rewrite it).

## 1. Tabs

- [x] More room inside every tab. The icon must not sit tight against the tab's top or side.
- [x] **One row of tabs.** Splitting the screen never moves a tab to the other side of the window. (Today there are two
      rows, one over each side, and tabs jump between them.)
- [x] Clicking a tab shows it over the whole width. Clicking a tab that is in a split shows that split, with that side
      active.
- [x] The `+` stays right after the last tab.

## 2. Split screen, the way Whorl 2.0 does it

Whorl's code: `apps/web/src/tabs/` (`core/split.domain.ts`, `core/strip.domain.ts`, `state.domain.ts`),
`platform/ui/src/navigation/panes.view.ts`, `platform/ui/src/actions/swap.domain.ts`.

- [x] **Several tabs share the screen**, up to four in one split. The thread is a tab like the others.
- [x] Tabs that are split together are **joined into one group** in the row, in the same order as they are on screen.
- [x] There can be more than one group. A tab is in one group at most.
- [x] When the window is too narrow for all of a group, as many as fit are shown, always with the active one among them. The
      others are dimmed in the row, and clicking one slides to it. *(tests only)*
- [x] **⌘-drag anything to the left or right.** Hold ⌘ and drag a side of the screen onto another to switch their places. *(tests only)*
- [x] Drag a tab down onto the left or right half of a side to put it there. This is also how a split starts.
- [x] The edge between two sides resizes them. Double-click makes them equal *(the double-click: tests only)*.
- [x] The split button splits the active tab with the last one used, and pressing it again goes back to one tab.
- [x] A tab's menu has: split with the active tab, take out of the split, switch sides, move left, move right.
- [x] Closing a tab that is in a split leaves the rest of the split as it was.

## 3. Top of the sidebar

- [x] New thread is an icon beside the sidebar icon, not a row.
- [x] Search is an icon beside it, not a row.
- [x] No back and forward buttons.
- [x] The three-dots menu opens right at its button. The far-away menu in the screenshot couldn't be made to happen again,
      in the old version or the new one, so its cause isn't known. A test holds it to the button.

## 4. The sidebar's colour

- [x] The sidebar has the window's background colour, as in Amp. Only the tabs and what they show are the lighter card.
- [x] It is in the default Pacific theme, light and dark, see-through and solid.

## 5. Files

- [x] The sidebar button in a file works, in full view and in a split.
- [x] Clicking the breadcrumbs brings the file tree back, at the folder clicked.
- [x] There is always a way out of a file.

## 6. Spaces

- [x] **A space speaks first.** Creating one starts its thread straight away, and it posts a short opening message. You don't
      have to write anything.
- [x] **A space replies or stays silent.** It has a `reply` tool, and only what it sends with it is shown as a message. Its
      thoughts, notes, and tool calls are hidden from the transcript. It has `stay_silent` for when there is nothing to say.
- [x] A question from a person always gets an answer, even if the agent forgets the tool.
- [x] A silent turn doesn't notify anyone, mark the space unread or change its preview. *(tests only)*
- [x] The same on the phone. *(tests only)*

## 7. Overridable

- [x] Every new colour and size is a token with a name, listed in the theme docs: the sidebar's background and edge, a tab's
      height, corner and inner room, the group's background and edge, the gap between sides.
- [x] A theme that sets one of them changes it in the running app. *(tests only)*
- [x] A template can replace the tabs, the sidebar and the split without touching the engine.
- [x] The Pacific v2 template keeps working.

## 8. Before it's called done

- [x] Tried in the real app with the person's own saved settings: light and dark, see-through and solid, narrow and wide,
      sidebar open and shut.
- [x] Tests for each rule above, and the old suites still pass, apart from the tests that wait for macOS to report a file
      change: those come late on this Mac, and fail without this work too.
- [x] The app on this Mac is updated.

## Follow-up polish (2026-12-24, 8:40 PM)

- [x] Spaces hide all thoughts/reasoning, notes, and tool calls in the transcript (desktop and mobile), showing only `reply` messages (plus visuals/images and errors) and nothing for `stay_silent` turns.
- [x] Top-left sidebar controls (Toggle sidebar, New thread, Search, Sidebar view options) use matched optical icon sizes/stroke weights and one uniform gap (`pacific.island.bar_gap`).
- [x] All tabs keep a uniform fixed width (`pacific.tabs.width`, default 180 pt) regardless of title length.
- [x] Anchored menu popovers (`+` New Tab, `…` Sidebar view options, etc.) use `pacific.menu.popover_shadow` (compact non-zero CSS shadow on macOS so `window_shadow()` stays off — avoiding the macOS 26 window rim border — while keeping upward shadow expansion well below top-bar triggers so AppKit never clamps popovers down).
- [x] Active tabs, split panes, and split tab-group trays have no border by default (`pacific.inset.edge`, `pacific.inset.focus_edge`, `pacific.tabs.group.edge` default to transparent while remaining overridable by themes and templates).
- [x] Spaces never show a `"Combobulating…"` / `"Thinking…"` / working status line on desktop or mobile; instead Spaces have a `react` tool (accepting any Unicode emoji) that attaches emoji reaction pills directly to messages in the CRDT and renders them on desktop and mobile.
- [x] Mobile (iOS and Android) uses a calmer palette, names Threads and Spaces everywhere, opens directly onto a calm New Thread screen with a slide-over Threads & Spaces drawer, and strictly separates Spaces (+ Space creation) from Threads.

## Already done and installed earlier today

Spaces with their own instructions, goal and overview. "Threads" everywhere instead of "chats". Tabs attached to the page.
No top bar, no right sidebar, no Pull requests page. Plans open in a whole tab. iPhone and Mac builds.
