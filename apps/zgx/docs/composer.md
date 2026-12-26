# Composer

The compact and expanded composers use the same `ds.Composer` component and
retain the same textarea while changing mode. The component owns text sizing
and internal geometry; the thread screen owns placement on the page. Main-thread,
side-thread and v2 consumers share the sizing contract.

## Structure and ownership

| Module | Responsibility |
| --- | --- |
| [`ds/composer.luau`](../ui/ds/composer.luau) | Assemble the editor, controls, metadata and trays. Publish sizes. |
| [`ds/composer_metrics.luau`](../ui/ds/composer_metrics.luau) | Adapt the editor's natural text metrics into coherent, revisioned samples. |
| [`ds/composer_layout.luau`](../ui/ds/composer_layout.luau) | Calculate the complete target geometry and explicit text-expansion history. |
| [`ds/composer_motion.luau`](../ui/ds/composer_motion.luau) | Present one geometry snapshot per animation frame and handle interruption/snap. |
| [`screens/thread/composer.luau`](../ui/screens/thread/composer.luau) | Bind session state and place the main composer; retain the model-picker anchor and animate new-thread sends. |
| [`screens/thread/composer_place.luau`](../ui/screens/thread/composer_place.luau) | Calculate page-placement offsets from published sizes. |
| [`screens/thread/dock.luau`](../ui/screens/thread/dock.luau) | Dock at the page's foot and calculate transcript clearance. |
| [`screens/thread/lane_tab.luau`](../ui/screens/thread/lane_tab.luau) | Bind a side thread and publish its presented composer height. |

The editor reports metrics to the layout controller. The controller publishes
one frame at a time for page placement and transcript clearance.

## Modes and visible layout

