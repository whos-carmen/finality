# `finality-lua` (Luau Scripting Runtime)

`crates/finality-lua/` is Finality's built-in sandboxed **Luau** runtime (`mlua` 0.12.3 with `luau`, `vendored`, `serialize`, `send`) for hot-reloadable mod scripts, custom mob AI goals, senses, events, and commands without recompiling Rust.

It stays **headless** (no `egui`, `wgpu`, or `winit` dependency). For the UI/dev-tools crate, see [`ui-devtools.md`](ui-devtools.md).

> **Single source of truth for the scripting API:** [`crates/finality-lua/types.luau`](../../crates/finality-lua/types.luau). Keep it updated alongside code changes and drop it into mod workspaces for Luau LSP autocomplete.

## Registration & lifecycle

- Registered as built-in mod `finality_lua` (`side = "both"`, `builtin = true`, `default_enabled = true`) in `crates/horizon-mod-host/src/loading.rs`.
- `finality_lua::register_packages(...)` collects all loaded content mod packages (unpacked folders and `.hmod` zip archives).
- Bundled scripts under `scripts/*.luau` and `scripts/*.lua` load into a single sandboxed Luau VM with shared `package.loaded` caching. Global variables are each mod's own; share between mods with `require("@other_mod/module")`.
- `loadstring`, `dofile`, and `loadfile` are stripped **before** calling `lua.sandbox(true)`.
- Hot reload: `/scripts reload [mod] [set]`, and automatically about a second after a script in an unpacked mod folder is saved. See [Reloading](#reloading).
- Optional UI bridges (registered once in `crates/horizon-game/src/lib.rs`, keeping `finality-lua` independent of `finality-ui`):
  - `horizon.inspect_entity(id, label?, player?)` opens the inspector for that player (everyone without one) through `set_inspect_entity_handler` on their client. When called inside an `entity_interact` handler, `finality-lua` returns `InteractionResult::Success` so vanilla entity menus (e.g. Wandering Trader) do not also open.
  - `horizon.panel.{set, open, close, toggle, remove, on_action}` sends declarative `PanelOp`s from the server's scripts to players' clients, which hand them to `finality-ui` via `set_panel_op_handler` and return `PanelAction`s via `dispatch_panel_action_json` (see [Players and servers](#players-and-servers)).
  - `horizon.ui.window(spec)` declares a window the mod styles and draws itself, over the same bridge (see [Custom windows](#custom-windows-horizonui)).

## Module layout

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | Built-in manifest (`MANIFEST_TOML`), `FinalityLua` `Hooks`, `LuauEntityPart`, `/scripts reload`, action/dirty-state flushing, optional `inspect_entity` callback |
| `src/runtime.rs` | `LuauRuntime`, sandboxing, `require` alias resolution (`@modkit`, `@<mod_id>/<path>`), `modkit` & `horizon` globals, `AiRegistry`, `call_isolated` |
| `src/reload.rs` | Script sets, and reloading only the mods and sets affected by a change |
| `src/ui_players.rs` | Which panels each player has and has open, what waits to be sent to them, and what later joiners get |
| `src/ui_net.rs` | The `finality_lua:ui` payload channel between server scripts and client UI |
| `src/ui.luau` | `horizon.ui`: window handles, canvas drawing and event callbacks over the panel bridge |
| `src/goals.rs` | `LuauGoal` implementing `mod_api::Goal`, `mob` proxy (`data`, `jump`, `look_at`, `navigate_to`, `delta_movement`, `attack`, senses, raycasting) |
| `src/navigation.rs` | Goal-only reachability snapshots, bounded cover candidate shortlist and destination scoring through `finality-nav` |
| `src/sight.rs` | Per-callback ray budget (32) and shared read caches behind `mob:has_line_of_sight`, `mob:raycast_blocks` and `mob:can_see` |
| `src/perception.rs` | `mob:can_see` and `mob:heard`, and the server's recent disturbances behind them: see [`perception.md`](perception.md) |
| `src/social.rs` | Social IDs, groups, signals and collective reports: see [`social.md`](social.md) |
| `src/live_world.rs` | `horizon.block`, `surface_height`, `raycast`, `raycast_blocks`, `has_line_of_sight`: live reads while a callback runs |
| `src/watchdog.rs` | Time and memory limits of scripts |
| `src/world_api.rs` | `WorldView` / `SnapshotWorldView`, `surface_height_at` (world-space Y from `Heightmap::MotionBlocking`), `raycast_blocks` & `has_line_of_sight` over `finality-nav`'s shared DDA |
| `src/state.rs` | `EntityAiState` (`Wire`) and `AI_STATE_ATTACHMENT` (`finality_lua:state`) with native nested NBT <-> JSON <-> Luau conversion |
| `src/scripts.rs` | Script discovery/loading from mod folders and `.hmod` archives |
| `src/scheduler.rs` | Persistent `game_time`, `horizon.after(ticks, fn)`, end-of-tick `PendingAction` queue |
| `src/computer.rs`, `src/computer/recovery.rs` | `horizon.computer`: computer blocks, their disks as world volumes, and `/recover` |
| `src/commands.rs` | `CommandSpec` parser/matcher bridging mod command syntax to `mod_api::Command` |
| `tests/smoke.rs` | Unit/smoke tests (`cargo test -p finality-lua`) |

## Reloading

| Command (operator level 2) | Reloads |
| --- | --- |
| `/scripts reload` | every mod's scripts |
| `/scripts reload my_mod` | one mod's scripts |
| `/scripts reload my_mod ai` | one of the mod's script sets |

Tab-complete offers the mods and sets that exist right now.

A mod names its sets in `scripts/init.luau`:

```lua
local M = require("@modkit").mod("my_mod")

M:script_set("ai", { "ai", "goals" }) -- scripts/ai.luau and everything in scripts/ai/ and scripts/goals/
M:script_set("panels", "ui/panels")
```

- Declaring a set runs the scripts it names, in order (`scripts/ai.luau`, or `scripts/ai/init.luau`). A folder with neither only says which files belong to the set; they load when something requires them.
- Declare a set before requiring any of its scripts. A script can be in one set only.
- A set owns everything its scripts register: goals, events, commands, `horizon.after` timers, panel listeners and `horizon.ui` windows. Reloading it clears and re-runs just that.
- Scripts in no set belong to the mod as a whole. Editing one reloads the whole mod; reloading a set leaves them, and their local state, alone.
- Whatever depends on the reloaded scripts reloads too: sets or mods that `require` one of them, and those scripting the same entity type. Keep one entity type's scripts in one set, and put helpers that several sets use outside the sets.
- A script that doesn't parse, or can't be read (it must be UTF-8), leaves the running version in place. One that fails while running stops its own set (or its mod, outside a set) until it is fixed; this also goes for launch, except that entity types a mod could not register then need a restart. Both are reported once, in chat for the command and in the log for saved files.
- Saved entity state is kept. New goals attach to mobs that spawn or load afterwards. Commands a reload adds or removes reach players right away.

## Melee attacks

Inside a `modkit.Goal` callback, `mob:attack(target)` deals the mob's own melee blow, as its vanilla melee goal would:
attack damage, held weapon and enchantments, knockback and the species' extra effects. `target` is an entity id or a
table with an `id`, such as `mob.nearest_player` or an entry of `mob:nearby()`.

```lua
tick = function(self, mob)
    local player = mob.nearest_player
    if not player then return end
    mob:navigate_to(player.position, 1.1)
    if vector.magnitude(player.position - mob.position) < 2 and self:every("bite", 20) then
        mob:attack(player)
    end
end,
```

- It checks neither reach nor a cooldown and does not swing the arm: the goal decides when a blow is due.
- The blow lands later in the same tick, once the mob's goals have run; the target's `on_hurt` and `on_death` run then.
  One callback deals one blow: the last `attack` counts.
- Nothing happens if the target is gone, is the mob itself, or is one the mob may not attack (a creative player, for
  example). A player is only found if it is the one the game has this mob look at on that tick.

## Looking and turning

`mob:look_at(target)` requests a head look; it does not immediately set a pose.
`mob.head_yaw`, `mob.head_pitch` and `mob.body_yaw` are server angles in degrees at callback entry, or `nil`
if the backend has no pose. `mob.yaw` is the entity's rotation, not the client's interpolated body angle.

A goal can hold a standing mob's body with `mob:hold_body()`, or turn it by the shortest path with
`mob:turn_body(yaw, degrees_per_tick?)`. The yaw must be finite; speed defaults to 10 and must be greater
than 0 and at most 180. The last request wins and lasts up to three mob ticks. Call it again in `tick`
to keep it active. Movement takes precedence. Orders do not control shulkers or mobs riding or carrying
another entity. The head still obeys the species' neck limit.

```lua
-- In a goal with the look flag:
tick = function(self, mob)
    local player = mob.nearest_player
    if player then
        mob:hold_body()
        mob:look_at(player.position)
    end
end,
```

Finality clients use the server's body yaw while the order applies; vanilla clients derive their own body pose.
The order is not saved. Without an order, the body's normal rotation takes over.

## Reading the world

| Function | Answers |
| --- | --- |
| `horizon.block(x, y, z)` | the block's id, nil where nothing is loaded |
| `horizon.surface_height(x, z)` | height of the ground |
| `horizon.raycast(player, range)` | what a player looks at, by name or UUID |
| `horizon.raycast_blocks(from, to)` | the first opaque block in between |
| `horizon.has_line_of_sight(from, to)` | whether there is none |

They read the world as it is, in the dimension of the mob or player the callback is about, else in the Overworld. All
but `raycast` take a dimension as last argument (`"minecraft:the_nether"`). The game closes
dimensions nobody is in; there, as in a chunk that is not loaded, nothing can be read. A ray is at most 256 blocks long
and ends where nothing is loaded. They raise an error while scripts load and in `on_hurt`, where there is no world to read.

In a goal, prefer `mob:block`, `mob:has_line_of_sight` and `mob:raycast_blocks`: those share what they read between rays.

## Entity callbacks

The `mob` of `E:on_tick`, `on_hurt`, `on_interact` and `on_death` has `id`, `kind`, `data` and `position`, and except in
`on_hurt` also `yaw`, `pitch`, `baby` and `dimension`. It has no methods. Changes to `data` are saved, as in a goal.
Return `true` from `on_interact` if that was all: the game then does nothing more with the click.

`on_tick` runs once in each tick of a living mob, vanilla's and your own alike, after the mob's own tick and its goals.
It runs for every loaded mob of the type, so keep it cheap; a goal runs only while it is chosen.

## Reachable destinations

See [Sight and hearing](perception.md) for directional vision, recent server events and a short-term memory example.

See [Social perception](social.md) for goal methods that expose group membership, local movement and calls, including bounded collective reports that carry a remembered subject position.

For a reusable decision helper that combines family bonds, separation, alarms and exploration, see the [herding example](../examples/herding/README.md).

In a `modkit.Goal` callback, call `mob:reachable_area(max_cost)` once when choosing a new destination. This synchronous search uses the mob's native walking, amphibious, swimming or flying neighbors. It does not change the current path or consume the mob's random stream. Event callbacks such as `on_tick` lack a live goal context.

```lua
-- Inside a goal's tick callback:
if mob.navigation_done and self:every("wander", 40) then
    local area = mob:reachable_area(7)
    if not area then return end
    local yaw = math.rad(mob.yaw)
    local target = area:choose_weighted(math.random(), {
        min_cost = 3,
        direction = vector.create(-math.sin(yaw), 0, math.cos(yaw)),
    })
    if target then mob:navigate_to(target, 0.8) end
end
```

- `max_cost` is a finite travel budget from 0 to 32. It includes native step distance and terrain penalties. A second scan in the same callback raises an error. Reuse the result; avoid scanning on every tick.
- `nil` means navigation cannot currently start. Otherwise `count` includes the origin. `truncated` indicates that additional candidates remained at the 1,024-node limit. A missing node only means it was absent from this bounded snapshot.
- `area:positions()` returns node centers (X/Z + 0.5, integer Y) ordered by travel cost. `area:contains(pos)` and `area:cost(pos)` floor each coordinate to a block. Missing costs are `nil`. For wide mobs, nodes identify the pathfinder's footprint corner. Physical position can differ from the node center.
- `area:best(options?)` returns the highest scoring destination, breaking ties in travel-cost order. `area:choose_weighted(draw, options?)` samples proportionally using a draw in `[0,1)`. Both exclude the start and return `nil` if no candidate qualifies.
- `min_cost` filters out shorter trips. `direction` is a preferred 3D heading; `toward` and `away` are world positions. Each preference multiplies the score by a factor from 0.05 to 1 based on heading alignment or straight-line distance. All preferences are optional. For custom scoring, iterate `positions()` instead.
- Queries describe loaded terrain, including locations outside sight. Apply `mob:has_line_of_sight()` separately if required. A snapshot can go stale after terrain changes; it does not reserve tiles or guarantee that a subsequent movement command will arrive.

### Cover candidates

Pass a last perceived threat position to the same scan to shortlist reachable
cover without another path search:

```lua
local area = mob:reachable_area(7, {
    cover_from = last_threat_position, -- where it was last seen/heard, not a live lookup
    cover_limit = 8, -- optional, 1..16
})
if not area then return end
for _, candidate in ipairs(area:cover() or {}) do
    if candidate.cover then
        -- candidate.position is reachable; candidate.cost is its path cost.
        -- candidate.distance is to the supplied threat point and
        -- candidate.progress is straight-line distance from the search origin.
        mob:navigate_to(candidate.position, 0.9)
        break
    end
end
```

When `cover_from` is present, the query selects up to `cover_limit` diverse
cells from the same reachable snapshot, then performs at most one ray per cell
from candidate eye height.
Rays are capped at 128 blocks and use the sight opacity rules (glass and water
are transparent). Each result has `position`, `cost`, `distance`, `progress`,
and exactly one of `cover`, `visible` or `unknown`:

- `cover`: an opaque block blocks the line to the supplied point.
- `visible`: the line is clear through loaded terrain.
- `unknown`: the line enters an unloaded chunk or the query is unavailable.
  Unknown is never treated as confirmed cover.

`area:cover()` returns `nil` when `cover_from` was not supplied, and an empty
table when the scan found no candidates. The query never reads a live entity
position; pass a position the animal actually perceived. Unreachable refuges
are absent because candidates come only from the reachable snapshot.

## Custom windows (`horizon.ui`)

For screens with their own look. `horizon.panel` remains the quick way to put stock widgets in a stock window.

```luau
local win = horizon.ui.window({
    id = "my_mod:map",
    size = { 400, 300 },
    style = { fill = "#101418", stroke = "#7dcfff", rounding = 12 },
})
win:canvas(function(g)
    g:circle(g.width / 2, g.height / 2, 40, "#7dcfff")
    g:text(8, 8, "Hello", { font = "my_mod:title", size = 20 })
end)
win:on("click", function(e) horizon.log(`{e.player.name}: {e.x}, {e.y}`) end)
```

### Players and servers

Scripts run on the server: a dedicated one, the LAN host, or the game itself in singleplayer. The same script works in all three. Every player has their own view of a window or panel, with its own size, position and open state.

- **For whom.** `win:open(player)` acts for one player, `win:open()` for everyone. The same goes for `close`, `toggle`, `redraw`, `focus`, `minimize`, `restore`, `set_pos(x, y, player)`, `set_size(w, h, player)`, and for `horizon.panel`'s `set(spec, player)`, `open(id, player)`, `close`, `toggle` and `remove`. A player is a player table, a name or a UUID. In a command, pass the command's `player`, or the window opens on everybody's screen.
- **Who did it.** Every event and panel action has `player`. The draw function runs once for each player who has the window open, with `g.player`; `win:viewers()` lists them.
- **State.** Keep what differs between players in a table keyed by `player.uuid`, and drop it on the `player_leave` event. `horizon.on("player_join", function(player) ... end)` is the place to open something for a player who arrives.
- **Joining later.** Windows and panels declared for everyone also reach players who join later. What was sent to one player is gone when they leave.
- **Trust.** The server ignores events for a window the player doesn't have open, so what you open only for operators can be used only by them. The rest of an event is whatever the client says: check a price, a distance or a permission in the callback, not in the drawing.
- **Delay.** A click or key takes a round trip to the server before the window changes, plus up to a tick on either side.
- **Install the mod on both sides** if it has fonts or images; clients read those from their own copy. Players without Finality can join and see no windows.
- Drawings are compressed, and a newer drawing replaces an unsent older one. Still, redraw when something changed, not every tick for everybody.

### Reference

- **Drawing.** The draw function runs when the window is first shown, whenever its player resizes it, and on `win:redraw()`; not every frame. What it drew stays on screen in between, so change your state and call `redraw()`. An error in it is shown in the window.
- **Shapes** take a colour or a table: `rect`, `circle` (`fill`, `stroke`, `width`, and `rounding` for `rect`), `line`, `path` (`color`, `width`; `closed = true` with `fill` makes a convex polygon), `text`, `image`, `clip` / `unclip`. Text with `advance = n` puts each character in its own `n`-wide cell, for terminal-like grids. A canvas that draws too much loses the rest, with a warning in the player's log.
- **Fonts and images** are named `"<mod_id>:<path>"` and read from the mod's own package: `assets/<mod_id>/font/<path>.ttf` (or `.otf`) and `assets/<mod_id>/textures/<path>.png`. A missing font falls back to monospace; a missing image draws nothing. Both log a warning.
- **Mouse** (`x`, `y`, `button`, `shift`, `ctrl`, `alt`): `mouse_down`, `mouse_up`, `click`, `mouse_move` (`dragging`; only while a button is held unless `hover = true`), `scroll` (`dx`, `dy` in lines).
- **Keyboard**, with `keyboard = true` in the canvas options: `key` (`key`, `pressed`, `repeat`, modifiers; names as in egui: `Enter`, `Backspace`, `Left`, `A`), `text` for typed characters, `paste`. Escape gives the keyboard back to the game unless `capture_escape = true`; the UI focus key (F8) always works.
- **Window events**: `move` (`x`, `y`), `resize` (`width`, `height` of the whole window; in canvas events they are the canvas's), `minimize`, `restore`, `close` (by the player), and `action` for widgets in `elements`.
- **Window methods**: `open`, `close`, `toggle`, `remove`, `set_pos`, `set_size`, `focus`, `minimize`, `restore` (these two need a title bar), and `set` for anything else in the declaration, such as `win:set({ style = ... })`.
- **Your own title bar**: `titlebar = false`, draw it, and list it in `drag_zones`.
- **Reload**: windows are declared again by the reloaded script and keep their place and open state. One that is no longer declared is removed.
- `horizon.feedback` in a UI callback answers the player who caused it. While singleplayer is paused, UI events wait.

Example: [`finality/examples/custom_ui/`](../examples/custom_ui/README.md).

## Persistence & runtime quirks

- **`mob.data`** is one live table per mob. Its goals and event callbacks share it, even across mods. Put mod-specific keys under your own mod id to avoid collisions. Change fields on the table, not `mob.data` itself.
- **Saving:** the game checks the table for changes at the end of a tick in which a callback used it, or earlier if the entity is being saved. Reloading scripts rebuilds the tables from plain data. The game stores that data in native NBT under `finality_lua:state`, not sent to clients or copied on death. Numeric keys stay numeric. Unsupported values (such as functions, buffers and cyclic references) are left out; vectors become `{ x, y, z }` and metatables are not kept. If not everything can be kept, the next callback gets a table built from the saved data. More than 50,000 values or a string beyond the NBT size limit leaves the previous save in place and logs a warning.
- **Goal `self`** is private to that goal instance. It can keep live values such as vectors and functions between callbacks, but is never saved with the mob. When the goal's definition is reloaded, only the fields that can be saved as plain data carry over. Do not retain the callback's `mob` or its methods.
- **Ordering:** `on_tick` runs after the mob's goals, so it sees their changes to `mob.data`.
- **What `mob:nearby()` and `mob:nearest()` see:** mobs come from a snapshot taken when their level's last tick ended, since the game has lent its mob list to the goals while they run. Everything else (players, items, projectiles) is read live.
- **Limits:** a callback, or a script that is loading, may run for 5 seconds and take 256 MiB more memory. One that goes beyond is stopped, and nothing of its mod (or script set) runs until it is reloaded.
- **Several mods on one entity type:** each has its own goals and callbacks and all of them run, in load order. Within a mod, a second `E:goals` or `E:on_tick` replaces the first.
- **`_G` is read-only:** Luau sandboxing freezes globals; share state across scripts via returned module tables, not `rawset(_G, ...)`.
- **`entity_interact` argument order:** listeners receive `(dimension, mob, player, held)`.
- **`horizon.ticks()`:** alias for `horizon.game_time()` backed by persistent world game time. It is already up to date in goals, `on_tick` and `player_tick`, so it goes up by one between ticks.
- **Player tables** (`mob.nearest_player`, `horizon.players()`, events, commands) have `position` (a vector) and the same position as `x`, `y` and `z`.

## Computers

`horizon.computer(block, options)` turns a mod's block into a working computer, and
`horizon.computer_lock(player, locked)` locks the one a player is using: see [`computers.md`](computers.md).
