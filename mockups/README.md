# mdfan mockups

Still-picture mockups of **mdfan**, the Windows fan-control app (`crates/fanctl`), redrawn with
the same author's UI toolkit: a design proposal for a rebuilt interface. The current UI was called "a
bit ugly and rudimentary"; these pictures are what a rebuild could look like, using the same
toolkit's palettes, widgets and fonts and the app's brand colours (navy `#10162E`, teal
`#12B5C9`, off-white `#F4F2EE`).

```sh
cd mockups
cargo run --release
```

The package stands on its own (its own `[workspace]` table, the toolkit by git at the same
revision the root `Cargo.toml` pins) so nothing of the app's build changes. Every screen is
drawn headless into a `Bitmap` and written to `mockups/out/`, light and dark, at scale 1 and
scale 1.5 (`-150`). The window is 1100 by 720 logical pixels; the four window pages are also
drawn at the host's minimum, 860 by 600 (`-min`).

The pictures are still. Nothing takes input and no window opens. All data is made up, in the
shape of the example config (`Config::example()` in `crates/fanctl-core`): three derived sensors
and five driven headers on the supported board (MSI MPG Z790 Carbon WiFi, NCT6687D). In the
sample data CPU_FAN, PUMP_FAN and SYS_FAN1 have a tach: the CPU fan, the Pump and Rear report
speeds, and Front and Top show "no tach".

**Not yet reviewed by the owner.** A worker agent drew the first set; a second pass by
another agent made the usability changes listed under "Usability pass" below. Both looked at
every PNG and iterated. The owner has seen the first set, not the second.

## Screens and files

| Screen | What it shows | Files in `mockups/out/` |
| --- | --- | --- |
| Overview | Engine badge and poll interval, CPU and GPU tiles and one tile per derived sensor with sparklines, one row per fan header: what drives it ("Case · 68.7 °C"), duty bar, live %, speed as "948 rpm" or "no tach", a chevron because the row opens that fan's profile (Rear is drawn hovered); unused headers as "BIOS control". No footer: nothing on this page is edited | `mdfan-overview-{light,dark}[-150].png` |
| Overview, engine stopped | A warning bar that offers "Start the engine", the same layout with no data and every header on BIOS control | `mdfan-overview-stopped-…` |
| Overview, sensor missing | GPU core has stopped reporting: its tile says so with the last reading, the two sensors that read it show the 100 °C failsafe, the three Case fans run at 100 % marked "failsafe", and a banner explains why with "Show the Case profile" | `mdfan-overview-sensor-missing-…` |
| Curves | The Case profile, chosen because it drives three fans: the profile picker with "Drives 3 fans: Rear, Front, Top"; the selected point's exact values ("Point 5 of 6", °C and %, Remove) and how to drag, add and remove points; the plot with the live marker at Case Temp and the applied %; the input with its value now and the % that gives; the response as two sentences, "Speed up once it is 2.0 °C warmer for 3 s, by at most 4 % a second" and the matching "Slow down" line. Two edits are pending, so the footer offers Apply and Revert | `mdfan-curves-…` |
| Sensors | The three derived sensors with their kinds and live values; the editor of "CPU Avg" (a 20 s time average): name, kind, input, averaging window, what the sensor is for, its recent history. The Curves edits are still pending, and the footer says where they are | `mdfan-sensors-…` |
| Sensors, mix | The editor of "Case Temp" (a mix): function and its sources as removable chips with an "Add source…" field | `mdfan-sensors-mix-…` |
| Fans | One row per header: editable name, profile dropdown (or "BIOS control"), minimum % with the pump's "never below 50 %" note, Identify (Rear's drawn mid-countdown), live RPM and the tach's state; the note under the card explains Identify, BIOS control, the pump floor and the two tachless headers. Nothing pending, so the footer is one quiet line | `mdfan-channels-…` |
| Tray flyout | The compact popup from the tray icon (320 by 344): the brand icon, CPU and GPU with small histories, each driven fan's % and speed or "no tach", "Open mdfan", "Pause control (return to BIOS)" | `mdfan-tray-…` |
| Minimum window | Overview, Curves, Sensors and Fans again at 860 by 600: the tiles fall to two columns, the response sentences go under the input, the Fans rows get shorter and the reading column says just "no tach", and nothing crosses the footer | `mdfan-*-min-…` |

Every row's files come in the four variants: `-light`, `-dark`, `-light-150`, `-dark-150`.

## What comes from the toolkit

`theme` and `tokens::accented` (the brand teal as the accent, made legible per theme), `rail`
(the navigation), `chrome` (the caption buttons), `segments::draw_selector` (the profile
picker), `dropdown`, `controls::button` (Apply, Revert, "Add sensor" with a leading icon),
`controls::number`, `controls::field`, `controls::chip` (the mix sources),
`controls::display` (`draw_card`, `StatusBadge`, dividers), `infobar` (the stopped engine, its
accent action inline), `pane::draw_row_fill` (the selected sensor row),
`slider::draw_progress_with` (the duty bars), `picture` (the app icon, decoded from
`assets/logo/mdfan.png`), and `gfx` for everything else: `Path`, `fill_path`, `stroke_path`,
`stroke_path_dashed`, `ring`, `arc`, `clip`, `shadow`.

