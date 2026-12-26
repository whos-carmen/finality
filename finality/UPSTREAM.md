# Upstream Sync Tracking (`horizon-rust/horizon`)

Finality is a standalone public repo sharing Git history with `horizon-rust/horizon`.

- **Current upstream base commit:** `0342a42bd8` (Minecraft 26.4.1, protocol 779, data version 5141; 25 December 2026)
- **Original upstream `AGENTS.md`:** archived at [`UPSTREAM_AGENTS.md`](UPSTREAM_AGENTS.md)
- **Upstream reference docs:** left untouched in `docs/` to avoid merge conflicts during syncs

## Disabled upstream GitHub Actions workflows

Policy: **no workflow runs unless the owner asks for one.** Every workflow in `.github/workflows/` is **disabled in the repository's Actions settings** (state `disabled_manually`). The files are upstream's copies (only Dependabot's action versions differ), so syncs do not conflict; disabling is a repo setting and survives a sync.

- Upstream's scheduled and push-triggered automation (release launcher, Mojang republish, parity runs, runner watch, issue/PR housekeeping) failed or idled here and only produced failure emails.
- **Newly added upstream workflows start enabled.** After each sync, disable any new workflow file: `gh api -X PUT repos/nihilitymeta/finality/actions/workflows/<id>/disable` (ids from `gh api repos/nihilitymeta/finality/actions/workflows`).
  An upstream workflow is only listed there once it is on `main` or has run. New with 26.4.1: `android-arm64.yml` and `published-mods.yml` (run on a push to `main`, the second on pull requests too), `daily-tests.yml` and `parity-catch-up.yml` (scheduled; they do nothing outside `horizon-rust/horizon`).
- **To do a run when asked:** enable that one workflow (`.../enable`), run it (`gh workflow run` or the Actions tab; a disabled workflow cannot be dispatched), then disable it again.
- **Finality's own workflows are the exception:** `finality-*.yml` (`finality-windows.yml`, `finality-linux.yml`) are owned by this repo, stay enabled, and run only by hand (`workflow_dispatch`; both call `finality-programs.yml`); see [`installing.md`](docs/installing.md#publishing-a-release).
- **Dependabot Updates** is a dynamic workflow driven by `.github/dependabot.yml` (monthly, `github-actions` ecosystem). It cannot be disabled through the workflows API; turn it off in the repo's Settings, Advanced Security, Dependabot version updates.

## Modified upstream files

Keep this table up to date whenever a Finality change edits a file outside `crates/finality-lua/`, `crates/finality-ui/`, `crates/finality-nav/`, `crates/finality-vfs/`, `crates/finality-computer/`, or `finality/`.

| File | Why it is modified |
| --- | --- |
| `Cargo.toml` | Adds `finality-computer`, `finality-lua`, `finality-ui`, `finality-nav`, and `finality-vfs` as workspace members |
| `Cargo.lock` | Lockfile entries for `finality-computer`, `finality-vfs`, `finality-nav`, `finality-lua` (`mlua`, `luau0-src`, `zip`, `flate2`) and `finality-ui` (`egui`, `egui-winit`, etc.) |
| `crates/horizon-client-lib/Cargo.toml` | Adds `finality-nav` for bounded reachability |
| `crates/horizon-client/src/mobs/path.rs` | Shares native neighbor evaluation between A* and reachability |
| `crates/horizon-client/src/mobs/path/tests.rs` | Terrain test of the reachability search |
| `crates/horizon-client/src/mobs/nav.rs` | Constructs a read-only finder using the current mob's movement profile |
| `crates/horizon-client/src/game/modding/native_goal_ticks/mod.rs` | Forwards area reads, bounded cover probes, rotation pose and standing body orders to goals; syncs applied body yaw |
| `crates/horizon-mod-vocab/src/block/fluid_capability.rs`, `crates/horizon-mod-vocab/src/block/unresolved_fluid.rs` | Hashable fluid resources and identities for generic logistics maps |
| `crates/horizon-mod-vocab/src/entity/goals.rs` | Adds Finality goal-backend reads for reachability, cover and rotation pose, and standing body orders |
| `crates/horizon-mod-host/Cargo.toml` | Adds `finality-lua` dependency |
| `crates/horizon-mod-host/src/lib.rs` | Re-exports `set_inspect_entity_handler`, `set_panel_op_handler`, `dispatch_panel_action_json`, and `read_package_asset` to bridge scripts to the UI, and `snapshot_entity_attachments` for saves |
| `crates/horizon-mod-host/src/loading.rs` | Registers `finality_lua` as a built-in mod and calls `finality_lua::register_packages(...)` once a load attempt stands (upstream retries without a mod that fails) |
| `crates/horizon-mod-package/src/content.rs` | Adds `horizon:mob`, `horizon:flying_mob`, `horizon:swimming_mob`, and `minecraft:dolphin` to `ENTITY_TEMPLATES` / `LIVING_TEMPLATES` |
| `crates/horizon-mod-package/src/content/entity_type.rs` | Adds `blank_ai: bool`, `backing_template()`, and `is_blank_ai()` |
| `crates/horizon-client-input/src/actions.rs` | Adds `Action::FinalityUiFocus` (`key.finality.ui_focus`, default `F8`) |
| `crates/horizon-client-input/src/keybinds.rs` | Adds `key.finality.ui_focus` to `HORIZON_MAPPINGS` and updates the 2 fallback-count tests |
| `crates/horizon-client-render/src/extras.rs` | Persists `finalityUiFocusKey` in `horizon-extras.txt` |
| `crates/horizon-client-render/src/settings.rs` | Loads/keeps/saves `key.finality.ui_focus` alongside `key.fullbright` |
| `crates/horizon-client-render/src/gfx.rs` | `Renderer::finality_overlay`, drawn on the HUD's target before present |
| `crates/horizon-client/Cargo.toml` | Adds `finality-ui` dependency and `finality-nav` for bounded cover rays; `finality-lua` is a test dependency |
| `crates/horizon-client/src/game/modding/native_goal_ticks/finality_navigation_tests.rs` | Integrated server tests of Luau goals selecting native paths and escaping to bounded cover, plus open/wall/gate/glass/unknown raycasts |
| `crates/horizon-client/src/game/modding/native_goal_ticks/finality_navigation_bench.rs` | Opt-in group navigation and 100/500-mob cover-query benchmarks in the integrated server fixture |
| `crates/horizon-client/src/game/modding/native_goal_ticks/finality_on_tick_tests.rs` | Integrated server test of `on_tick` on vanilla mobs and a mod's own, including same-tick save and unload |
| `crates/horizon-client/src/game/modding/native_goal_ticks/finality_attack_tests.rs` | Integrated server test of `mob:attack` on a mob, a player and refused targets |
| `crates/horizon-client/src/game/modding/native_goal_ticks/native_goal_ticks_tests.rs` | Test of the rotation pose; two helpers are visible to the Finality tests beside it |
| `crates/horizon-client/src/game/modding/native_goal_ticks/finality_social_tests.rs` | Integrated server tests and timing of 100 Luau goals with populated social snapshots and line-of-sight rays |
| `crates/horizon-client/assets/horizon/lang/en_us.json` | Adds translation string for `key.finality.ui_focus` |
| `crates/horizon-client/src/lib.rs` | Exposes `request_inspect_entity`, `push_panel_op_json`, `set_panel_action_handler`, `set_ui_asset_loader`, and `emit_panel_action_json` forwarding into `finality-ui`, and the entity attachment snapshot bridge |
| `crates/horizon-client/src/game.rs` | Adds `finality_ui` field, window-event intercept, and gives the renderer the overlay |
| `crates/horizon-client/src/game/interface/chat.rs` | Dispatches client-side `/inspect` command |
| `crates/horizon-client/src/game/interface/player_hooks.rs` | Registers `key.finality.ui_focus` (default `F8`, category `misc`) via `horizon_hooks::actions::register` |
| `crates/horizon-client/src/game/interface/pointer_capture.rs` | Refuses `capture(true)` while a Finality panel holds mouse focus and adds `capture_no_warp(bool)` and `screen_has_pointer()` |
| `crates/horizon-client/src/game/network/remote/apply_packet.rs` | Registers `/inspect` into `remote.chat_tree` so chat highlights it valid in multiplayer/integrated sessions |
| `crates/horizon-command/src/vanilla.rs` | Adds `register_finality_inspect` for the client's chat (servers do not have the command) and names it in `is_session_tool` |
| `crates/horizon-client/src/game/interface/finality_ui.rs` | Finality-owned `Game` glue for `/inspect`, NBT reads/authoritative `data modify` edits, crosshair lookup, panel op/action sync, and cursor focus toggling |
| `crates/horizon-client/src/game/administration/commands/mod.rs` | Widens `mod data;` visibility to `pub(in crate::game) mod data;` for `DataRef` reuse |
| `crates/horizon-client/src/mod_content.rs` | Uses `t.backing_template()` when building `entity_types_json` |
| `crates/horizon-client/src/mod_content/entity_sounds.rs` | Writes `template: t.backing_template()` and `blank_ai: true` (when `t.is_blank_ai()`) in `mod_entity_row` |
| `crates/horizon-client/src/mod_content/entity_sounds_tests.rs` | Adds `blank_ai: false` to two existing struct literals |
| `crates/horizon-client/src/mobs.rs` | Tracks `BLANK_AI_TYPES` side table and clears `mob.ai.goals` / `mob.ai.targets` before `part_goals::attach` |
| `crates/horizon-client/src/game/modding/mods/mod.rs` | Passes `t.backing_template().to_owned()` to `tracking::register_templates` |
| `crates/horizon-game/src/lib.rs` | Registers `request_inspect_entity`, the JSON panel bridges and the UI asset loader between `horizon_client` and `horizon_mod_host`, and the entity attachment snapshot bridge |
| `crates/horizon-client/src/game/world/persist.rs` | Includes pending script state in entity snapshots and excludes transient body orders |
| `crates/horizon-client/src/game/mobs/creatures/mod.rs` | Syncs ordered body yaw after positioning riders |
| `crates/horizon-client/src/mobs/control.rs` | Applies body orders to standing mobs with normal neck limits |
| `crates/horizon-client/src/game/network/remote/tick_entities.rs` | Draws a mob with the server's body yaw while its order applies |
| `crates/horizon-client/src/game/network/remote/attachment_query_tests.rs` | Client tick regression for a synced body order and its removal |
| `crates/horizon-client/src/game/modding/native_goal_ticks/finality_body_tests.rs` | Server tick regression for Luau body orders and their synced pose |
| `launcher/src/backend.rs` | `self_update_allowed()` also honours the compile-time `FINALITY_NO_SELF_UPDATE`, so Finality launchers never replace themselves with upstream's |
| `launcher/src/build_import.rs` | `label()` shows Finality imports as `Finality · <date>`; adds `is_finality()`; an import only takes a base for the Minecraft version its program plays |
| `launcher/src/developer_offline.rs` | `enabled()` also treats imported Finality builds as offline single-player (no sign-in); `FINALITY_ONLINE` opts out. `require_capability()` also refuses a build on another Minecraft version's game files |
| `launcher/src/lib.rs` | Registers the Finality-owned `finality_build` and `finality_update` modules |
| `launcher/src/launcher_play.rs` | `get_finality()`: downloads the newest Finality release and starts the normal import consent |
| `launcher/src/launcher_setup.rs` | Starts the Finality launcher update check (`finality_update::start_background_update`) beside the startup cleanup |
| `launcher/src/frame.rs`, `launcher/src/glass_settings.rs`, `launcher/src/blocks_chrome.rs` | The launcher version line shows `finality_update::version_label()` (the Finality release tag) |
| `launcher/src/glass_versions.rs`, `launcher/src/blocks_versions.rs` | A **Get Finality** button beside **Import a game build…** |

New Finality-only paths (not present upstream):
- `crates/finality-lua/`
- `crates/finality-ui/`, `crates/finality-nav/`, `crates/finality-vfs/`, `crates/finality-computer/`
- `finality/` (docs, upstream tracking, `examples/inspector_stick`)
- `launcher/src/finality_build.rs`, `launcher/src/finality_update.rs`
- `.github/workflows/finality-*.yml`, `packaging/flatpak/`, `.rgignore`
- Root `AGENTS.md` (Finality-owned; upstream copy archived at `finality/UPSTREAM_AGENTS.md`)

## Sync checklist

```sh
git remote add upstream https://github.com/horizon-rust/horizon.git   # once
git remote set-url --push upstream no_push                            # once

git fetch upstream
git checkout -b sync/horizon-$(git rev-parse --short upstream/main)
git merge upstream/main
```

After merging:
1. Keep Finality's `AGENTS.md` (optionally refresh `finality/UPSTREAM_AGENTS.md` for reference).
2. Regenerate `Cargo.lock` with Cargo (`cargo check -p finality-lua -p finality-ui`) rather than hand-merging it.
3. Check the **Modified upstream files** table above for moved hooks or signature changes.
4. Run verification:
   ```sh
   cargo test -p finality-lua
   cargo test -p horizon-client-input keybinds
   cargo test -p horizon-mod-package content::entity_type
   cargo build --profile fast -p horizon-game
   ```
5. Update **Current upstream base commit** at the top of this file and smoke-test `/inspect`, focus toggle, and your mod in-game.
6. With a new Minecraft version, change it where Finality's own files name it: `git grep -nF '<old version>' -- finality packaging/flatpak AGENTS.md`. Keep test results and timings out of the docs; they are out of date with the next change.
