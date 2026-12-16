# spectrum_view

The spectrum in Cover view: one `SpectrumView` entity, held by `CoverModeView`, that reads the
active target's `SignalTap`, runs `spectrum::Analyzer` once per frame and paints one of four
styles into whatever box the cover view gives it. Also its group of settings.

Not here: the analysis itself (`spectrum/src/doc.md`), the tap and its latency
(`audio_output/src/doc.md`, "Signal tap"), where the box sits in the cover stack and how
big it is (`pawse/src/doc.md`, "Cover mode and backdrop"), the toggle under Full
screen (`main_view.rs`, `pawse/src/doc.md`, "Main view").

## Files

- `mod.rs` — `SpectrumView`: frame loop, tap hand-over, latency refresh, settings, hover;
  `placement` (overlay on the cover, block in the stack or strip along the view's bottom,
  each with its gap and height range) and the layout constants the cover view uses.
- `paint.rs` — the four styles drawn with paths, quads and shaped lines; label formatting.
- `settings.rs` — `settings_group`: Style, Tilt, Smoothing, Frame rate; Appearance shows
  it right under Cover view.

## Frame loop

- `set_wanted(true)` starts a task that calls `tick` and sleeps what it returns: to the
  next `frame_grid` tick while anything moves (`FASTEST`, `FAST` or `SLOW` by the Frame
  rate setting, `SLOWEST` with reduce motion), 250 ms when the tap has nothing new and the
  analyzer has settled. Karaoke wakes on the same `SLOW` ticks, so at 30 fps their frames
  coincide instead of adding up, and at 60 or 120 every karaoke frame is a spectrum frame;
  position ticks and the lyrics autoscroll animation still draw frames of their own. The
  ballistics run on the measured `dt`, so the curve moves at the same speed at any rate.
- An unfocused window takes `FAST` instead of `FASTEST`, matching the rest of the window:
  gpui's unfocused cap (`main.rs`) throttles only `on_next_frame` requests, never a timer's
  notify. Render records `is_window_active`; an activation change refreshes the window,
  so the record follows even a settled spectrum.
- The ticks are timers, not the display link: a frame is drawn on the first refresh after
  its notify, so 120 fps shows only on a 120 Hz screen and on a 60 Hz one costs double for
  nothing.
- The settled poll does not notify, so a paused track costs no frames; "settled" ignores
  peaks and zone levels for the styles that do not draw them. `set_wanted(false)` drops
  the task, deactivates the tap and resets the curve.
- Every notify redraws the window from the root down to this view: the main view, the
  cover view and the spectrum render each frame, while the cached header, footer, lyrics
  and queue panels are replayed (`pawse/src/doc.md`, "Cached blocks"). gpui has no visibility query, so the prepaint stamps `painted_at`: when
  no frame was painted for a second (minimized, covered, screen locked) the loop skips the
  analysis and only notifies every 250 ms, which draws as soon as the window is visible
  again. Leaving the settled poll restarts the stamp, so a resumed track is not taken for a
  hidden window.
- The cover view calls `set_wanted` from its render with "cover view active, spectrum on,
  a track, a tap" (a no-op unless the value changes), and with `false` from
  `set_active(false)`: an inactive cover view is not rendered, so its render could never
  stop the loop. Dropping the view deactivates the tap too.
- Every tick asks `Player::signal_tap` again: casting to AirPlay swaps to that output's tap,
  a renderer has none. The old tap is deactivated (its writer stops copying) before the new
  one is activated.
- While audio flows through the local `Output`'s tap, `Output::refresh_tap_latency` runs
  every 3 s on the background executor (CoreAudio property reads), so a device switch is
  picked up; a paused or settled spectrum asks nothing.
- The point count follows the plot width measured in the last prepaint (one point per 3 px
  for the minimal styles, 2 px for zones and analyzer). The silhouette's strip spans the
  whole view, so it spreads at most `SILHOUETTE_POINTS` over it: at 1/3-octave smoothing
  more points add work every frame, not detail.
- Zone readouts are re-formatted at most every 125 ms, and only for the analyzer style.

## Painting

- The canvas paints inside `entity.update`, so it reads the analyzer in place and paints
  text with the same `cx`; nothing is cloned per frame except the shaped labels and paths.
