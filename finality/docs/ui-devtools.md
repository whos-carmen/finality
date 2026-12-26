# `finality-ui` (`egui` Overlay & Dev Tools)

`crates/finality-ui/` is Finality's standalone **`egui`** shell for developer tools and complex in-game/multiplayer UIs. It has **no dependency on `finality-lua`**.

## Stack & renderer

- `egui 0.38.1` + `egui-winit 0.38.1` (matches Horizon's `winit 0.30.13`).
- Custom self-contained `wgpu 31.0.1` painter (`src/painter.rs`) because `egui-wgpu 0.38.1` targets `wgpu 30.0`. This also avoids major-version lockstep lag during Horizon upstream syncs.
- Supports **SDR** (`hdr_mode = 0.0`), **HDR10 PQ `Rgb10a2Unorm`** (`hdr_mode = 1.0`), and **scRGB `Rgba16Float`** (`hdr_mode = 2.0`), with uniform binding visibility `VERTEX_FRAGMENT`.
- Drawn right after the vanilla HUD and onto the same target: the game hands the overlay to `Renderer::finality_overlay` (`crates/horizon-client-render/src/gfx.rs`) before each frame. Horizon's HDR compositor and `horizon-ctl screenshot` therefore include it, and so does a mod that replaces `Renderer::render`.

## `/data` NBT Inspector

Collapsible, searchable recursive viewer/editor for `horizon_core::nbt::Tag` (`src/nbt_tree.rs`):
- Highlights and auto-expands `finality_lua:state`, `finality`, and `attachments`.
- Decodes `Tag::Float` / `Tag::Double` from IEEE-754 raw bits (`f32::from_bits` / `f64::from_bits`).
- Filter box for keys/values, **Copy** path buttons, **Auto** refresh, and inline editing for primitive values (`Byte`, `Short`, `Int`, `Long`, `Float`, `Double`, `String`).
- **Authoritative edits:** when `self.remote.is_some()` (integrated singleplayer server and multiplayer alike), edits are validated locally (SNBT + `NbtPath`) and sent via `self.send_command("data modify entity|block|storage ...")` so server-side state updates properly (editing only the local client copy makes mobs visually fall without taking fall damage). Direct `Game::set_data_of` is used only when there is no remote connection.

## Window, focus & input behavior

- **DPI-safe defaults:** inspector defaults to `default_pos([12, 12])`, `default_size([380, 340])`, `min_size([260, 160])`, constrained to screen bounds with a reserved footer height so resizing does not snap back at 2x DPI.
- **No-warp mouse focus:** `pointer_capture.rs` adds `capture_no_warp(bool)` and refuses `capture(true)` while any Finality panel holds mouse focus, preventing cursor teleports when toggling focus or opening via `/inspect` or the inspector stick.
- **Who gets the mouse:** in the world, an attached mouse belongs to the windows wherever it is. While a screen of the game is up (pause menu, container, Respawn), it is theirs only over a window. When the last window closes, the mouse goes back to the game, even if a docked panel still shows.
- **Held keys:** a release goes to whoever saw the press, so a key held while a window takes the keyboard does not stay held in the game.
- **`TextEdit` caret visibility:** `raw_input.focused` is forced `true` while `mouse_attached`, with a 2px white caret stroke, `request_focus()` on clicking `edit`, and `request_repaint()` while focused.
- **`/inspect` command tree:** registered via `register_finality_inspect` in `crates/horizon-command/src/vanilla.rs` (`build_for_features`, `session_tree`, `is_session_tool`) and `crates/horizon-client/src/game/network/remote/apply_packet.rs` (`remote.chat_tree`) so chat highlights it valid (white) with completion.
- **`F8` keybind:** registered via `horizon_hooks::actions::register` in `crates/horizon-client/src/game/interface/player_hooks.rs` (always registered alongside Fullbright because Horizon skips `HORIZON_MAPPINGS` once any crate calls `actions::register`).

## Controls & commands

| Action | Usage |
| --- | --- |
| Open on crosshair target / toggle | `/inspect` |
| Inspect entity by ID | `/inspect entity <id>` |
| Inspect block entity | `/inspect block <x> <y> <z>` |
| Inspect command storage | `/inspect storage <id>` |
| Toggle mouse focus | `/inspect focus` or rebindable key **`key.finality.ui_focus`** (default **F8**, Controls -> Key Binds -> Miscellaneous, persisted in `horizon-extras.txt` as `finalityUiFocusKey`) |
| Close | `/inspect close` (or window `X` button); leaving the world closes it too |

Crosshair inspection uses the engine's entity bounds and block raycast out to
32 blocks: a block at or before the entity hides it. This is a client-side
selection aid, not permission to read or edit remote server data. Server
permissions still apply to authoritative data commands.

### Test mod: Inspector Stick

See [`finality/examples/inspector_stick/`](../examples/inspector_stick/README.md) — adds `finality_inspector_stick:inspector_stick`. Right-clicking any entity opens the inspector panel for it (10-tick per-mob debounce) via the optional `horizon.inspect_entity` bridge registered in `crates/horizon-game/src/lib.rs`, suppressing vanilla entity menus.

## Architecture for future complex UIs

- Keep `finality-ui` decoupled from `finality-lua`.
- For multiplayer UIs, use `horizon.ui` / `horizon.panel` from server scripts ([`scripting.md`](scripting.md#players-and-servers)); a Rust subsystem can send its own payloads (`crates/horizon-mod-api/src/parts/payloads/`). Either way, validate what clients send on the server.

## Generic declarative panel schema (`src/panels.rs`)

Any Rust subsystem or headless scripting runtime (`finality-lua` via JSON callbacks wired once in `crates/horizon-game/src/lib.rs`) can declare floating windows or docked corner overlays without hardcoding mod concepts in `finality-ui`:

### `PanelSpec` fields
`id`, `title`, `open` (default `true`), `docked` (`"top_left" | "top_right" | "bottom_left" | "bottom_right"` or omitted for floating), `closable` (default `true`), `default_pos` (`[x, y]`), `default_size` (`[w, h]`), `min_size` (`[w, h]`), `elements` (`PanelElement[]`), `max_size`, `resizable`, `movable`, `titlebar` (all default `true` but `max_size`), `scroll` (default on, except with a canvas that fills the window), `style` (`PanelStyle`, `src/style.rs`: `fill`, `stroke`, `stroke_width`, `rounding`, `padding`, `spacing`, `shadow`, `text`, `accent`, `widget_fill`, `input_fill`, `font`, `font_size`), `window_events` (default `false`: also report `window_move`, `window_resize`, `window_minimize`, `window_restore`).

Colours are `"#rgb"`, `"#rrggbb"`, `"#rrggbbaa"` or `[r, g, b]` / `[r, g, b, a]`.

### `PanelOp` (`op` tag)
- `upsert` — create or update a `PanelSpec` (sent by `horizon.panel.set(spec)`). A changed `value` replaces what a checkbox, slider, number or text field shows, unless the player is dragging or typing in it
- `set_open` — `{ id, open }` (sent by `horizon.panel.open` / `close`)
- `toggle` — `{ id }` (sent by `horizon.panel.toggle`)
- `remove` — `{ id }` (sent by `horizon.panel.remove`)
- `set_rect` — `{ id, pos?, size? }`; `focus` — `{ id }`; `set_minimized` — `{ id, minimized }`
- `set_canvas` — `{ id, canvas, draw }`: replaces what a canvas shows, including with an empty draw list
- `sync` — `{ id }`: reports canvas sizes and the window rectangle again
- `reload_assets` — reads mod fonts and images again on next use
- `clear` — removes every panel; sent when a player joins and applied when they leave

### `PanelElement` (`type` tag)
- **Layouts:** `heading`, `text`, `separator`, `row` (`children`), `section` (`title`, `default_open`, `children`), `stat_grid` (`items`, `columns`), `button_grid` (`columns`, `buttons`)
- **Widgets:** `button`, `checkbox` (`command_on` / `command_off`), `slider` (`min`, `max`, `step`, `command_template` with `{value}`), `number_input` (`step`, `min`, `max`), `text_input` (`hint`, `submit_label`, `command_template` with `{value}`), `progress_bar` (`label`, `value`, `text`, `color`), `table` (`id`, `columns`, `rows`, `filterable`, `empty_text`)

- **`image`** (`image`, `width`, `height`, `tint`)
- **`canvas`** (`src/canvas.rs`; `id`, `width?`, `height?`, `keyboard`, `capture_escape`, `hover`, `drag_zones`, `draw`): a free-draw surface that fills the rest of its window unless given a size. It keeps its draw list between frames and emits `canvas_resize`, `canvas_mouse_down` / `_up` / `_move`, `canvas_click`, `canvas_scroll`, `canvas_key`, `canvas_text` and `canvas_paste`. `horizon.ui` in [`scripting.md`](scripting.md#custom-windows-horizonui) is the Luau API over it.

### Limits

What a server sends is bounded; the rest is left out with a warning in the client's log: 64 panels, 4,096 elements in a panel, and about 400,000 corners and characters in a canvas. A message may unpack to 8 MiB.

### Mod fonts and images

GNU Unifont is the last fallback for all font families, including mod fonts.

`src/assets.rs` resolves `"<mod_id>:<path>"` through a byte loader the host installs (`set_asset_loader`, wired in `crates/horizon-game/src/lib.rs` to `finality_lua::read_package_asset`), so this crate knows nothing about mod packages.

### `PanelAction` payload (emitted to `horizon.panel.on_action`)
`{ panel_id, widget_id, kind, value?, command? }`. When `command` is present, `horizon-client` runs it and also forwards the JSON action to `finality-lua`, which sends it to the server's scripts with `player` added. In someone else's world the server chose the command, not the player, so it runs like a clicked line of chat: the game asks first if it needs permissions.

### Example consumer
`scripts/finality/ui.lua` in `nihilitymeta/horizon-parasite-mod` (a private repository) defines 4 panels via `/finality ui [list|hud|tune|spawner|all]`: **Tracked Mobs** (with per-row **Locate** button), **Live Watch HUD** (with **Locate** button), **Mob Tuning**, and **Test Spawner**.
