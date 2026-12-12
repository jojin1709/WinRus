# WinRus design tokens (kernel UI)

Source of truth for colours, type and spacing in the kernel UI
(`kernel/src/wm.rs`, `kernel/src/display.rs`), distilled from the
installed design skills (`frontend-design`, `ui-ux-pro-max` — see
`SKILLS-SOURCES.md`) and the project's own constraints (software
framebuffer, cached TrueType glyphs, dirty-rect presents).

Design intent (frontend-design): the subject is a night-lake
desktop — deep blue glass over the owner's artwork. One memorable
element (the wallpaper + glass), everything else quiet, aligned,
and legible. No decorative chrome that doesn't carry information.

## Colour palette

| Token | Value | Used for |
|---|---|---|
| `night-950` | `#070D1A` | page/deep background |
| `night-900` | `#0B1424` | panel backgrounds (base) |
| `night-800` | `#101826` | start-menu / popup glass base |
| `lake-500` | `#38BDF8` | links, focus, info accents |
| `lake-600` | `#2563EB` | primary action gradients |
| `amber-400` | `#FFB042` | selection, today highlight, focus rings |
| `paper` | `#F0F4FF` | primary text |
| `dim` | `#AAB6CD` | secondary text (≥7:1 on night-900) |
| `client-bg` | `#181C26` | window client surface |
| `taskbar` | `#101622` @ α232 | taskbar glass |
| `border-active` | `#5A8CDC` | focused window frame |
| `border-idle` | `#464A54` | unfocused window frame |
| `ok-green` | `#78FFBE` | status/mounted indicators |
| `danger` | `#C85448` | destructive/close |
| `mint` | `#78FFBE` | success accents (About/Clock icons) |

Contrast rules (ui-ux-pro-max priority 1): body text must meet
WCAG AA 4.5:1 on its surface — `paper` and `dim` on `client-bg` /
`night-900` both pass with wide margins. Never put `dim` text on
glass over bright wallpaper without the glass alpha (≥218) behind it.

## Typography

- UI font: **Noto Sans** (embedded, OFL). Mono grid: **JetBrains Mono**
  (embedded, OFL).
- Type scale (rasterized px): caption/labels 15, body/titles 18,
  display 24, clock numerals 54. (Historical `scale` args map:
  1→15, 2→18, 3→24, 4→30, 6→54.)
- Console grids: JetBrains Mono 15px, real advance 9px →
  cell pitch **10×16** (no artificial letter-spacing).
- Line length in windows stays under ~80 characters; body line
  height ≈ 1.4–1.6 × font size.

## Spacing & shape

- Base unit 2px; common steps 4 / 8 / 12 / 16 / 24 / 32.
- Window frame radius 10, buttons/panels 6–12, tiles 10.
- Title bar 30px, taskbar 40px, menu rows 34px + 4px gap,
  toolbar buttons 82×26 on an 88px pitch, sidebar rows 26–28px.
- One soft shadow per floating surface (offset 8–10px, α90 black);
  no other decoration shadows.

## Motion & feedback

- Hover/focus changes are instant but **visible** (highlight fill);
  drags coalesce recomposes (≥3px steps) so motion feels direct.
- No non-triggered animation. Reduced-motion is inherent (the
  kernel UI has no ambient motion).

## Iconography

- One original icon set drawn with primitives (rounded tiles,
  folder/page/disc glyphs); no emoji. Desktop icons: 56px glass
  tile, bold shadowed label beneath.
