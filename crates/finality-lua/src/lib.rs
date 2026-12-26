//! Sandboxed Luau scripting runtime for Horizon.
//!
//! Ships as an isolated built-in crate wired into `horizon-mod-host`. Each enabled mod
//! bundles its own Luau scripts under `scripts/*.luau` (or `.lua`), either inside an
//! unpacked mod folder (hot-reloadable) or a `.hmod` zip archive (reloaded on `/scripts reload`).

mod body;
pub mod commands;
pub mod goals;
mod live_world;
mod mob_data;
mod navigation;
mod perception;
pub mod reload;
pub mod runtime;
pub mod scheduler;
pub mod scripts;
mod sight;
mod social;
pub mod state;
mod computer;
mod ui_net;
pub mod ui_players;
mod watchdog;
pub mod world_api;

pub use commands::CommandSpec;
pub use goals::LuauGoal;
pub use reload::{ReloadReport, ScriptSet};
pub use runtime::LuauRuntime;
pub use scheduler::{PendingAction, Scheduler};
pub use scripts::{ScriptBundle, ScriptPackage, load_bundle};
pub use state::{AI_STATE_ATTACHMENT, EntityAiState};
pub use world_api::{NearbyEntitySnapshot, PlayerSnapshot, RaycastHit, SnapshotWorldView, WorldView, has_line_of_sight, raycast_blocks};

use mod_api::{
    self, AttachmentType, Command, CommandArgumentError, CommandArgumentKind, CommandArgumentType,
    CommandSender, CommandSuggestion, EntityJoinLevelEvent, EntityPart, EntityPartState,
    GoalRegistrar, Hooks, HostSide, LivingDeathEvent,
    LevelTickPostEvent, LivingIncomingDamageEvent, PlayerTickPostEvent, RegisterCommandsEvent, Registrar,
    RegistrationContext, RunModCommandEvent, ServerHost, ServerTickEvent, ServerTickPhase, Text,
};
use std::sync::{Arc, Mutex, OnceLock};

/// Manifest for registering `finality_lua` as a built-in mod in `horizon-mod-host`.
pub const MANIFEST_TOML: &str = r#"id = "finality_lua"
name = "Finality Luau Scripting Runtime"
version = "0.1.0"
description = "Sandboxed Luau runtime for hot-reloadable mod scripts, mob AI goals, senses, and commands"
api = "0.2"
side = "both"
capabilities = ["registries"]
builtin = true
default_enabled = true
"#;

static PACKAGES: OnceLock<Mutex<Vec<ScriptPackage>>> = OnceLock::new();
static RUNTIME: OnceLock<Result<Arc<Mutex<LuauRuntime>>, String>> = OnceLock::new();
static INSPECT_ENTITY_CB: OnceLock<fn(u32, String)> = OnceLock::new();
static PANEL_OP_CB: OnceLock<fn(String)> = OnceLock::new();

/// Registers the client's callback receiving the JSON-serialized `PanelOp`s the server sends.
pub fn set_panel_op_handler(cb: fn(String)) {
    let _ = PANEL_OP_CB.set(cb);
}

/// Takes a JSON-serialized `PanelAction` from this client's UI, to be sent to the scripts on
/// the server with the next client tick.
pub fn dispatch_panel_action_json(json: &str) {
    ui_net::queue_action(json);
}

/// Reads a font or image that a script named, such as `assets/my_mod/font/terminal.ttf`,
/// from that mod's own package.
pub fn read_package_asset(path: &str) -> Option<Vec<u8>> {
    let mod_id = path.strip_prefix("assets/")?.split('/').next()?;
    let packages = package_store().lock().unwrap_or_else(|e| e.into_inner());
    let package = packages.iter().find(|p| p.mod_id == mod_id)?;
    scripts::read_package_file(&package.path, path)
}

/// Registers a host-provided callback allowing scripts (e.g. dev sticks) to open an entity inspector.
pub fn set_inspect_entity_handler(cb: fn(u32, String)) {
    let _ = INSPECT_ENTITY_CB.set(cb);
}

