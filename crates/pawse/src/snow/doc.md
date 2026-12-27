# snow

Winter snow in Cover view: sparse flakes falling behind the cover and a snow cap on the
cover's top edge, while music plays, from 15 December to 10 January. One `SnowView`
entity, held by `CoverModeView`, keeps the flakes, the frame loop and the season.

Not here: which part of the window it is painted in (`main_view::stage::Snow`,
`main_view/doc.md`), the toggle (`cover_snow_button` in `main_view.rs`), the setting
(`SettingsStore::cover_snow`).

## Files

- `mod.rs` — `SnowView`: flakes, frame loop, fade, painting, the cached season flag.
- `cap.rs` — `Cap`: the cap's raster and `Cap::over`, which puts it on a cover box.
- `season.rs` — whether today's local date is in the season.

## Season

- The date comes from the clock, so the snow ends without an update. `in_season` is
  cached and `MainView::render` asks `refresh_season` in cover mode, which rereads the
  clock at most every `SEASON_CHECK`; there is no timer. Snow that is falling draws
  frames and so ends within that interval after midnight; a still window drops the button
  on its next frame.
- Off by the season and off by the button both go through `set_falling(false)`, so both
  fade. The user's choice is kept from one winter to the next.

## Frame loop

- `CoverModeView::render` calls `set_falling` with "active, setting on, playing, a track,
  in season"; the loop runs only while snow falls or fades out and ends with `presence`
  at 0, so a paused track costs no frames. `clear` (leaving cover mode) drops it at once,
  since an inactive cover view is not rendered and could never stop it.
- Ticks are `frame_grid::FAST`, on the grid of the spectrum and karaoke, so their frames
  coincide. Each notify redraws the window like the spectrum's
  (`spectrum_view/doc.md`, "Frame loop"); the cached panels are replayed.
- When no frame was painted for a second (minimized, covered, locked) the loop polls
  every 250 ms; the fade still advances on the real `dt`, so a pause ends the loop there
  too. A flake step is capped at `LONGEST_STEP`, or flakes would jump after a stall.
- With reduce motion there are no flakes and no loop, only the cap, without a fade.

## Painting

- Flakes live in window coordinates and the canvas is only a clip onto them: opening a
  panel or toggling Full screen uncovers snow instead of moving it. Their number follows
  the window's area.
- gpui snaps quads to device pixels, which makes slow flakes stutter. Each flake is
  painted as up to four quads one device pixel apart, weighted by the fraction of the
  position. The weights are exponents of the transparency, not factors, so the overlap
  always composes to the flake's own opacity; `MAX_OPACITY` keeps that defined.
- On a light background (the theme foreground is dark) every flake gets a soft shadow, or white
  is lost.
- The canvas has no hitbox and takes no mouse events.
- The cap is baked once and stretched by the GPU, so a resizing cover needs no new
  raster. Transparent pixels carry the snow's or the rim's colour: the atlas is sampled
  linearly with straight alpha, and black there would edge the cap. Its height follows
  the cover's width but stays inside the margin above the cover, where the cover view
  clips. It is a child of the cover's box, so it slides with the cover on a track change.

## Decisions

- Sparse flakes behind the cover, 60 fps whatever the spectrum's frame rate, and the
  cap; no paw-shaped flakes, no tracks along the bottom, no snow on the spectrum.
- Snow only while music plays.
- A button in Cover view, shown only in season; no group in Settings.