## Hand-drawn here (toolkit gaps)

- **Sparklines.** No chart or sparkline widget: an area fill under a 1.5 px line with a dot on
  the last reading (`ui::sparkline`), and the curve editor's plot — grid, curve, points, drag
  chip, live marker, applied line — on the same primitives.
- **The brand mark.** The real icon, `assets/logo/mdfan.png`, decoded once with the toolkit's
  own PNG decoder and drawn scaled by `picture::Picture` — no new dependency. The hand-drawn
  stand-in (navy rounded square, teal arc, three-petal rotor) stays in `ui::brand_icon` and is
  drawn only when the asset file is missing.
- **Quiet chips.** `controls::chip` is a removable chip only; the profile and "BIOS control"
  pills are hand-drawn frames (`ui::chip`).
- The per-row fan rotor icon, and the gauge and curve icons of the rail: the rotor is three
  filled petals and a hub, the other two are paths on the toolkit's 16-unit glyph grid (the
  set has no fan, gauge or curve).
- **A value and its unit.** Numbers are right-aligned with the unit drawn after them in the
  muted ink (`ui::temp_at`); the toolkit composes neither.
- **The tray flyout.** `flyout` places a card by an anchor inside a window; the mockup draws
  the popup as its own small window on a quiet ground, with the toolkit's shadow and card
  frame.
- A duty bar with no fill for uncontrolled headers, and the "no data yet" placeholders, are
  the progress bar and text the toolkit has, composed here.

## Usability pass

Made after the first set, from a review of it as someone setting up their fans would use it:

- **The response settings read as sentences.** Hysteresis, delay and step limit only mean
  something together, so they are one sentence per direction instead of four separate groups:
  "Speed up once it is [2.0] °C warmer for [3] s, by at most [4] % a second", and "Slow down
  once it is [4.0] °C cooler for [8] s, by at most [2] % a second". The up and down values are
  the engine's separate `deviance`/`deviance_decreasing` and
  `response_delay`/`response_delay_decreasing`.
- **A profile says what it drives.** "Drives 3 fans: …" beside the picker, and Apply says
  "changes all 3 of its fans", because editing Case changes three fans at once.
- **Points can be typed.** The selected point's °C and % are number fields with Remove beside
  them; dragging alone is imprecise and does not work from the keyboard. A hint says how to
  drag, add and remove points.
- **Apply and Revert only when something is pending.** With edits, the footer says what is
  pending and offers both, and the rail puts a count on the page that has them, so they are
  not lost from sight on another page. Without edits the footer is one line: "All changes
  applied". The Overview edits nothing and has no footer.
- **Overview rows lead somewhere.** Each fan row says which profile and temperature drive it
  and opens that profile.
- **Identify** on the Fans page runs one header at full speed for 5 s, to find which physical
  fan it is.
- **A missing sensor is shown.** The new `overview-sensor-missing` screen: what stopped
  reporting, which sensors and fans are on the failsafe because of it, and why.
- Kept: the × on the name fields. The toolkit shows it on every field with text, and going
  against the toolkit for one page is not worth it.

## Design decisions

- One grid everywhere: 24 px page padding, 16/12 px card padding, 8/10/14 px gaps, 48 px title
  row, 200 px navigation rail, 56 px footer. The footer is common to all editing pages; a page
  never decides its own chrome.
- The teal accent is spent only where something is alive or chosen: sparklines, duty-bar
  fills, the live marker, the selected rail row and the primary button. Everything else is the
  palette's own inks. On light the toolkit darkens the teal until it reads (4.5:1 on the
  page); on dark the brand teal already reads, so it is used as-is.
- Type is the toolkit's three faces: Semibold for page titles, card titles and every number,
  Ui for everything else, 11 px semibold captions in the muted ink for group headings. Columns
  of numbers share right edges, so they read as tabular without a table.
- Unused headers are de-emphasised three ways at once — muted ink, an outline chip instead of
  a filled one, and a bare bar — so a scan of the card finds the five driven fans first.
- Plain language replaces the CoolerControl jargon: "Deviance", "Response delay" and "Step
  max" are never named; the sentences say what they do.

## What is not certain

- Nothing here is wired: dropdowns, number fields and chips are drawn at rest, and no menu
  opens. The hover on the flyout's "Open mdfan" and on the Overview's Rear row, and the
  selected curve point, say what would be interactive.
- The real app (`crates/fanctl`) does not look like this yet. It still has one hysteresis and
  one delay field, so the downward values can be set only in the config file.
- The exact rail width (200), the tile heights and the plot's proportions are proposals; the
  minimum-size variants show the layout survives 860 by 600, not that every height is final.
- The histories are seeded walks tilted to end at each live value — plausible shapes, not
  recordings. The drift captions ("▼ 0.3 in 1 min") are computed from them.
- The window keeps the app's Apply/Revert model. A rebuild on a daemon (`fanctld`) may want
  the footer to say something else; the mockup keeps what the current app does.
