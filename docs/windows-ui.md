# Windows UI behavior

The Rust popup and tray renderer preserve layout and rendering choices from
v1. The earlier implementation at `7352034477f348d2163366d5dfba25d43e1df500`
used Tk for the popup and Pillow with TrueType fonts for the tray text.

## Icon pixels

The renderers return row-major, straight (non-premultiplied) RGBA8. The SVG
renderer demultiplies pixels before copying them, and text rendering stores
the selected RGB with coverage in the alpha channel. Keep that representation
when passing pixels to the tray or uploading the popup logo. See
[icon rendering](../packages/widget-common/src/icons.rs), the
[tray shell](../packages/widget-common/src/app.rs) and the
[popup](../packages/widget-common/src/popup.rs).

## Tray text measurement and placement

The tray text port follows the old Pillow `textbbox` measurement and
centering. The Rust layout starts its bounds at the pen origin, includes the
baseline and horizontal advances, and rounds outline bounds and advances to
approximate the earlier FreeType grid fitting. Preserve those inputs to the
font fit and centering. See
[tray text layout](../packages/widget-common/src/icons.rs).

Rasterization snaps the centered pen to whole pixels using `floor(x + 0.5)`
and `ceil(y - 0.5)` for the unsnapped coordinates in the downward screen
coordinate system. It also clips rows above the cutoff derived by truncating
the ascender-relative origin, carrying over the vertical crop from the
legacy text render. Keep snapping and clipping together to preserve the
glyph placement. See [tray text rendering](../packages/widget-common/src/icons.rs).

## Popup lifecycle and position

The tray shell posts open requests to its Windows message loop. That UI
thread calls `run_popup` and waits for it to return before handling another
open request. The popup publishes its context in the shared slot while open
and clears it on return. See the
[tray message loop](../packages/widget-common/src/app.rs) and the
[popup lifecycle](../packages/widget-common/src/popup.rs).

The popup opens off-screen to fit its contents before it moves into place
and takes focus. Its first position uses the primary monitor with offsets of
20 on the right and 60 at the bottom in 96-DPI units. Resizing keeps the
left and bottom edges where the current monitor work area allows it.
The work area bounds the width and height at the current DPI, including
after dragging to another monitor. Long labels are elided. When the body
exceeds the available height, it scrolls by wheel or by dragging the
scrollbar in the right padding while the title bar stays fixed. Content
that fits uses the original spacing and has no scrollbar. See the
[popup layout](../packages/widget-common/src/popup.rs).

A limit with no reset date omits its reset row and spacing. The tray tooltip
includes a reset footer when the primary window has a reset date. When a
valid response contains no windows, the popup displays
`No usage limits reported.` followed by available details and the update
time. The tray tooltip displays the same status, and the icon uses a neutral
dash. See [provider integration](provider-integration.md#usage-limits-and-session-changes).

## Popup spacing, fonts and progress

Label measurement and painting share the same 3-point inset per side,
carried over from the Tk label spacing. The theme keeps font sizes in
typographic points, and the popup converts them with `96 / 72`. Keep the
inset in both measurement and painting and preserve the font units. See
the [theme font sizes](../packages/widget-common/src/theme.rs) and
[popup label layout](../packages/widget-common/src/popup.rs).

The progress track carries over the Tk pill dimensions of 320 by 10. The
fill is at least 10 points wide for any positive clamped utilization, keeping
the rounded ends visible even at low usage. Zero renders the track alone.
See [progress painting](../packages/widget-common/src/popup.rs).

## Tray promotion

The tray shell starts promotion on a background thread after creating the
tray icon and its notification window. Promotion retries while the matching
tray entry is unavailable and stops once it finds one. Failures are handled
locally without interrupting the tray UI. A successful promotion write allows
the app to save an executable-path marker. A matching marker skips the work
on later launches, and a different executable path can be promoted again.
See the [tray startup](../packages/widget-common/src/app.rs) and
[promotion worker](../packages/widget-common/src/promote.rs).