std::thread_local! {
    static INSPECT_FIRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Notes that the running callback opened an inspector, so an interaction counts as handled.
pub(crate) fn note_inspect() {
    INSPECT_FIRED.with(|f| f.set(true));
}

fn package_store() -> &'static Mutex<Vec<ScriptPackage>> {
    PACKAGES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers mod packages whose bundled `scripts/*.luau` files should be loaded.
/// Called by `horizon-mod-host` before mod registration runs.
pub fn register_packages(packages: Vec<ScriptPackage>) {
    *package_store().lock().unwrap_or_else(|e| e.into_inner()) = packages;
}

/// Initializes or returns the shared process-wide Luau runtime.
pub fn runtime() -> Result<Arc<Mutex<LuauRuntime>>, String> {
    // Tried once: every hook asks.
    let runtime = RUNTIME.get_or_init(|| {
        let packages = package_store().lock().unwrap_or_else(|e| e.into_inner()).clone();
        Ok(Arc::new(Mutex::new(LuauRuntime::new(packages)?)))
    });
    runtime.clone()
}

/// Includes script mutations made before this entity was saved, even if the level's tick has not ended.
pub fn snapshot_entity_attachments(id: u32, attachments: &mut horizon_core::nbt::Compound) {
    let Some(Ok(rt)) = RUNTIME.get() else { return };
    let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
    let _ = rt.settle(id);
    let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = b.entity_states.get(&id).filter(|_| b.dirty_states.contains(&id)) else { return };
    let Ok(state) = state.encode_nbt() else { return };
    use horizon_core::nbt::Tag;
    let namespace = attachments.entry("finality_lua".into()).or_insert_with(|| Tag::Compound(Default::default()));
    if let Tag::Compound(namespace) = namespace {
        namespace.insert("state".into(), Tag::Compound([("value".into(), Tag::Compound(state))].into()));
    }
}

/// Reloads every mod's scripts, one mod's, or one of its script sets, while preserving entity
/// NBT state.
pub fn reload(mod_id: Option<&str>, set: Option<&str>) -> Result<ReloadReport, String> {
    let rt = runtime()?;
    let mut guard = rt.lock().unwrap_or_else(|e| e.into_inner());
    guard.reload(mod_id, set)
}

/// Returns the `ModEntry` installed by `horizon-mod-host`.
pub fn mod_entry() -> mod_api::ModEntry {
    mod_api::ModEntry::new("finality_lua", Box::new(FinalityLua))
}

/// Horizon `EntityPart` bound to every entity type registered by a Luau script.
struct LuauEntityPart {
    runtime: Arc<Mutex<LuauRuntime>>,
    kind: String,
}

/// The mob an entity event tells scripts about: `id`, `kind` and `data`, and where it is if the game can say.
struct EventMob {
    id: u32,
    table: mlua::Table,
}

impl EventMob {
    fn new(rt: &LuauRuntime, id: u32, kind: &str) -> mlua::Result<Self> {
        let table = rt.lua().create_table_with_capacity(0, 8)?;
        table.set("id", id)?;
        table.set("kind", kind)?;
        table.set("data", rt.mob_data(id)?)?;
        Ok(Self { id, table })
    }

    fn read(self, host: &dyn mod_api::Host, entity: mod_api::EntityRef) -> mlua::Result<Self> {
        let [yaw, pitch] = entity.rotation(host).unwrap_or_default();
        self.table.set("position", runtime::vec3_to_lua(entity.position(host).unwrap_or_default()))?;
        self.table.set("yaw", yaw)?;
        self.table.set("pitch", pitch)?;
        self.table.set("baby", host.living(entity).and_then(|living| living.baby(host)).unwrap_or(false))?;
        self.table.set("dimension", entity.level(host).and_then(|level| level.dimension().id(host)))?;
        Ok(self)
    }

    /// Keeps what callbacks changed in `data`. The next flush saves it with the entity.
    fn keep(&self, rt: &LuauRuntime) {
        rt.touched(self.id);
    }
}

#[mod_api::horizon_part]
impl EntityPart for LuauEntityPart {
    fn register_goals(&self, goals: &mut GoalRegistrar<'_>) {
        let entries = {
            let rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.registry
                .entities
                .get(&self.kind)
                .map(|ent| {
                    ent.goals
                        .iter()
                        .map(|g| (g.unit.clone(), g.priority, g.name.clone(), g.flags))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        for (mod_id, priority, name, flags) in entries {
            log::debug!("[finality_lua] attached goal {name} (prio {priority}) to {}", self.kind);
            goals.add_goal(
                priority,
                LuauGoal::new(self.runtime.clone(), mod_id, self.kind.clone(), name, flags),
            );
        }
    }
}

impl EntityPartState for LuauEntityPart {
    type Data = EntityAiState;
    const DATA: &'static AttachmentType<EntityAiState> = &AI_STATE_ATTACHMENT;
}

/// The `<mod> [set]` argument of `/scripts reload`. Completions come from the scripts as they
/// are now, so mods and sets added by a reload are offered right away.
struct ReloadTarget;

impl CommandArgumentType for ReloadTarget {
    fn kind(&self) -> CommandArgumentKind {
        CommandArgumentKind::Greedy
    }

    fn parse(&self, input: &str) -> Result<String, CommandArgumentError> {
        if input.split_whitespace().count() > 2 {
            return Err(CommandArgumentError::new(Text::literal("Expected a mod and one of its script sets")));
        }
        Ok(input.trim().to_owned())
    }

    fn suggest(&self, _: Option<&CommandSender>, prefix: &str) -> Vec<CommandSuggestion> {
        let Ok(rt) = runtime() else {
            return Vec::new();
        };
        let targets = rt.lock().unwrap_or_else(|e| e.into_inner()).reload_targets();
        complete_target(&targets, prefix)
            .into_iter()
            .map(|(start, word)| CommandSuggestion::new(word).replacing_from(start))
            .collect()
    }
}

/// The words that fit where `prefix` ends, and the byte each replaces from.
fn complete_target(targets: &[(String, Vec<String>)], prefix: &str) -> Vec<(usize, String)> {
    let (start, words) = match prefix.split_once(' ') {
        None => (0, targets.iter().map(|(id, _)| id).collect::<Vec<_>>()),
        Some((mod_id, _)) => {
            let sets = targets.iter().filter(|(id, _)| id == mod_id).flat_map(|(_, sets)| sets);
            (mod_id.len() + 1, sets.collect())
        }
    };
    words.into_iter().filter(|w| w.starts_with(&prefix[start..])).map(|w| (start, w.clone())).collect()
}

/// Top-level `Hooks` implementation installed by `horizon-mod-host`.
#[derive(Default)]
pub struct FinalityLua;

/// A short notice above the hotbar.
fn tell(host: &mut dyn ServerHost, player: u128, text: String) {
    if let Some(player) = host.player(player) {
        let _ = player.action_bar(host, mod_api::Text::literal(text));
    }
}

/// Tell scripts that a player uses a computer, or that its screen changed. Filtered by block.
/// Shows players what their computers' screens show now, and ends the use of those they left.
fn update_computers(host: &mut dyn ServerHost, rt: &Mutex<LuauRuntime>, levels: &[mod_api::LevelRef]) {
    let windows = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        if b.registry.computers.is_empty() {
            return;
        }
        let windows = b.registry.computers.values().map(|c| &c.window);
        let viewers = windows.map(|w| (w, b.ui.viewers(w)));
        let pairs = viewers.flat_map(|(w, v)| v.into_iter().map(move |(uuid, _)| (uuid, w.clone())));
        pairs.collect()
    };
    let players: Vec<_> = levels.iter().flat_map(|level| world_api::collect_players(host, *level)).collect();
    for (uuid, block, update) in computer::poll(&players, &windows) {
        let (event, screen) = match update {
            computer::Update::Screen(screen) => ("computer_screen", screen),
            computer::Update::Close => ("computer_close", serde_json::Value::Null),
        };
        computer_event(host, event, &uuid, &block, &screen);
    }
}

fn computer_event(host: &mut dyn ServerHost, event: &str, uuid: &str, block: &str, screen: &serde_json::Value) {
    let (Ok(rt), Ok(id)) = (runtime(), uuid::Uuid::parse_str(uuid)) else {
        return;
    };
    let Some(player) = host.player(id.as_u128()) else {
        return;
    };
    let snap = world_api::snapshot_player(host, player);
    let actions = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let screen = state::json_to_lua_value(rt.lua(), screen);
        match (runtime::player_to_lua(rt.lua(), &snap), screen) {
            (Ok(table), Ok(screen)) => {
                let call = || rt.dispatch_event(event, Some(block), (table, screen, block));
                rt.with_world(host, player.level(host), call)
            }
            _ => Vec::new(),
        }
    };
    flush_actions(host, actions);
    ui_net::flush(host, &rt);
}

#[mod_api::horizon_mod]
impl Hooks for FinalityLua {
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        r.register_command_argument("reload_target", ReloadTarget);
        ui_net::register(r);
        let rt = match runtime() {
            Ok(rt) => rt,
            Err(err) => {
                log::error!("[finality_lua] failed to initialize Luau runtime: {err}");
                return;
            }
        };
        let (kinds, computers) = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            let computers: Vec<_> = b.registry.computers.keys().cloned().collect();
            (b.registry.entity_kinds(), computers)
        };
        computer::register(r, computers);
        for kind in kinds {
            let part = LuauEntityPart {
                runtime: rt.clone(),
                kind: kind.clone(),
            };
            if let Err(err) = r.entity_part_with_state(&kind, part) {
                log::warn!("[finality_lua] could not attach state to {kind}: {err}");
                r.entity_part(
                    &kind.clone(),
                    LuauEntityPart {
                        runtime: rt.clone(),
                        kind,
                    },
                );
            }
        }
    }

    fn block_drops(
        &self,
        level: &dyn mod_api::LevelHost,
        event: &mut mod_api::BlockDropsEvent<'_>,
    ) -> mod_api::Flow {
        computer::drops(level, event);
        mod_api::Flow::Continue
    }

    /// Without this the client would show the item in hand as placed.
    fn use_item_on_block(
        &self,
        host: mod_api::HostSide<'_>,
        event: &mut mod_api::UseItemOnBlockEvent<'_>,
    ) -> mod_api::Flow {
        computer::predict_use(host, event)
    }

    /// The entities of a level only answer while the game has that level in hand, which at the end of the server
    /// tick is the first one alone: each level's mobs are seen and saved here.
    fn level_tick_post(&self, host: HostSide, event: &mut LevelTickPostEvent) {
        let (HostSide::Server(host), Ok(rt)) = (host, runtime()) else {
            return;
        };
        let entities = world_api::collect_all_entities(host, event.level);
        {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.level_entities.retain(|(level, _)| *level != event.level);
            b.level_entities.push((event.level, entities));
        }
        flush_dirty_states(host, &rt);
    }

    /// The game keeps no list of what ticks unless someone asks, so only while a script has an `on_tick`.
    fn entity_tick_listened(&self, _: &mut dyn ServerHost, event: &mut mod_api::EntityTickListenedEvent) {
        if let Ok(rt) = runtime() {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            event.listened |= b.registry.entities.values().any(|def| !def.on_tick.is_empty());
        }
    }

    /// `on_tick`, for vanilla's entities and those of mods alike: `general_entity_tick` leaves out vanilla's. What it
    /// changes in `mob.data` is saved as the level's tick ends.
    fn entity_tick_post(&self, host: &mut dyn ServerHost, event: &mut mod_api::EntityTickPostEvent<'_>) {
        let Ok(rt) = runtime() else {
            return;
        };
        let (callbacks, known) = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let callbacks = rt.callbacks(event.kind, |def| &def.on_tick);
            if callbacks.is_empty() {
                return;
            }
            (callbacks, rt.knows_mob(event.entity))
        };
        // Gone in its own tick, or dying: `on_death` was the last scripts hear of it.
        let Some(entity) = host.entity(event.entity) else {
            return;
        };
        if host.living(entity).and_then(|living| living.health(host)).is_some_and(|health| health <= 0.0) {
            return;
        }
        // Read only if not in memory, where a goal may have changed it earlier in this tick.
        let saved = (!known).then(|| LuauEntityPart::state(host, entity).unwrap_or_default());
        let level = entity.level(host);
        let now = level.and_then(|level| level.game_time(host));
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).scheduler.catch_up(now);
        if let Some(saved) = saved {
            rt.load_mob(event.entity, saved);
        }
        let mob = EventMob::new(&rt, event.entity, event.kind).and_then(|mob| mob.read(host, entity));
        if let Ok(mob) = mob {
            rt.with_world(host, level, || {
                for (unit, func) in callbacks {
                    rt.call_isolated(&unit, &format!("{}::on_tick", event.kind), func, &mob.table);
                }
            });
            mob.keep(&rt);
        }
    }

    fn server_tick(&self, host: &mut dyn ServerHost, event: &mut ServerTickEvent<'_>) {
        let ServerTickPhase::ServerTickEnd { world_running } = event.phase else {
            return;
        };
        let Ok(rt) = runtime() else {
            return;
        };
        // Also under `/tick freeze`: windows and computers go on working in a frozen world.
        ui_net::next_tick(host, &rt);
        let levels = host.levels().list_levels();
        update_computers(host, &rt, &levels);
        if !world_running {
            return;
        }
        let live_game_time = levels
            .first()
            .and_then(|lvl| lvl.game_time(host))
            .map(|t| t.max(0) as u64);

        // Refresh live online player and entity snapshots across loaded levels.
        let mut players = Vec::new();
        let mut populations = Vec::new();
        let mut entities = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).level_entities)
        };
        for level in &levels {
            let local = world_api::collect_players(host, *level);
            players.extend(local.iter().cloned());
            // None for a level that did not tick: its mobs' goals did not run either.
            let ticked = entities.iter_mut().find(|(ticked, _)| ticked == level);
            let entities = ticked.map(|(_, entities)| std::mem::take(entities)).unwrap_or_default();
            populations.push((*level, local, entities));
        }
        let mut commands_changed = false;
        let actions = {
            let mut rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            {
                rt.publish_population(populations);
                let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.call_context.world = Box::new(world_api::SnapshotWorldView {
                    players,
                    ..Default::default()
                });
            }
            let tick = live_game_time
                .unwrap_or_else(|| rt.bridge().lock().unwrap().scheduler.game_time().saturating_add(1));
            // Check unpacked dev mod folders for edits once per second (every 20 ticks).
            if tick % 20 == 0 {
                match rt.reload_if_changed() {
                    Ok(report) => {
                        if !report.reloaded.is_empty() {
                            log::info!("[finality_lua] scripts changed; reloaded {}", report.reloaded.join(", "));
                        }
                        for err in report.errors {
                            log::warn!("[finality_lua] hot-reload: {err}");
                        }
                        commands_changed = report.commands_changed;
                        if !report.reloaded.is_empty() {
                            computer::show_again();
                        }
                    }
                    Err(err) => log::warn!("[finality_lua] hot-reload skipped: {err}"),
                }
            }
            rt.with_world(host, None, || rt.tick_scheduler(Some(tick)))
        };
        if commands_changed {
            host.commands().refresh_commands();
        }
        flush_actions(host, actions);
        flush_dirty_states(host, &rt);
        ui_net::flush(host, &rt);
    }

    fn player_logged_in(&self, host: &mut dyn ServerHost, event: &mut mod_api::PlayerLoggedInEvent<'_>) {
        let (Some(player), Ok(rt)) = (host.player(event.player), runtime()) else {
            return;
        };
        let snap = world_api::snapshot_player(host, player);
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).ui.join(&snap.uuid, &snap.name);
            match runtime::player_to_lua(rt.lua(), &snap) {
                Ok(table) => rt.with_world(host, player.level(host), || rt.dispatch_event("player_join", None, table)),
                Err(_) => Vec::new(),
            }
        };
        flush_actions(host, actions);
        ui_net::flush(host, &rt);
    }

    fn player_leaving(&self, host: &mut dyn ServerHost, event: &mut mod_api::PlayerLeavingEvent<'_>) {
        let (Some(player), Ok(rt)) = (host.player(event.player), runtime()) else {
            return;
        };
        let snap = world_api::snapshot_player(host, player);
        computer::leave(&snap.uuid);
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            {
                let bridge = rt.bridge();
                let mut b = bridge.lock().unwrap_or_else(|e| e.into_inner());
                b.ui.leave(&snap.uuid);
            }
            match runtime::player_to_lua(rt.lua(), &snap) {
                Ok(table) => rt.with_world(host, player.level(host), || rt.dispatch_event("player_leave", None, table)),
                Err(_) => Vec::new(),
            }
        };
        flush_actions(host, actions);
    }

    fn client_tick_post(&self, host: &mut dyn mod_api::ClientHost, _: &mut mod_api::ClientTickPostEvent) {
        ui_net::send_actions(host);
    }

    fn client_disconnecting(&self, _: &dyn mod_api::ClientHost, _: &mut mod_api::ClientDisconnectingEvent) {
        ui_net::disconnected();
    }

    fn vanilla_game_event(
        &self,
        host: &mut dyn ServerHost,
        event: &mut mod_api::VanillaGameEventEvent<'_>,
    ) -> mod_api::Flow {
        if let Some(level) = host.level(event.dimension)
            && let Ok(rt) = runtime()
        {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            rt.observe_game_event(level, event.event, event.pos, event.cause);
        }
        mod_api::Flow::Continue
    }

    fn server_started(&self, host: &mut dyn ServerHost, _: &mut mod_api::ServerStartedEvent) {
        computer::start(host);
        if let Ok(rt) = runtime() {
            let time = host.levels().list_levels().first().and_then(|level| level.game_time(host));
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.scheduler.enter_world(time.unwrap_or(0).max(0) as u64);
        }
    }

    fn server_stopped(&self, _: &mut dyn ServerHost, _: &mut mod_api::ServerStoppedEvent) {
        computer::stop();
        if let Ok(rt) = runtime() {
            let rt = rt.lock().unwrap();
            rt.forget_mobs();
            let mut b = rt.bridge().lock().unwrap();
            b.social = Default::default();
            b.ui.clear_players();
            b.call_context = Default::default();
        }
    }

    fn entity_leave_level(&self, _: &mut dyn ServerHost, event: &mut mod_api::EntityLeaveLevelEvent<'_>) {
        if let Ok(rt) = runtime() {
            rt.lock().unwrap().forget_mob(event.entity);
        }
    }

    fn register_commands(&self, _host: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        event.commands.push(Command::op("scripts reload [what:finality_lua:reload_target]", 2));
        event.commands.extend(computer::recovery::commands());
        if let Ok(rt) = runtime() {
            let specs = rt.lock().unwrap_or_else(|e| e.into_inner()).command_specs();
            for spec in specs {
                event.commands.push(spec.to_horizon_command());
            }
        }
    }

    fn run_mod_command(
        &self,
        host: &mut dyn ServerHost,
        event: &mut RunModCommandEvent<'_>,
    ) -> mod_api::Flow {
        if computer::recovery::run(host, event.command) {
            return mod_api::Flow::Cancel;
        }
        if event.command.literals == ["scripts", "reload"] {
            let what = event.command.arguments.iter().find_map(|arg| match &arg.value {
                mod_api::CommandArgumentValue::Custom { value, .. } => Some(value.as_str()),
                _ => None,
            });
            let mut words = what.unwrap_or_default().split_whitespace();
            let report = reload(words.next(), words.next()).unwrap_or_else(|err| ReloadReport {
                errors: vec![err],
                ..Default::default()
            });
            if !report.reloaded.is_empty() {
                computer::show_again();
                let text = format!("Reloaded scripts: {}", report.reloaded.join(", "));
                let _ = host.commands().feedback(Text::literal(text));
            }
            for err in report.errors {
                let _ = host.commands().failure(Text::literal(format!("Script reload: {err}")));
            }
            if report.commands_changed {
                host.commands().refresh_commands();
            }
            return mod_api::Flow::Cancel;
        }
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let (matched, feedback, actions) = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let player_tbl = host.players().acting_player().and_then(|p| {
                let snap = world_api::snapshot_player(host, p);
                runtime::player_to_lua(rt.lua(), &snap).ok()
            });
            let level = event.command.dimension.id(host).and_then(|dimension| host.level(&dimension));
            let permission = event.source.permission().level();
            rt.with_world(host, level, || rt.dispatch_command(event.command, permission, player_tbl))
        };
        for line in feedback {
            let _ = host.commands().feedback(Text::literal(line));
        }
        flush_actions(host, actions);
        ui_net::flush(host, &rt);
        if matched {
            mod_api::Flow::Cancel
        } else {
            mod_api::Flow::Continue
        }
    }

    fn entity_join_level(
        &self,
        host: &mut dyn ServerHost,
        event: &mut EntityJoinLevelEvent<'_>,
    ) -> mod_api::Flow {
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let tracked = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.registry.entities.contains_key(event.kind)
        };
        if tracked && let Some(entity_ref) = host.entity(event.entity) {
            if let Ok(Some(saved)) = LuauEntityPart::state_existing(host, entity_ref) {
                rt.lock().unwrap_or_else(|e| e.into_inner()).load_mob(event.entity, saved);
            }
        }
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let callbacks = rt.callbacks(event.kind, |def| &def.on_spawned);
            if !callbacks.is_empty()
                && let Ok(ev_tbl) = rt.lua().create_table()
            {
                let entity = host.entity(event.entity);
                let pos = entity.and_then(|e| e.position(host)).unwrap_or([0.0; 3]);
                let _ = ev_tbl.set("kind", event.kind);
                let _ = ev_tbl.set("position", runtime::vec3_to_lua(pos));
                let _ = ev_tbl.set("x", pos[0]);
                let _ = ev_tbl.set("y", pos[1]);
                let _ = ev_tbl.set("z", pos[2]);
                let _ = ev_tbl.set("natural", !event.loaded_from_disk);
                rt.with_world(host, entity.and_then(|e| e.level(host)), || {
                    for (unit, func) in callbacks {
                        rt.call_isolated(&unit, &format!("{}::on_spawned", event.kind), func, &ev_tbl);
                    }
                });
            }
            let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
            b.scheduler.take_actions()
        };
        flush_actions(host, actions);
        mod_api::Flow::Continue
    }

    fn living_incoming_damage(
        &self,
        _level: &mut dyn mod_api::LevelRandomHost,
        event: &mut LivingIncomingDamageEvent<'_>,
    ) -> mod_api::Flow {
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let callbacks = rt.callbacks(event.kind, |def| &def.on_hurt);
        if !callbacks.is_empty()
            && let Ok(id) = u32::try_from(event.entity)
            && let Ok(mob) = EventMob::new(&rt, id, event.kind)
            && let Ok(hit_tbl) = rt.lua().create_table()
        {
            let _ = mob.table.set("position", runtime::vec3_to_lua(event.victim.position));
            let _ = hit_tbl.set("causing", event.source.causing);
            for (unit, func) in callbacks {
                rt.call_isolated(&unit, &format!("{}::on_hurt", event.kind), func, (&mob.table, &hit_tbl));
            }
            mob.keep(&rt);
        }
        mod_api::Flow::Continue
    }

    fn living_death(
        &self,
        host: &mut dyn ServerHost,
        event: &mut LivingDeathEvent<'_>,
    ) -> mod_api::Flow {
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let callbacks = rt.callbacks(event.kind, |def| &def.on_death);
            if !callbacks.is_empty()
                && let Ok(mob) = EventMob::new(&rt, event.entity, event.kind)
                && let Ok(cause_tbl) = rt.lua().create_table()
            {
                let entity = host.entity(event.entity);
                let mob = match entity {
                    Some(entity) => mob.read(host, entity).ok(),
                    None => Some(mob),
                };
                let _ = cause_tbl.set("causing", event.source.causing);
                if let Some(mob) = mob {
                    rt.with_world(host, entity.and_then(|e| e.level(host)), || {
                        for (unit, func) in callbacks {
                            rt.call_isolated(&unit, &format!("{}::on_death", event.kind), func, (&mob.table, &cause_tbl));
                        }
                    });
                    mob.keep(&rt);
                }
            }
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).scheduler.take_actions()
        };
        flush_actions(host, actions);
        mod_api::Flow::Continue
    }

    fn entity_interact(
        &self,
        host: HostSide,
        event: &mut mod_api::EntityInteractEvent<'_>,
    ) -> Option<mod_api::InteractionResult> {
        INSPECT_FIRED.with(|f| f.set(false));
        let HostSide::Server(server) = host else {
            return None;
        };
        let Ok(rt) = runtime() else {
            return None;
        };
        let mut handled = false;
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let lua = rt.lua();
            let server: &dyn ServerHost = server;
            let who = server.players().acting_player();
            let player = who.and_then(|p| runtime::player_to_lua(lua, &world_api::snapshot_player(server, p)).ok());
            let player = player.map_or(mlua::Value::Nil, mlua::Value::Table);
            let id = u32::try_from(event.entity).ok()?;
            let entity = server.entity(id);
            let mob = EventMob::new(&rt, id, event.kind).and_then(|mob| match entity {
                Some(entity) => mob.read(server, entity),
                None => Ok(mob),
            });
            let (Ok(mob), Ok(held)) = (mob, lua.create_table()) else {
                return None;
            };
            if let Some(stack) = event.stack {
                let _ = held.set("item", stack.item().id(server));
            }
            let actions = rt.with_world(server, entity.and_then(|e| e.level(server)), || {
                for (unit, func) in rt.callbacks(event.kind, |def| &def.on_interact) {
                    let args = (&mob.table, &player, &held);
                    let answer = rt.call_isolated(&unit, &format!("{}::on_interact", event.kind), func, args);
                    handled |= matches!(answer, Some(mlua::Value::Boolean(true)));
                }
                rt.dispatch_event(
                    "entity_interact",
                    Some(event.kind),
                    (event.dimension, mob.table.clone(), player.clone(), held.clone()),
                )
            });
            mob.keep(&rt);
            actions
        };
        flush_actions(server, actions);
        if INSPECT_FIRED.with(|f| f.replace(false)) || handled {
            Some(mod_api::InteractionResult::Success)
        } else {
            None
        }
    }

    fn player_tick_post(&self, host: HostSide, event: &mut PlayerTickPostEvent) {
        let HostSide::Server(server) = host else {
            return;
        };
        let Ok(rt) = runtime() else {
            return;
        };
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let lua = rt.lua();
            // Goals only run every other tick, so they may not have moved the clock on yet.
            let now = event.player.level(server).and_then(|level| level.game_time(server));
            rt.bridge().lock().unwrap_or_else(|e| e.into_inner()).scheduler.catch_up(now);
            let snap = world_api::snapshot_player(server, event.player);
            if let Ok(p_tbl) = runtime::player_to_lua(lua, &snap) {
                rt.with_world(server, event.player.level(server), || rt.dispatch_event("player_tick", None, p_tbl))
            } else {
                Vec::new()
            }
        };
        flush_actions(server, actions);
    }

    fn right_click_item(
        &self,
        host: HostSide,
        event: &mut mod_api::RightClickItemEvent<'_>,
    ) -> mod_api::Flow {
        let HostSide::Server(server) = host else {
            return mod_api::Flow::Continue;
        };
        let Ok(rt) = runtime() else {
            return mod_api::Flow::Continue;
        };
        let item_id = event
            .click
            .stack
            .item()
            .id(server);
        let actions = {
            let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
            let lua = rt.lua();
            if let Ok(item_tbl) = lua.create_table() {
                let _ = item_tbl.set("id", item_id.as_str());
                let level = server.players().acting_player().and_then(|p| p.level(server));
                let player_val = server
                    .players()
                    .acting_player()
                    .and_then(|p| {
                        let snap = world_api::snapshot_player(server, p);
                        runtime::player_to_lua(lua, &snap).ok()
                    })
                    .map(mlua::Value::Table)
                    .unwrap_or(mlua::Value::Nil);
                rt.with_world(server, level, || {
                    rt.dispatch_event("item_use", Some(item_id.as_str()), (item_tbl, player_val))
                })
            } else {
                Vec::new()
            }
        };
        flush_actions(server, actions);
        mod_api::Flow::Continue
    }
}