New Thread centers the 712-point column five percent of the page height above
the midpoint, with 24-point gutters. The 32-point row above the card selects
the project, device and branch. Setup appends an editable prompt to the draft.
The card groups Attach, Access (including Plan) and Model on the left. Voice
input occupies the right edge while empty. Adding text or attachments reveals
Send and leaves the microphone available. The default background uses an
ordered dither of [Hokusai’s public-domain print at The Met](https://www.metmuseum.org/art/collection/search/45434).
User images and wallpaper plugins take precedence.

A session docks at the bottom, with 16-point minimum gutters and a maximum
width of 896 points. In compact mode the editor occupies the line to the left
of the actions. A transparent 30-point metadata row below the card holds the
model, effort, reported usage, machine, configuration and context budget.
The machine menu retains project, checkout and cloud details. Side threads
keep the editable location picker until their first message.

Text exceeding compact capacity or containing a newline expands the editor.
New Thread, attachments, an active question and dictation force expansion.
The measured header sits above the same textarea. Text beyond the viewport
scrolls inside the native editor, which owns caret reveal and IME composition.
A press on blank composer space focuses the draft.

The pure `Layout.calculate(input, previous_text_expanded)` receives available
width, the last text sample, measured controls and header, and mode flags. It returns mode, natural/limited surface height, text rectangle,
control anchors and the next text-expansion decision. It reads no
UI state or time and does not mutate its inputs or hidden history.

The current geometry constants are local logical points:

| Constraint | Value |
| --- | ---: |
| Compact card | 45.6 |
| Text size / line height | 14 / 16.8, minimum 22 with inline chips |
| Expanded text insets | 12 on each side |
| Editor box including 4-point padding | 64–224 |
| Expanded text viewport | 56–216 |
| Card padding / gap / control height | 8 / 8 / 28 |
| Text-contraction hysteresis | 32 |

The expanded card starts at 116 points and grows to 276 before adding any
measured header or deck. The borderless card reserves 44 points below the
editor for the control row, gap and bottom padding. The layout computes
`natural_height` before clamping the text box.

Text expansion uses hysteresis: compact text expands above its capacity and
an expanded draft contracts only at or below capacity minus 32 points. The
previous decision is an explicit input. Forced expansion does not overwrite
text history. Unknown width preserves that history; with known width but no
sample, the previous text decision supplies the fallback. The view commits the
next decision and target geometry together in a batch.

## Text metrics

`Metrics.use { value, width, editor, keep?, estimate? }` returns a computed
`result` and a read-only `sample` state (the size alone: unwrapped width,
wrapped height, line height), and creates no measurement nodes. Geometry follows
the sample without subscribing to request/readiness-only changes: a new
revision of an equal size wakes no layout. The visible
textarea supplies
`Element:text_metrics(content_width)` (Rust: `EditorHandle::text_metrics`).
It uses the editor's plain/rich shaping, spans, fonts and fallback, includes a
final empty line and displayed IME composition, and excludes placeholder,
padding, border and gutter.

The requested expanded content width is the card width minus both 12-point insets. It does not follow the animated textarea's insets,
height or scroll, avoiding feedback from an intermediate viewport into the
next target geometry.

| Result field | Meaning |
| --- | --- |
| `revision`, `width` | Current request generation and expanded content width. |
| `status` | `pending` before any sample, `stale` while retaining an older sample, `ready` for the current request. |
| `sample.unwrapped_width` | Natural width used for the compact-mode decision. |
| `sample.wrapped_height`, `sample.line_height` | Natural wrapped height at the requested width and base line height. |
| `sample.width`, `sample.revision` | Width and request generation represented by the complete sample. |

Requests follow draft, theme and settled editor metrics, including
uncommitted IME. They follow width only while the widest line doesn't fit the
requested width: a draft that fits measures the same at any width it fits, so
a pane resized asks nothing of it. A width-only query publishes immediately when the mounted
editor, draft, theme and native metric revision match the last acknowledged
request. Mount generations distinguish editor replacement from fresh userdata
wrappers. Other requests retain deferred publication, checking request and
editor revisions; replacement or unmount cancels obsolete callbacks. Width and height publish
together. Zero width of measured text is valid for an empty draft, not an
initialization sentinel; an unknown/non-positive available width cannot
publish a fresh sample.

With `keep`, the last complete sample survives reload but starts stale until
revalidated against the mounted editor. Layout retains the last sample while
waiting; before the first sample it uses its explicit geometry fallback.
The persistence namespaces are `editor_text_metrics` and `editor_text_size`.

`estimate(text, line_height)` stands in for the exact query where the caller
knows the answer can't change its layout. The composer passes
`Layout.estimate`: a draft with enough hard lines to fill the text box to its
cap at the last measured line height has a newline (forced open, its unwrapped
width unused) and is capped whatever it wraps to, so it is not measured again.
Finding that out looks for at most a dozen newlines. An estimate is used only
for the editor, theme and resolved composer line height of the last exact
measure; a repeated equal estimate is the same request and publishes nothing.

Framework metrics are exact. The first query per revision/width visits all
hard lines twice, past the editor's 4,096-line span cache; unchanged queries
are constant-time. A full-document query after each edit cost a 5,000-line
draft about 10,000 script calls (its highlighting) and 47 ms a keystroke,
which is why long drafts are estimated. Focus,
selection, scroll, caret blink and viewport size alone do not change the
metric revision. The API is supplied by the immutable ZGX revision pinned in
[`Cargo.toml`](../Cargo.toml), from `zeronsh/zgx` main (zgx#2148).

## Geometry transitions and context changes

One controller keeps origin, destination and progress. The `out(3)` animation
takes 220 ms, or 128 ms for a collapsing header. Every view binding derives from the same presented snapshot. A changed
destination cancels the previous animation and starts from the geometry
currently presented. An unchanged visual destination retains progress, even
if natural height above the cap or other metadata changes. The view publishes
a new target only when a field it binds or the motion reads changes
(`Layout.same_target`): the pill's and text's widths, which layout applies
itself, and the natural height past the cap don't, so resizing a pane runs no
motion, frame or binding.
View bindings share a projection of the complete presented snapshot, so changes
to width or measurement metadata alone do not wake unchanged controls/insets.

Both modes keep the same left inset. The right edge of the clip opens as
the draft rises above the trailing actions. `Motion.editor_width` holds the
destination wrapping width during the transition so the text wraps once.
Once settled the textarea follows the layout width.

A separate animated clip surrounds the naturally measured header. Its
height never feeds back into header measurement. `Motion.clip_height`
reveals up to two lines during expansion so a newline can immediately show
the caret on the second line. `Motion.editor_height` holds at least the
growing destination and pending frame-0 edit height (`metrics.pending`) before
settling back to `shown.text.height`. Single-line growth while already expanded
settles immediately on frame 0 (backed by synchronous live-edit metrics when
the mounted editor has already advanced its native revision) so neither line 1
at the top nor the new line's caret at the bottom is clipped. Combined with
updating `pill_w` from `pill.width` before editors refresh on resize, caret
reveal never scrolls and clips the top line off-screen mid-resize. These
transitions retain the textarea, draft, focus and selection, and do not write
editor scroll.

Reduced motion cancels animation and snaps to the destination. A context change
also snaps, holding that policy until the current metrics are ready and the pill
has been laid out at its target height. A deferred acknowledgement verifies
context, revision and destination before ending settlement. Page placement uses
the same context acknowledgement. Cleanup cancels animation/acknowledgement;
obsolete generations cannot update a replacement controller.

## Published sizes and page placement

`Composer.on_sizes` reports:

| Field | Meaning |
| --- | --- |
| `rest` | Surface height calculated with no draft/cargo/question/dictation, retaining the forced expanded flag, plus the location or metadata row and measured deck. |
| `target` | Target surface height plus the location or metadata row and measured deck. |
| `presented` | Actual laid-out root height, including both the row and deck. |
| `active` | Whether the internal geometry transition is running. |
| `ready` | Current metrics are valid and the pill is laid out at target height. |
| `settling`, `context` | Context snap status and the generation the snapshot belongs to. |

A new thread stands near the page's middle, under the title bar. Its top is based
on `rest`, so typing grows the composer downward without moving that top. If
the presented box would overflow the page's foot, placement lifts it by the
required amount. A session anchors at the bottom with the dock's 8-point gap.
The main thread publishes presented height through `shared.dock_h`; side threads'
`Dock.Dock` publishes their laid-out height for their transcript clearance (they
take no `on_sizes`). `on_sizes` is called only when one of its fields changes.

While a new thread's model picker is open, a height compensation keeps its chip
and picker anchored. Closing the picker releases that compensation with a
260 ms `out(3)` animation. Sending from a new thread deliberately glides to the
session dock with the same duration, and the composer eases from its new-thread
form to its docked one on the way (no snap). The send records the session it
opens, so both effects that see the move (the page mode's and the routed
thread's) know it for a send whichever runs first. Other route/split-context changes snap;
reduced motion snaps these page movements too. Sidebar/page resizing follows
layout. The rest height and context settlement use no fixed waiting window.

## Verification and visual diagnostics

Run from the repository root:

```sh
cargo test --locked --manifest-path apps/zgx/Cargo.toml --bin pacific-zgx composer
cargo test --locked --manifest-path apps/zgx/Cargo.toml --bin pacific-zgx pacific_v2
```

The tests cover mode boundaries, headers, metrics/IME, interruption, context
revisions, cleanup, editor identity/focus/selection, max-height scrolling,
dictation layout, theme/transparency and logical resize/zoom reflow. Route-motion
checks compare against a second, reduced-motion shell. Set
`PACIFIC_ZGX_COMPOSER_TRACE=1` and use `-- --nocapture` to retain per-frame traces.

For a local visual check, build the development binary (beta omits the fixture
CLI) and run the isolated composer preview:

```sh
cargo build --locked --manifest-path apps/zgx/Cargo.toml --bin pacific-zgx
python3 apps/zgx/scripts/composer_frames.py --binary apps/zgx/target/debug/pacific-zgx --output .personal/composer/normal
python3 apps/zgx/scripts/composer_frames.py --binary apps/zgx/target/debug/pacific-zgx --output .personal/composer/damage --damage-check
```

The Linux runner needs Python, Xvfb, xdotool and ffmpeg. It records real frames,
input timing, text-region ink counts and partial/full repaint diagnostics.
The region check can detect whole-region disappearance but can miss local
clipping or missing glyphs. Diagnostic repaints alter timing, so always retain
a separate normal run. On macOS, compare native caret behavior separately with
`ZGX_NATIVE_CARET=0`; record build/platform, window size, zoom, theme,
transparency, display scale/refresh rate and the exact input sequence.

The reported intermittent glitch has not been established as reproduced or
fixed. Headless geometry and Linux captures do not verify macOS/Windows
presentation, native IME or device-scale rendering. Existing broader-suite
failures should be assessed separately from these composer checks.