- `trace` flattens the curve (quadratics through the point midpoints, `FLATNESS`) so
  `Plot::floor` and `Plot::on_arc` can clamp and trim it at the cover's rounded corners.
  Curves go through `PathBuilder`, and gpui bins every segment of a path into tiles on the
  CPU at each paint, so path cost follows the segment count; the stroke is the larger part.
  `fill_outline` closes the curve down to `Plot::floor` and walks back along the floor only
  where it bends (the cover's corners) and at the two ends of the flat stretch.
  `stroke_path` strokes the runs from `stroked_runs` with `LineJoin::MiterClip` at
  `MITER_LIMIT`, so a sharp peak is cut at that length rather than beveled at the joint.
- Accent is the theme's primary (the cover skin's accent when the dynamic theme is on);
  grid and labels use foreground and muted foreground. On the cover style the cover view
  measures the mean luma of the same bottom `COVER_FRACTION` of the thumbnail the curve
  lies on (`bottom_edge_luma`), once per thumbnail; above `COVER_LIGHT_LUMA` the ink is
  dark, else light. The curve is the accent itself; only when it would not read on that
  side is its OKLCh lightness moved, to at most `COVER_INK_DARK_MAX_L` or at least
  `COVER_INK_LIGHT_MIN_L`, and always `COVER_INK_GAP` away from the bottom's own
  lightness, so a mid-tone cover near the split still gets a near-white or near-black
  curve. Hue is kept, chroma as far as sRGB allows (`cover_ink`, `cover_skin::color`). The
  hover dividers and zone names stay black or white.
- Cover style spans the whole cover width. Near the bottom corners every point is held
  above the corner arc (`Plot::floor`, `COVER_RADIUS` less half the stroke) and the fill's
  bottom edge follows the same arcs: gpui clips to rectangles only, and the curve stays
  inside the rounded image because every point it bends through is inside it. The
  stroke skips the curve where it rests on an arc (`Plot::on_arc`: below the corner's
  centre and within one stroke width of its circle, measured radially because the arc
  turns vertical at the edge, where the flattening's sag is large in y): quiet ends would
  otherwise trace the rounded corners as two hooks. The straight floor between them keeps
  its line.
- Silhouette fills its strip and draws its hover labels inside the plot along the bottom,
  at the cover style's offsets in foreground ink: the footer or the window edge is right
  under it. Its baseline is the strip's bottom pixel row, so the edge does not clip it.
- The box height is the cover view's choice (`Block::fit`), so plot heights are what is
  left after each style's fixed label rows (`ZONES_PLOT`, `ANALYZER_PLOT`); the dB range
  always spans the plot.
- Labels never overlap on a narrow plot: a zone name or level is drawn only when it fits
  its zone with `LABEL_PAD` on each side ("LOW MID" spans one octave), a frequency tick
  only clear of the end labels, and the analyzer's legend only clear of the hover
  readout.
- Hover shows zone names and dividers (cover, silhouette) or the readout — frequency, note,
  level, zone (zones, analyzer). The analyzer's readout takes the right end of the legend row.
  The readout text is formatted on a new point or every 125 ms, like the zone levels, and
  only the hairline and dot follow the live curve: digits changing at frame rate cannot be
  read, and paint allocates no strings. Hover is set only by mouse moves and ends on
  `on_hover(false)` or when the pointer leaves the window (`MouseExitEvent`): gpui keeps
  the last position inside after the pointer leaves, so its next paint would report the
  strip on the window's bottom edge hovered again. Windows sends no such event, so render
  also drops the hover while `!is_window_hovered()` (not on macOS, where that flag means
  the window is active).
- A readout level below the bottom of the style's dB scale shows "—": the curve is pinned to
  the floor there, and leakage numbers like −170 dB only look like signal.
- dB values use the theme's mono font; zone names, Hz, dB and the legend are not translated.

## Decisions

Owner's calls; ask before changing.

- All four styles stay: On the cover, Silhouette (default), Zones, Analyzer.
- Silhouette spans the whole view along its bottom (window edge to the side panel), right
  above the footer, with its labels inside the plot. In Full screen it runs on under the
  lyrics panel, never under the queue.
- The toggle lives in Cover view under Full screen (stacked, not side by side: beside it,
  it landed on the cover); every other setting is a group in Appearance, right under
  Cover view, and its description does not say where the toggle is.
- The toggle icon is static: animating it would redraw the whole window.
- Frame rate defaults to 60 fps, marked as recommended in the description; 120 is an
  opt-in for 120 Hz screens, and the description says what it costs.
- Cover style curve is the accent as is, relit only when unreadable (2026-10-18, chosen on
  real covers over black/white, an accent-tinted near-white and the cover's own hue).
