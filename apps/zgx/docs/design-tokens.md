# Desktop design tokens

The [measured Capy reference](design-tokens.json) lists all 543 variables. The 111 palette entries have direct equivalents in the built-in [dark](../ui/ds/themes/pacific-dark.json) and [light](../ui/ds/themes/pacific-light.json) themes. Both layouts inherit those files. [Default](../ui/ds/tokens.luau) and [Pacific v2](../ui/templates/pacific-v2/ds/tokens.luau) supply the component roles.

## Reading the reference

Each entry records the CSS variable, its measured custom dark value, any light override and any source formula. An absent light value inherits the dark value. The mapping names a resolved desktop token or the nearest native role. CSS aliases sometimes have different fallback behavior in light mode. Use the Palette group for exact color values. The desktop uses the measured sRGB colors directly, including the alpha byte in `#rrggbbaa`.

| Group | Count | How to use it |
| --- | ---: | --- |
| Palette | 111 | Look up a color role, including surface states, syntax diff colors, controls and chart series. |
| Type | 60 | Use the named weight, size and line tokens. The renderer handles installed fonts and glyph fallback. |
| Sizing | 104 | Use logical points for pixels and a 16-point root for rem values. Let the window supply safe areas. |
| Effects | 39 | Use milliseconds, cubic Bézier curves and ordered shadow layers. The renderer accepts inset shadows on a separate property. |
| Aliases | 66 | Follow the mapping to the underlying palette role. |
| Scoped | 163 | Follow the component's token references and measure available space at layout time. |

A mapping with several tokens separated by ` / ` lists the inputs to a component state. A mapping starting with `local /` identifies an implementation detail such as a layout calculation, CSS feature, graphic or animation. Captured widths, scroll positions, stacking order and gradient formulas are reference data. For example, the measured sidebar width describes one window. Hardcoding it would defeat resizing. `Embedded SVG` marks a graphic supplied by the native icon set. Spurious light values on CSS flags and safe areas are retained for traceability and ignored in layout.

## Applying the roles

Use `$pacific.window` for chrome, `$surface.base` for panels, `$surface.raised` for cards, `$surface.sunken` for fields and `$surface.overlay` for popovers. The deeper page background is `$pacific.canvas`. The default frosted and solid paths both use opaque measured fills. The palette adapter retains translucent washes for imported and user-created themes. Accent, font and text-size preferences continue to apply in the window scope.

| Role | Desktop tokens | Values |
| --- | --- | --- |
| Hairlines | `border.width` or `pacific.hairline` with `border.subtle`, `border`, `border.strong` | 0.5 pt, white at 8%, 12%, 16% in dark and black at 8%, 11%, 15% in light |
| Families | `font.sans`, `font.mono` | [Inter](https://github.com/google/fonts/tree/dbfdcd6cf817c18d0ea706577a40d9c490f2d821/ofl/inter) and [Geist Mono](https://github.com/vercel/geist-font) |
| Weights | `font.weight.regular`, `medium`, `semibold`, `bold` | 450, 500, 560, 700 |
| Sizes | `font.size.xs` through `font.size.xxxl` | 11, 12, 13, 14, 18, 22, 26 pt |
| Body and prose | `font.size.md` / `font.line.md`, `pacific.prose.size` / `pacific.prose.line` | 13 / 16.25 and 13 / 19.5 pt |
| Spacing | `space.1` through `space.8` | 4, 8, 12, 16, 24, 32, 48, 64 pt |
| Button, card, panel | `radius.md`, `radius.lg`, `radius.xl` | 6, 8, 12 pt. An inset panel follows smaller native window corners. |
| Controls | `control.height.xs`, `control.height.sm`, `control.height`, `control.height.lg` | 24, 28, 32, 44 pt |
| Glyphs | `icon.size.xs`, `sm`, `md`, `lg` | 12, 14, 16, 18 pt |
| Shadows | `shadow.sm`, `md`, `lg`, `composer`, `sheet` | Plate, card, overlay, composer and sheet |
| Transitions | `motion.duration.fast`, `normal`, `slow`, `slower` | 150, 200, 300, 500 ms. Respect the system and app motion preferences. |

The [theme tests](../src/themes.rs) switch schemes and inspect values returned by `ui.theme.get` after the registered theme has settled. They check the full palette against this reference, including when the library supplies Pacific's built-in variants. To change a template's own values, use its [theme overrides](templates.md) so the template keeps receiving new shared roles.
