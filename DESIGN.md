# Splot Studio Design System (`DESIGN.md`)

This document is the canonical design contract for Splot Studio's native desktop interface (Rust + Slint, targeting Windows, macOS, and Linux).

**Source-of-truth boundary:**
- `DESIGN.md` owns design intent, layout rules, component selection, accessibility invariants, platform exceptions, and governance.
- `crates/studio-app/ui/tokens.slint` owns every executable color, length, type scale, weight, radius, and duration value.
- Do **not** hand-maintain duplicate JSON or YAML palette files. `cargo xtask ci` (and `cargo xtask ci --fast`) parses `tokens.slint` and `DESIGN.md` directly to verify exact 1:1 token coverage and WCAG 2.1 AA contrast in both Light and Dark appearances.

---

## 1. Visual Stance & Brand Restraint

Splot Studio is an **Operate-register engineering instrument** for AV2 encoding, bitstream analysis, and objective video comparison. Its aesthetic follows the restraint of Apple Pro desktop applications, Zed, and Linear: crisp layered neutrals, disciplined hierarchy, tactile focus states, and zero decorative noise.

- **Apple-like means restraint and behavior, never imitation.** Do not copy macOS traffic-light chrome, vibrancy glass hacks, or bundle proprietary Apple fonts. Respect each OS's window frame, font rendering, menus, and native file dialogs.
- **Brand stays in the wordmark.** `Tokens.brand` (Splot's cyan → violet → pink gradient) belongs exclusively on `Wordmark` (`crates/studio-app/ui/controls.slint`). Never apply gradients to buttons, progress bars, borders, tabs, or charts.
- **Media samples are sacred.** Decoded video frames and bitstream charts live on a neutral near-black stage (`Tokens.stage`) in both Light and Dark modes. Never tint, wash, or recolor decoded pictures to match UI appearance.
- **Honest instrument data.** Never fabricate numbers, collapse unknowns to `0`, hide stream omissions, or rank encoder wall-clock timings as quality scores.

---

## 2. Three-Workspace Hierarchy & Progressive Disclosure

One application shell hosts three task workspaces (`WorkspaceSwitch` in the top chrome bar) plus shared `Jobs` and `Investigation` popovers:

| Workspace | First-Class Focal Point | Secondary / Disclosed Surfaces | Rule |
| --- | --- | --- | --- |
| **Encode** | First-run centered drop-target hero + `DEFAULT ENCODE PRESET` summary strip + `Advanced…` jump (no half-empty right card); once a source is loaded or `Advanced` is open, source queue + conversion setup (preset, container, destination) + one full-width `PrimaryButton` CTA (`Convert to AV2`). | `Advanced` codec editor drawer and `Experiment` parameter-sweep sheet. | Easy conversion first; full codec depth stays one click away without cluttering the default path. |
| **Analyze** | Picture stage (`Tokens.stage`), transport controls, filmstrip, and timeline. | Read-only dense inspector tabs (envelope, headers, OBU syntax, blocks, entropy, references, validation findings) and `Decisions` trace sheet. | Picture-first; keep the decoded stage visible even at compact viewports and never mutate the inspected bitstream. |
| **Compare** | Sample-domain compatibility verdict, `Side A` / `Side B` provenance & alignment, and comparable native-plane measurements (exact sample diff, SSE/MSE, PSNR, SSIM, MS-SSIM). | Full-screen focus viewer (`ComparePictures`), reference import setup, and CSV/JSON metric report export. | Provenance and compatibility verdict stay immediately answerable above the fold; incompatible domains refuse measurement explicitly. |

---

## 3. Color, Surface Architecture & Token Reference

### Five-Way Semantic Color Separation

Agents and contributors must keep these five visual roles strictly separated:

1. **Brand (`Tokens.brand`)**: Wordmark only.
2. **Interactive Accent & Selection (`Tokens.accent`, `Tokens.accent-hover`, `Tokens.accent-subtle`, `Tokens.on-accent`, `Tokens.selected`, `Tokens.row-selected`, `Tokens.row-hover`)**: Primary action fill, active indicators, and selected list/table rows.
3. **Keyboard Focus (`Tokens.focus-ring`)**: Dedicated cyan/blue focus outline drawn `2px` wide, `3px` outside the control via `FocusRing` (`focus.slint`). Distinct from violet selection so keyboard location is unmistakable even on selected rows or primary buttons.
4. **Semantic Status & Destructive Actions (`Tokens.success`, `Tokens.success-subtle`, `Tokens.warning`, `Tokens.warning-subtle`, `Tokens.error`, `Tokens.error-subtle`)**: Communicates verified completion, cautions/omissions, refusals/errors, and destructive actions (`ActionButton { destructive: true }`). Never use `Tokens.error` for decorative badges or non-destructive emphasis.
5. **Stage & Data-Overlay Boundary (`Tokens.stage`, `Tokens.on-stage`, `Tokens.on-stage-secondary`, `Tokens.badge`, `Tokens.keyframe`, `Tokens.shadow-stage`)**: Appearance-invariant dark viewing canvas and media markers. Literal color values inside `block-overlay.slint` (coding-unit partition grids, prediction mode fills, motion vectors) and `compare-pictures.slint` (amplified sample-difference overlays and contrast outlines) encode bitstream/pixel math rather than decorative chrome and are the **only** permitted non-token colors in the target UI. Existing legacy chrome literals outside DS02's reference exemplars migrate onto `Tokens.*` in DS03/DS07–DS10 (`#372`, `#376`–`#379`), and the CI off-system styling guard enforces zero non-exempt UI literals across all `.slint` files in DS05 (`#374`).

### Complete `Tokens` Reference

Every property in `export global Tokens` (`crates/studio-app/ui/tokens.slint`) is defined by role below. `cargo xtask ci` rejects any undocumented token or stale reference.

#### Appearance & Layered Surfaces

| Token | Role & Usage |
| --- | --- |
| `Tokens.dark` | Boolean derived from `Palette.color-scheme == ColorScheme.dark`; drives Light/Dark token resolution only (avoid ad-hoc per-widget color branches). |
| `Tokens.background` | Root application canvas behind cards and panes. |
| `Tokens.chrome` | Top toolbar / window chrome bar surface. |
| `Tokens.surface` | Standard workbench card and pane surface (`PanelCard`). |
| `Tokens.raised` | Elevated overlays: modal `DialogCard`, popovers, and floating sheets. |
| `Tokens.track` | Recessed troughs: segmented control tracks, progress tracks, inset summary boxes, disabled button backgrounds, neutral notice fill. |
| `Tokens.control-bg` | Secondary tactile button resting fill (`ActionButton`). |
| `Tokens.control-hover` | Secondary tactile button hover fill. |
| `Tokens.control-pressed` | Secondary tactile button pressed fill. |
| `Tokens.selected` | Active pill fill inside `WorkspaceSwitch` and `Segmented`. |
| `Tokens.border` | Default `1px` structural hairline between panes, cards, and resting controls. |
| `Tokens.border-subtle` | Low-emphasis internal dividers and disabled control borders. |
| `Tokens.border-strong` | High-emphasis borders on hovered controls, modals (`DialogCard`), and popovers. |

#### Elevation & Scrims

| Token | Role & Usage |
| --- | --- |
| `Tokens.scrim` | Full-window modal backdrop inside `ModalScrim`; dims and blocks the workspace behind blocking dialogs. |
| `Tokens.shadow-overlay` | Drop shadow color for modal dialogs (`DialogCard`) and floating popovers. |
| `Tokens.shadow-control` | Subtle elevation shadow under active segmented pills (`Segmented`, `WorkspaceSwitch`). |
| `Tokens.shadow-stage` | Frame drop shadow around decoded media pictures inside `Tokens.stage`. |

#### Row Selection & Table Rhythm

| Token | Role & Usage |
| --- | --- |
| `Tokens.row-selected` | Selected row background in queues, OBU lists, metrics tables, and decision lists. |
| `Tokens.row-hover` | Pointer hover highlight for unselected rows and tabs. |
| `Tokens.zebra` | Subtle alternating row tint for dense multi-column tables. |

#### Text Hierarchy

| Token | Role & Usage |
| --- | --- |
| `Tokens.text` | Primary copy, headings, active labels, and primary table values (`>= 4.5:1` on all UI surfaces). |
| `Tokens.text-secondary` | Captions, metadata labels, units, inactive tabs, and secondary table columns (`>= 4.5:1` on all UI surfaces). |
| `Tokens.text-disabled` | Disabled control labels and unavailable placeholders (paired with `accessible-enabled: false`). |

#### Accent, Focus & Semantic Status

| Token | Role & Usage |
| --- | --- |
| `Tokens.accent` | Primary action fill, active selection underlines, determinate progress fill, and link actions. |
| `Tokens.accent-hover` | Hover fill for `PrimaryButton`, `ActionButton { primary: true }`, and `LinkButton`. |
| `Tokens.accent-subtle` | Tinted surface for active toggle buttons (`ActionButton { active: true }`) and active inspector tabs. |
| `Tokens.on-accent` | Text and icon color on top of `Tokens.accent` (`>= 4.5:1`). |
| `Tokens.focus-ring` | Keyboard focus outline drawn by `FocusRing` (`>= 3.0:1` non-text contrast on all UI surfaces). |
| `Tokens.warning` | Warning text, dots, and borders for cautions, skipped tracks, or partial results (`>= 4.5:1` on `surface`, `raised`, `warning-subtle`, `track`, and `row-selected`). |
| `Tokens.warning-subtle` | Background tint for `Tone.warning` badges and `InlineNotice`. |
| `Tokens.error` | Error/refusal text, dots, borders, and destructive `ActionButton` text/border (`>= 4.5:1` on `surface`, `raised`, `error-subtle`, `track`, and `row-selected`). |
| `Tokens.error-subtle` | Background tint for `Tone.error` badges, `InlineNotice`, and resting destructive `ActionButton`. |
| `Tokens.success` | Verified/complete status text, dots, and borders (`>= 4.5:1` on `surface`, `raised`, `success-subtle`, `track`, and `row-selected`). |
| `Tokens.success-subtle` | Background tint for `Tone.success` badges and `InlineNotice`. |

#### Picture Stage, Media Overlays & Brand

| Token | Role & Usage |
| --- | --- |
| `Tokens.stage` | Appearance-invariant near-black media and timeline chart canvas. |
| `Tokens.on-stage` | Primary text, icons, and grid overlays rendered over `Tokens.stage` or `Tokens.badge`. |
| `Tokens.on-stage-secondary` | Secondary timestamps, coordinates, and hints over `Tokens.stage`. |
| `Tokens.badge` | Semi-opaque dark pill behind HUD overlays on top of decoded pictures. |
| `Tokens.keyframe` | Appearance-invariant random-access keyframe (`◆`) bar and badge marker on `Tokens.stage` / `Tokens.badge`. |
| `Tokens.brand` | Splot wordmark gradient brush — strictly for `Wordmark`. |

#### Spacing, Typography, Radii, Metrics & Motion

| Token | Role & Usage |
| --- | --- |
| `Tokens.space-1` | `4px` micro gap (badge icon gap, tight stacked captions). |
| `Tokens.space-2` | `8px` related-control gap (button rows, label-to-input spacing). |
| `Tokens.space-3` | `12px` card internal spacing, section padding, standard gutter. |
| `Tokens.space-4` | `16px` major pane padding and workspace split gutter. |
| `Tokens.space-6` | `24px` modal dialog padding (`DialogCard`) and section separation. |
| `Tokens.space-8` | `32px` empty-state drop-zone breathing room. |
| `Tokens.type-micro` | `0.86rem` section kickers (`SectionTitle`), badges, micro HUD markers, dense table metadata. |
| `Tokens.type-caption` | `0.94rem` captions, inline notices, compact buttons, table cells, secondary metadata. |
| `Tokens.type-body` | `1.04rem` default UI copy, form labels, dialog body text, primary buttons. |
| `Tokens.type-subtitle` | `1.16rem` workspace wordmark and pane subheadings. |
| `Tokens.type-title` | `1.32rem` modal dialog headings and empty-state titles. |
| `Tokens.type-display` | `1.65rem` About dialog wordmark only. |
| `Tokens.weight-regular` | `400` body copy, inactive tabs, table values. |
| `Tokens.weight-semibold` | `600` headings, button labels, active tabs, semantic notice text, table headers. |
| `Tokens.weight-bold` | `700` `"splot"` wordmark glyph only. |
| `Tokens.font-mono` | `"monospace"` tabular/monospace family for live counters, byte offsets, coordinates, and comparable numeric columns. |
| `Tokens.radius-small` | `5px` compact badges, focus rings on small controls, inspector tabs (`+ 1px` for `ActionButton`). |
| `Tokens.radius-medium` | `8px` `PanelCard`, `PrimaryButton`, `Segmented`, `WorkspaceSwitch`, `InlineNotice`, inset boxes. |
| `Tokens.radius-large` | `12px` elevated modal `DialogCard` and floating popovers. |
| `Tokens.toolbar-height` | `46px` top shell chrome bar height. |
| `Tokens.pane-header-height` | `36px` inspector pane header height. |
| `Tokens.control-height` | `32px` standard desktop button, dialog footer button, and input height. |
| `Tokens.compact-control-height` | `28px` dense toolbar/inline action button height (`ActionButton { compact: true }`, `LinkButton`). |
| `Tokens.primary-height` | `38px` full-width workspace hero CTA (`PrimaryButton`). |
| `Tokens.row-height` | `28px` standard file queue and item list row height. |
| `Tokens.dense-row-height` | `24px` high-density technical tables (OBU syntax, block facts, encoder decisions, per-frame metrics). |
| `Tokens.motion-short` | `120ms` (`0ms` when `Motion.freeze` is true) hover, border, and selection state transitions. |
| `Tokens.motion-medium` | `160ms` (`0ms` when `Motion.freeze` is true) determinate progress bar fill, drawer, and layout transitions. |

---

## 4. Layout, Density & Viewport Breakpoints

### Compact Controls vs Dense Technical Inspectors

- **Form and toolbar chrome** stays calm and legible: `Tokens.control-height` (`32px`) for dialog footers and primary inputs, `Tokens.compact-control-height` (`28px`) for dense toolbar strips inside panes, and `Tokens.row-height` (`28px`) for Encode source lists.
- **Technical inspectors** maximize scannable facts per screen: `Tokens.dense-row-height` (`24px`) with `Tokens.zebra` striping and `1px` `Tokens.border-subtle` dividers for bitstream trees, block facts, encoder decisions, and per-frame metrics.
- **No oversized SaaS stat cards.** Never wrap a single number (e.g. PSNR or frame count) in a tall padded dashboard tile when a concise key-value strip or dense inspector table lets the user scan 6–12 facts at once.

### Responsive Viewport Tiers

Use a 1280 × 720 screen as the desktop minimum. Prefer a 1920 × 1080 workbench on larger displays. Use logical pixels after display scaling. Allow space for the title bar, window borders, taskbar, Dock and menu bar. If the preferred size does not fit, maximize the window with the native controls available. Reduce the 1280 × 720 resize minimum on each axis as necessary. Keep the user’s window size when the workspace or panel changes.

Check every workspace and transient at these content sizes. The space that the desktop reserves can vary.

| Tier | Reference Size | Layout Contract |
| --- | --- | --- |
| **Standard workbench** | `1920×1080` on large displays, `1856×984` on a Full HD screen, `1320×840` for regression tests | Show the queue or stage and the inspector together. Keep the full toolbar and labels visible. |
| **720p desktop** | `1216×624` | Keep primary actions, the picture stage and the inspector usable after the desktop takes its space. |
| **Narrow stress test** | `760×600` | Secondary sidebars narrow or stack cleanly; headers wrap or elide without hiding primary actions. |
| **Compact stress test** | `460×540` | Single-column flow or scroll container; `DialogCard` clamps to `parent.width - 2 * Tokens.space-6`; `Analyze` preserves a minimum visible picture stage height (`>= 180px`); `Compare` removes rigid `min-width` traps so controls and verdicts never clip off the right edge; close and primary actions remain reachable by pointer and keyboard. |

---

## 5. Typography, Numeric Columns, Copy & Units

- **OS-native fonts in `rem`.** All text sizes multiply `1rem` by `Tokens.type-*` so OS text-size accessibility settings scale the interface naturally.
- **Readable numeric columns:**
  - Right-align comparable numeric columns (frame number, byte offset, size, QP/CRF, RD cost, SSE, MSE, PSNR, SSIM, MS-SSIM) or align label/value pairs in fixed-width columns so decimals and digits line up vertically.
  - Always attach explicit units: `px`, `bit`, `B` / `KiB` / `MiB`, `fps`, `kbps` / `Mbps`, `dB`, `ms` / `s`.
  - Use `—` or an explicit domain reason (e.g. `"Incompatible bit depth (8-bit vs 10-bit)"`) when a metric is unavailable — never `0`, `NaN`, or `"inf"` without domain explanation (`∞ dB (exact match)` is acceptable only when SSE is genuinely `0`).
- **Actionable copy & safe honesty:**
  - Refusals and errors state **(1) what was refused or failed, (2) the concrete technical cause, and (3) what the user can do next** (or confirm that source files were untouched).
  - Never promise audio/subtitle retention for video-only IVF/OBU outputs; list omitted streams explicitly before conversion.

---

## 6. Controls, Icons, States & Keyboard Accessibility

### Canonical Controls (`crates/studio-app/ui/controls.slint`)

| Primitive | When to Use | Do Not Use For |
| --- | --- | --- |
| `PrimaryButton` | Single full-width workspace hero CTA (`Convert to AV2`, empty-state `Choose Files…`). | Side-by-side dialog footer buttons (use matched `ActionButton` pairs instead). |
| `ActionButton` | Default tactile desktop button. Variants: resting secondary, `compact: true` (pane toolbars), `active: true` (toggle pressed on), `primary: true` (affirmative button in dialog/panel footers), `destructive: true` (irreversible discard/remove/stop-loss actions), `busy: true` (in-flight operation preventing repeat clicks while keeping readable contrast). | Raw `std-widgets` `Button` inside Splot-styled cards or modals. |
| `LinkButton` | Quiet inline navigation jumps (`Change…`, `Show Bytes`, breadcrumb returns). | Primary form submission or destructive commands. |
| `IconButton` | Compact `30×30` transport or toolbar icon control (`16×16` SVG path, explicit `label` and `description`). | Unlabeled decorative icons or primary CTAs. |
| `ToggleChip` | Compact binary mode toggle (`1:1`, `Grain`) using `Tokens.accent-subtle` when checked (distinct from `Tokens.row-selected`). | Navigation tabs or list selection. |
| `TextField` | Single-line Splot-styled text input (`compact`, `invalid`, `read-only`, `enabled`, single crisp `FocusRing` with calm `Tokens.border-strong` inner border on keyboard focus, subtle `Tokens.accent` border on pointer focus, native edit context menu, and AccessKit `text-input` actions). | Raw `std-widgets` `LineEdit` inside compact coordinate/form strips. |
| `SelectField` | Splot-tokenized dropdown selector (`compact`, `model`, `current-index`, `current-value`, anchored `Tokens.raised` popup menu, 1.5px chevron-up-down glyph, `FocusRing`, and `combobox` accessibility). | Raw `std-widgets` `ComboBox` (forbid native Aqua chrome). |
| `NumberStepper` | Splot-tokenized numeric spinbox (`value`, `minimum`, `maximum`, `step`, monospace readout, joined 1.5px `−`/`+` buttons, `FocusRing`, and `spinbox` accessibility). | Raw `std-widgets` `SpinBox`. |
| `MultilineTextField` | Splot-tokenized multi-line editor/viewer (`text`, `placeholder`, `read-only`, `monospace`, internal scroll viewport, native context menu, single crisp `FocusRing`). | Raw `std-widgets` `TextEdit`. |
| `ScrollContainer` | Inset scroll container over `ScrollView` providing `>= 4px` top/left focus-ring clearance and `16px` right/bottom padding (supporting `horizontal`, `content-alignment`, and `content-preferred-height`) for standard forms, cards, and non-virtualized focusable lists. | Raw `ScrollView` outside `controls.slint` or virtualized absolute-`y` repeaters (use `VirtualScrollContainer`). |
| `VirtualScrollContainer` | Minimal `ScrollView` wrapper with zero layout wrapper or default inset padding for virtualized absolute-`y` repeaters (e.g. `FileList` queue rows), which manage their own inner row and focus clearance. | Standard forms, cards, or non-virtualized focusable lists (use `ScrollContainer`); single-selection tables with one row height (use `RowList`). |
| `RowList` + `ListRow` | Virtual table with one row height and one selection (`Navigator`, symbols, coefficients, layers, metrics, decisions). `ByteView` is a `RowList` with its own rows. Fills the height that the layout gives it, up to all its rows, draws only the rows in view, and is one Tab stop: Up, Down, Page, Home, and End keys and a press ask the owner for a new selection. The owner handles `move` and `picked` and updates `selected`; `other-key` gets all other keys. Set `keeps-first` when the owner restores the scroll position. | Rows of different heights or rows with their own focusable controls (use `VirtualScrollContainer`); pagers or a fixed number of rows. |
| `ControlGroup` | Joined horizontal `1px` `Tokens.border` frame separating related icon toggles, zoom clusters, or secondary card actions with crisp `1px` hairlines. | Unrelated actions or primary CTAs. |
| `SegmentedStepper` | Joined `[‹ \| ›]` previous/next navigation control with 1.5px vector chevrons and shared outer frame. | Multi-option mode selectors (use `Segmented`). |
| `DrawerSheet` | Right-anchored slide-over sheet (`Tokens.raised`, header title + optional count badge + 1.5px `×` dismiss `IconButton`) for `Jobs` and `Investigation`. | Blocking confirmation modals (use `ModalScrim` + `DialogCard`). |
| `NumericText` | Monospace/tabular numeric text (`Tokens.font-mono`) for live transport counters, coordinates, and aligned metric columns. | Prose paragraphs. |
| `CheckField` | Accessible checkbox supporting unchecked, checked, `invalid` (with `error-message`), `compact`, and disabled states with unified `FocusRing`. | Raw `std-widgets` `CheckBox` in Splot-styled dialogs or filter rows. |
| `FactRow` | Dense key-value technical inspector row (`exact: true` enables `char-wrap` for unspaced hashes/OBU names/paths; single `accessible-label` with no duplicate child announcements). | Multi-column spreadsheet grids or editable forms. |
| `FormRow` | Responsive labeled form row (`stacked: true` at compact widths) pairing a label, control slot, and optional `hint` or `error` caption. | Unlabeled toolbar strips. |
| `WorkspaceSwitch` | Top-level Encode / Analyze / Compare switcher (1 Tab stop; Left/Right/Home/End). | In-pane filter toggles (use `Segmented` or `InspectorTabs`). |
| `Segmented` | Mutually exclusive 2–5 option radio choices (quality preset, container, view mode). | Navigation tabs or >5 choices. |
| `InspectorTabs` | Horizontal sub-inspector view strip (e.g. Analyze tabs; 1 Tab stop; Left/Right/Home/End). | Top-level app workspaces. |
| `StatusBadge` / `StatusDot` | Short 1–3 word semantic state pills (`Ready`, `8-bit`, `Failed`, `PASS`). Never put multi-sentence notices inside `StatusBadge` (it does not wrap). | Full-sentence errors or multi-line notices (use `InlineNotice`). |
| `Bar` | Determinate (`known: true`) or indeterminate (`known: false`) conversion/measurement progress. | Static decorative dividers. |
| `PanelCard` | Standard bordered `Tokens.surface` container (`Tokens.radius-medium`). | Elevated modal dialogs (use `DialogCard`). |
| `InlineNotice` | Contextual inline status, warning, or refusal surface inside a pane/card (`accessible-live-region: polite`). | Blocking confirmations that require explicit acknowledgement. |
| `ModalScrim` + `DialogCard` | App-owned blocking modal dialogs (`no-auto-close`, full-window `Tokens.scrim`, `Escape` cancels, trapped Tab order, safe initial focus). | Non-blocking toolbar popovers (`Jobs`, `Investigation`) or OS file pickers. |
| `TooltipOverlay` | Passive, non-focus-stealing in-scene delayed hover tooltip overlay (`TooltipState`) mounted at `AppWindow` root; suppresses timer and visibility when `Motion.freeze` is true. | Focus-stealing `PopupWindow::show()` tooltips or inline labels. |

**Developer-only component gallery:** Run `cargo run -p studio-app --example gallery -- dark compact dialog` locally (optional arguments: `light` or `dark`, `compact`, `dialog`) to inspect and interact with the real exported production controls across all states without adding code, menus, or models to production binaries.

### Iconography

- Use `16×16` viewbox crisp `1.5px` stroke vector SVG path commands (`Icons` global in `controls.slint`, round caps/joins, `14px`–`16px` rendered size) or existing filled transport paths where explicitly needed.
- Pair icons with visible labels in primary workflows. Icon-only buttons must set an explicit `accessible-label` and `accessible-description`, and maintain at least `Tokens.compact-control-height` (`28px`) hit area.

### Interactive State Matrix & Focus Contract

Every interactive control implements six deterministic states:

1. **Rest**: Neutral border/surface (`Tokens.control-bg` / `Tokens.border`), primary fill (`Tokens.accent` with `Tokens.on-accent`), or destructive fill (`Tokens.error-subtle` with `Tokens.error` text/border; `destructive: true` always takes precedence over `primary: true`).
2. **Hover**: Clear surface/border shift (`Tokens.control-hover` + `Tokens.border-strong`, `Tokens.accent-hover`, `Tokens.row-hover`, or `Tokens.error` fill with `Tokens.on-accent` text for destructive buttons) with `pointer` cursor.
3. **Pressed**: Tactile darkening (`Tokens.control-pressed`, `Tokens.accent.darker(0.1)`, or `Tokens.error.darker(0.1)` with `Tokens.on-accent` text for destructive buttons).
4. **Keyboard-Focused**: `FocusRing` (`2px` `Tokens.focus-ring`, `3px` outside) shown on Tab navigation, arrow-key use (`keyboard-used()`), and modal safe initial focus (`focus-visible()`), never on pointer clicks (`KeyboardFocus` / `PressFocus`). Focused text inputs (`TextField`, `MultilineTextField`) keep a single crisp halo by holding their inner border at `Tokens.border-strong` whenever `FocusRing` is shown, reserving `Tokens.accent` border highlight for pointer-only focus.
5. **Selected / Active**: `Tokens.selected` + `Tokens.accent` indicator bar on pills, `Tokens.accent-subtle` on toggles, `Tokens.row-selected` on table/list rows.
6. **Disabled**: `Tokens.track` background, `Tokens.border-subtle`, `Tokens.text-disabled` text, `default` cursor, `accessible-enabled: false`, and an adjacent `InlineNotice` or caption explaining why when a primary CTA is blocked.

### Shortcuts, Live Announcements & Platform Exceptions

- **Shortcuts**: Use `Cmd` (`event.modifiers.meta`) on macOS and `Ctrl` (`event.modifiers.control`) on Windows/Linux for copy/open/save/workspace actions. `Escape` always closes the active transient safely without mutating files.
- **Single Tab stop per composite widget**: `WorkspaceSwitch`, `Segmented`, `InspectorTabs`, and virtualized tables expose one Tab stop with Arrow/Home/End navigation inside.
- **Focus restoration**: Closing any popover or modal restores focus to the trigger control that opened it. Background model updates (e.g. job count changes) must **never** steal focus.
- **Accessible live announcements**: Status changes, progress completions, and `InlineNotice` refusals use `accessible-live-region: polite` so screen readers announce updates without interrupting active navigation.
- **Platform exceptions**:
  - **Dialog button order**: `confirm-first` is `true` on Windows (`[Confirm] [Cancel]`) and `false` on macOS and Linux (`[Cancel] [Confirm]`), controlled by `cfg!(windows)` in `studio-app`. Regardless of order, initial focus always lands on `Cancel` via `focus-visible()`.
  - **Native menus**: Standard menus use Slint `MenuBar` and `MenuItemRole` (`About`, `Quit`, etc.). `AboutSlint` remains visibly accessible via Help → About.

---

## 7. Transient Surface Selection Matrix & Unambiguous Agent Examples

When choosing a surface for feedback, confirmation, or an error, follow this matrix:

| Situation | Required Surface | Focus & Dismissal Rule |
| --- | --- | --- |
| Recoverable validation error, unsupported input refusal (e.g. HDR/HLG), export result, or caution inside a workspace | `InlineNotice` (`Tone.error`, `Tone.warning`, `Tone.success`, or `Tone.neutral`) | Never steals focus; announces via `accessible-live-region: polite`; stays visible until resolved. |
| Non-blocking auxiliary inspector (`Jobs`, `Investigation`) | Anchored `PopupWindow` (`close-on-click-outside`) | `Escape` or outside click closes; restores focus to toolbar trigger; background updates do not steal focus. |
| Blocking acknowledgement before proceeding (e.g. omitting audio/subtitle tracks, discarding unsaved changes, batch validation/export setup) | `PopupWindow` (`no-auto-close`) + `ModalScrim` + `DialogCard` + matched `ActionButton` footer | Full-window `Tokens.scrim` blocks background clicks; Tab wraps inside card; `Escape` cancels; `Cancel` receives `focus-visible()` on open. |
| Pre-main-window fatal startup notice (e.g. `already-open` single-instance guard) | Standalone `NoticeWindow` | Focused `OK` button; `Enter`/`Space`/`Escape` exits cleanly. |
| Picking files or save destinations | Native OS dialog (`rfd`) | Never build a custom Slint filesystem browser. |

### Concrete Agent Recipes

- **Need an error surface inside a workspace card?** Render `InlineNotice { text: root.error-message; tone: Tone.error; }`. Do not use a raw pink `Text` block or a non-wrapping `StatusBadge`.
- **Need a selected row color?** Use `Tokens.row-selected` (`Tokens.row-hover` on hover, `Tokens.zebra` on alternating unselected dense rows), and pair keyboard focus with `FocusRing` (`Tokens.focus-ring`) so focus remains visible over `Tokens.row-selected`.
- **Need a destructive action?** Use `ActionButton { text: "Remove"; destructive: true; ... }` for the action and, if confirmation is required, place it inside `ModalScrim` + `DialogCard` with `Cancel` as the non-destructive `ActionButton` holding initial `focus-visible()`.

---

## 8. Appearance, Scaling & Motion

- **Light & Dark parity**: Every surface, control, and status token resolves through `Tokens.*` from `Palette.color-scheme` and passes WCAG 2.1 AA (`>= 4.5:1` text/status, `>= 3.0:1` `focus-ring`) in both modes.
- **HiDPI scaling**: Use logical `px` for `1px` borders, radii, and spacing (which map cleanly to `1phx`/`2phx` without fractional blur) and `rem` multipliers (`Tokens.type-*`) for text.
- **Motion & reduced motion**: Use `Tokens.motion-short` (`120ms`) for hover/press/selection transitions and `Tokens.motion-medium` (`160ms`) for determinate progress bars, drawer reveals, and layout transitions. Both durations resolve to `0ms` when `Motion.freeze` is enabled (for headless snapshots and reduced-motion overrides). Slint automatically skips `animate` transitions when the OS requests reduced motion, and `ui_guard` rejects unguarded hardcoded `animate` durations outside `Tokens.motion-*` or explicit `Motion.freeze` / `!Motion.freeze` gating; never build timer-driven decorative animations that bypass Slint's reduced-motion handling.
- **Deterministic headless visual regression (DS04)**: Canonical `linux-x86_64` golden PNGs (16 baselines covering `gallery`, `unsupported`, `confirm`, `analyze-blocks-8bit`, `compare-ready`, `encode-empty`, `drawer-jobs`, `drawer-investigation-result`, and `compact-460x540` across Light, Dark, and compact viewports) and their manifest live in `crates/studio-app/tests/visual_baselines/linux-x86_64/`. Both `cargo xtask ci --fast` and `cargo xtask ci` verify two-pass subprocess determinism, pinned bundled Inter font (`i-slint-common-1.19.1`, `OFL-1.1-RFN`), exact `ManifestCase.bytes` file length alongside SHA-256 and dimensions, zero tolerance (`0`), zero masks (`[]`), and read-only baseline integrity, comparing against the committed goldens on `linux-x86_64` (and on any platform when `SPLOT_STUDIO_VISUAL_BASELINE_DIR` is set). To generate review candidates into a fresh directory outside `visual_baselines`, run `cargo build --locked -p studio-engine && cargo run --locked -p studio-app --example snapshot -- --generate-candidates "target/visual-regression-candidates-$(date +%s)"` (existing destinations are refused so candidate publication is atomic). Tests never rewrite committed baselines.
- **Automated styling, contrast & behavioral gates (DS05) and PR enforcement (DS06)**:
  - **Fast PR gate (`linux-x86_64`)**: `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo xtask ci --fast` runs `fmt`, SPDX headers, 1:1 token & WCAG 2.1 AA contrast target verification (`checks::design_contract`), the static Slint styling & accessibility-semantics guard (`ui_guard`: zero off-system chrome color literals outside `tokens.slint` and the approved `block-overlay.slint`/`compare-pictures.slint` data-overlay boundary, `Tokens.brand` wordmark-only, tokenized typography, `Tokens.motion-*` / `Motion.freeze` animation duration enforcement, accessible roles/labels/states/non-color indicators including `DrawerSheet` root & header dismiss semantics, and forbidding raw `std-widgets::{Button, LineEdit, CheckBox, ComboBox, SpinBox, TextEdit}` in app views as well as raw `ScrollView` outside `controls.slint`), workspace `clippy -D warnings`, workspace unit tests (including passing/failing `ui_guard` fixtures), and headless compiled-window UI behavioral and visual regression tests (`gallery`, `sheet`, `shell`, `visual_regression`). On every PR (including Rust-only UX and non-UI changes, with no path-filter bypass), `.github/workflows/ci.yml` executes the fast gate within the 20-minute Linux PR budget (~15 minutes cold/warm CI, ~1.5 minutes incremental local) and uploads sanitized `expected.png`/`actual.png`/`diff.png`, `summary.txt`, and `report.json` under the `visual-regression-linux-x86_64-<attempt>` workflow artifact on failure.
  - **Full gate (`main` and release commits)**: `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo xtask ci` runs all of the above plus all engine-backed integration tests (`analyze`, `compare`, `jobs`, etc.) and doc tests across `linux-x86_64`, `windows-x86_64`, and `macos-arm64`.
  - **Required PR status checks**: `linux-x86_64`, `linux-x86_64-cli-example`, and `license/cla` are required on `main` (via repository ruleset `default_protect`, along with required review-thread resolution).
  - **Supported accessibility seam & manual judgment boundary**: Slint 1.19.1 `MinimalSoftwareWindow` does not expose a public AccessKit tree-readback API, so automated tests verify accessibility attributes at the `.slint` source seam plus live keyboard/focus/contrast behavior in the compiled window; WCAG 2.1 AA contrast is enforced as a design target rather than a whole-app certification claim. Spoken screen-reader phrasing (VoiceOver, NVDA, Orca), native `rfd` OS file-dialog parenting, physical multi-monitor DPI transitions, and visual copy balance still require human judgment and real-OS verification (DS11 `#380`).

---

## 9. Governance: Routine Reuse vs Maintainer Approval

### Routine Reuse (No Design Sign-Off Needed)
- Composing views, repairing workflows, and fixing responsive/keyboard/accessibility defects using existing `Tokens.*` and `controls.slint` primitives.
- Choosing error surfaces (`InlineNotice`), selection states (`Tokens.row-selected`), destructive buttons (`ActionButton { destructive: true }`), or confirmation modals (`ModalScrim` + `DialogCard`) according to Sections 6–7.
- Adjusting copy, units, numeric alignment, and progressive disclosure inside existing workspace hierarchies.

### Explicit Maintainer Approval Required
- Adding, removing, renaming, or changing color/metric values in `crates/studio-app/ui/tokens.slint`.
- Introducing a new shared UI primitive in `controls.slint`, altering the three-workspace navigation model, or changing visual direction.
- Updating design rules (`DESIGN.md`, `AGENTS.md`, `CLAUDE.md`, `.github/copilot-instructions.md`, `.github/pull_request_template.md`) or the stage/data-overlay literal-color boundary.
- Updating committed visual regression goldens (`crates/studio-app/tests/visual_baselines/**`), the visual regression comparator/harness (`crates/studio-app/tests/visual_regression.rs`, `crates/studio-app/examples/snapshot/{headless,png_codec}.rs`), the static styling/contrast checkers (`xtask/src/ui_guard*`, `xtask/src/checks.rs`), or CI gate workflows (`.github/workflows/ci.yml`).
- **Current enforcement boundary**: `default_protect` on `main` blocks any PR with a failing `linux-x86_64` check (`design_contract`, `ui_guard`, `visual_regression`), `linux-x86_64-cli-example`, `license/cla`, or unresolved review thread. Because `bartekplus` is the sole repository collaborator (GitHub blocks PR self-approval) and the repository intentionally omits an environment-deployment approval gate, independent server-side sign-off for edits to protected files/goldens is currently a documented owner-permission policy rather than an automated GitHub block (tracked in `#375`).