/// Drains deferred Luau `PendingAction`s against an authoritative `&mut dyn ServerHost`.
fn flush_actions(host: &mut dyn ServerHost, actions: Vec<PendingAction>) {
    for action in actions {
        match action {
            PendingAction::RunCommand { command } => {
                let _ = host.commands().run_command(&command);
            }
            PendingAction::Feedback { text } => {
                let _ = host.commands().feedback(Text::literal(text));
            }
            PendingAction::Tell { who, text } => {
                // Safe server-level chat delivery without shelling out to raw commands where possible.
                let _ = host
                    .commands()
                    .run_command(&format!("tellraw {who} {}", serde_json::json!({ "text": text })));
            }
            PendingAction::ActionBar { who, text } => {
                let _ = host.commands().run_command(&format!(
                    "title {who} actionbar {}",
                    serde_json::json!({ "text": text })
                ));
            }
            PendingAction::Title { who, slot, text } => {
                let _ = host.commands().run_command(&format!(
                    "title {who} {slot} {}",
                    serde_json::json!({ "text": text })
                ));
            }
            PendingAction::Summon {
                dimension,
                kind,
                pos,
            } => {
                // `ServerHost::summon` only reaches the level being ticked. The `{}` keeps the
                // mob as given, without random equipment or age.
                let [x, y, z] = pos;
                let _ = host.commands().run_command(&format!("execute in {dimension} run summon {kind} {x} {y} {z} {{}}"));
            }
            PendingAction::GiveItems {
                player,
                item_id,
                count,
            } => {
                let _ = host
                    .commands()
                    .run_command(&format!("give {player} {item_id} {count}"));
            }
        }
    }
}

/// Commits what scripts changed in `mob.data` into each entity's native NBT attachment map.
fn flush_dirty_states(host: &mut dyn ServerHost, rt: &Arc<Mutex<LuauRuntime>>) {
    let dirty: Vec<u32> = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        b.dirty_states.union(&b.touched).copied().collect()
    };
    // An entity of another level stays dirty until that level's turn; one that is gone was forgotten when it left.
    let here: Vec<_> = dirty.into_iter().filter_map(|id| Some((id, host.entity(id)?))).collect();
    if here.is_empty() {
        return;
    }
    let pending: Vec<(u32, mod_api::EntityRef, EntityAiState)> = {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        here.into_iter()
            .filter_map(|(id, entity)| {
                let _ = rt.settle(id);
                let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
                b.dirty_states.remove(&id).then(|| b.entity_states.get(&id).cloned()).flatten().map(|state| (id, entity, state))
            })
            .collect()
    };
    let mut retry = Vec::new();
    for (id, entity, state) in pending {
        match host.entity_residency(entity) {
            mod_api::EntityResidency::InPlace => {}
            mod_api::EntityResidency::Busy | mod_api::EntityResidency::OtherLevel => {
                retry.push(id);
                continue;
            }
            _ => continue,
        }
        // The data is already settled. A single attachment write needs no Part edit transaction.
        match AI_STATE_ATTACHMENT.set(host.attachments(), mod_api::Holder::Entity(id), state) {
            Ok(()) | Err(mod_api::AttachmentError::MissingHolder) => {}
            Err(mod_api::AttachmentError::HolderBusy) => retry.push(id),
            Err(err) => {
                let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
                rt.warn_once(format!("could not save mob.data: {err}"));
            }
        }
    }
    if !retry.is_empty() {
        let rt = rt.lock().unwrap_or_else(|e| e.into_inner());
        let mut b = rt.bridge().lock().unwrap_or_else(|e| e.into_inner());
        b.dirty_states.extend(retry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_completes_mods_then_their_sets() {
        let targets = [("alpha".to_owned(), vec!["ai".to_owned(), "panels".to_owned()]), ("beta".to_owned(), vec![])];
        assert_eq!(complete_target(&targets, "a"), [(0, "alpha".to_owned())]);
        assert_eq!(complete_target(&targets, "alpha "), [(6, "ai".to_owned()), (6, "panels".to_owned())]);
        assert_eq!(complete_target(&targets, "alpha p"), [(6, "panels".to_owned())]);
        assert!(complete_target(&targets, "beta ").is_empty());
    }
}
