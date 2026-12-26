//! Sandboxed Luau VM (`mlua` with `luau` + `vendored` + `serialize`), shared `package.loaded`
//! caching, `@alias` module resolution and native Luau `vector` helpers. See `reload.rs` for
//! reloading.

use crate::commands::CommandSpec;
use crate::scheduler::{PendingAction, Scheduler};
use crate::reload::{ScriptSet, mod_of, unit_of, validate_set};
use crate::scripts::{LoadedScript, ScriptBundle, ScriptPackage, load_bundle};
use crate::state::EntityAiState;
use crate::ui_players::UiPlayers;
use crate::watchdog::Watchdog;
use crate::world_api::{EmptyWorldView, NearbyEntitySnapshot, PlayerSnapshot, WorldView};
use mlua::{FromLua, Function, Lua, RegistryKey, Table, Value, Vector};
use mod_api::{GoalFlags, Host, LevelRef};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Log lines kept for tests and diagnostics; the log file has them all.
const MAX_LOGS: usize = 256;

/// One goal registered by `E:goals({ { priority, goal_def }, ... })`.
pub struct RegisteredGoal {
    /// The unit (see `reload.rs`) that registered it.
    pub unit: String,
    pub priority: i32,
    pub name: String,
    pub flags: GoalFlags,
    pub definition: RegistryKey,
}

/// All registrations attached to a single entity type via `M:entity(kind)`.
#[derive(Default)]
pub struct EntityScriptDef {
    /// Every unit (see `reload.rs`) that registered something for this type.
    pub scripted_by: BTreeSet<String>,
    pub kind: String,
    pub goals: Vec<RegisteredGoal>,
    pub on_spawned: Callbacks,
    pub on_tick: Callbacks,
    pub on_hurt: Callbacks,
    pub on_interact: Callbacks,
    pub on_death: Callbacks,
}

/// The functions registered for one event of an entity type, one for each unit that did.
pub type Callbacks = Vec<(String, RegistryKey)>;

/// One registered `M:command(...)` entry paired with its Luau handler.
pub struct RegisteredCommand {
    pub spec: CommandSpec,
    pub handler: RegistryKey,
}

/// One `horizon.on(event_name, cb [, filter])` subscription.
pub struct EventListener {
    pub mod_id: String,
    pub filter: Option<String>,
    pub callback: RegistryKey,
}

/// Everything registered by all loaded mod scripts for the current generation.
#[derive(Default)]
pub struct AiRegistry {
    pub generation: u64,
    pub entities: BTreeMap<String, EntityScriptDef>,
    pub commands: Vec<RegisteredCommand>,
    pub events: HashMap<String, Vec<EventListener>>,
    pub panel_listeners: HashMap<String, Vec<(String, RegistryKey)>>,
    /// Windows declared through `horizon.ui` and the unit whose scripts hold their handle.
    pub ui_windows: HashMap<String, String>,
    /// Blocks declared through `horizon.computer`.
    pub(crate) computers: BTreeMap<String, crate::computer::Definition>,
}

impl AiRegistry {
    pub fn entity_kinds(&self) -> Vec<String> {
        self.entities.keys().cloned().collect()
    }
}

/// Active per-call world snapshot installed temporarily while invoking Luau callbacks.
pub struct CallContext {
    pub world: Box<dyn WorldView + Send>,
    /// The unit (see `reload.rs`) whose code is running; it owns whatever that code registers.
    pub mod_id: String,
    pub feedback: Vec<String>,
}

impl Default for CallContext {
    fn default() -> Self {
        Self {
            world: Box::new(EmptyWorldView),
            mod_id: "finality_lua".to_owned(),
            feedback: Vec::new(),
        }
    }
}
/// Shared state bridged between Rust host calls and Luau closures.
#[derive(Default)]
pub struct SharedBridge {
    pub scheduler: Scheduler,
    pub registry: AiRegistry,
    pub call_context: CallContext,
    pub bundle: ScriptBundle,
    /// Script sets mods declared, in order.
    pub sets: Vec<ScriptSet>,
    /// For each unit, the other units that `require`d one of its modules.
    pub required_by: BTreeMap<String, BTreeSet<String>>,
    /// Units whose scripts raised an error while loading, and the error.
    pub failed: BTreeMap<String, String>,
    /// Units stopped because a callback of theirs never ended. Nothing of theirs runs until they are reloaded.
    pub stopped: BTreeSet<String>,
    /// Warnings already logged about what scripts do every tick.
    pub(crate) warned: HashSet<String>,
    pub last_error: Option<String>,
    /// What each entity would save, as of the last time its `mob.data` was looked at (`mob_data.rs`).
    pub entity_states: HashMap<u32, EntityAiState>,
    /// Latest log lines emitted via `horizon.log(...)`, at most `MAX_LOGS` (useful for tests & diagnostics).
    pub logs: Vec<String>,
    pub(crate) social: crate::social::SocialWorld,
    /// Panels and windows of the players on this server.
    pub ui: UiPlayers,
    /// Entities whose `mob.data` a callback has had since.
    pub(crate) touched: HashSet<u32>,
    /// Entity IDs whose `EntityAiState` changed in memory and need committing to NBT.
    pub dirty_states: HashSet<u32>,
    /// The entities of each level as its tick ended, until the server tick publishes them.
    pub(crate) level_entities: Vec<(mod_api::LevelRef, Vec<crate::world_api::NearbyEntitySnapshot>)>,
}

/// The sandboxed Luau runtime owning the VM, loaded packages, and registry generation.
pub struct LuauRuntime {
    lua: Lua,
    watchdog: Arc<Watchdog>,
    /// Where scripts find the world while the game runs them (`live_world.rs`).
    live: Table,
    /// `mob.data` by entity id (`mob_data.rs`).
    pub(crate) mob_data: Table,
    bridge: Arc<Mutex<SharedBridge>>,
    pub(crate) packages: Vec<ScriptPackage>,
    pub(crate) modules: ModuleCache,
    /// The scripts on disk when they were last tried.
    pub(crate) seen: ScriptBundle,
}

/// The modules scripts have loaded, and what they run in.
#[derive(Clone)]
pub(crate) struct ModuleCache {
    /// `package.loaded`: module values by `<mod_id>:<module>`.
    pub loaded: Table,
    /// Global variables of each mod, by mod id.
    pub envs: Table,
    /// The API every mod sees; read-only once the sandbox is on.
    globals: Table,
}

// `mlua::Lua` is `Send` (without `send` feature it is !Send, so wrap carefully).
// Wait: we use `LuauRuntime` behind a `Mutex<LuauRuntime>` and `mlua::Lua` in 0.12
// requires either the `send` feature or thread affinity. We'll keep `LuauRuntime`
// on a single owner thread or enable `send` feature if needed!
// (See `Cargo.toml` note in `lib.rs`.)

impl LuauRuntime {
    /// Creates a new sandboxed Luau runtime for the given mod script packages.
    pub fn new(packages: Vec<ScriptPackage>) -> Result<Self, String> {
        let lua = Lua::new();
        let watchdog = Watchdog::install(&lua);
        let live = lua.create_table().map_err(|e| e.to_string())?;
        let mob_data = lua.create_table().map_err(|e| e.to_string())?;

        let bundle = load_bundle(&packages);
        let order = bundle.package_order.clone();
        let seen = bundle.clone();
        let bridge = Arc::new(Mutex::new(SharedBridge { bundle, ..Default::default() }));
        let modules = ModuleCache {
            loaded: lua.create_table().map_err(|e| e.to_string())?,
            envs: lua.create_table().map_err(|e| e.to_string())?,
            globals: lua.globals(),
        };

        let runtime = Self { lua, watchdog, live, mob_data, bridge, packages, modules, seen };
        runtime.install_globals()?;
        runtime.lua.sandbox(true).map_err(|e| format!("luau sandbox: {e}"))?;
        for mod_id in order {
            // A broken mod stops only itself; a reload picks it up once it is fixed.
            if let Err(err) = runtime.run_entry(&mod_id) {
                log::error!("[finality_lua] {err}");
            }
        }
        Ok(runtime)
    }

    pub fn lua(&self) -> &Lua {
        &self.lua
    }

    /// How long one call into scripts may take before they are stopped.
    pub fn set_time_limit(&self, limit: std::time::Duration) {
        self.watchdog.set_limit(limit);
    }

    pub(crate) fn live(&self) -> &Table {
        &self.live
    }

    /// Runs `call`, whose scripts may read `host`'s world with `horizon.block` and its kin, in `level` unless they
    /// name another dimension.
    pub fn with_world<R>(&self, host: &dyn Host, level: Option<LevelRef>, call: impl FnOnce() -> R) -> R {
        let mut call = Some(call);
        let mut result = None;
        let scope = self.lua.scope(|scope| {
            crate::live_world::install(scope, &self.live, host, level)?;
            result = call.take().map(|call| call());
            Ok(())
        });
        crate::live_world::clear(&self.live);
        if let Err(err) = scope {
            log::warn!("[finality_lua] {err}");
        }
        result.or_else(|| call.take().map(|call| call())).expect("called once")
    }

    /// Warns about something a script does again and again, once until scripts are reloaded.
    pub(crate) fn warn_once(&self, message: String) {
        if self.bridge.lock().unwrap().warned.insert(message.clone()) {
            log::warn!("[finality_lua] {message}");
        }
    }

    /// The functions registered for an event of entity type `kind`, and whose they are.
    pub(crate) fn callbacks(&self, kind: &str, event: impl Fn(&EntityScriptDef) -> &Callbacks) -> Vec<(String, Function)> {
        let b = self.bridge.lock().unwrap();
        let registered = b.registry.entities.get(kind).map(event).into_iter().flatten();
        registered.filter_map(|(unit, key)| Some((unit.clone(), self.lua.registry_value(key).ok()?))).collect()
    }

    pub fn bridge(&self) -> &Arc<Mutex<SharedBridge>> {
        &self.bridge
    }

    pub fn generation(&self) -> u64 {
        self.bridge.lock().unwrap().registry.generation
    }

    pub fn entity_kinds(&self) -> Vec<String> {
        self.bridge.lock().unwrap().registry.entity_kinds()
    }

    pub fn command_specs(&self) -> Vec<CommandSpec> {
        self.bridge
            .lock()
            .unwrap()
            .registry
            .commands
            .iter()
            .map(|c| c.spec.clone())
            .collect()
    }

    fn install_globals(&self) -> Result<(), String> {
        let lua = &self.lua;
        let globals = &self.modules.globals;

        // Remove `loadstring` (and `dofile`/`loadfile` if present) before locking the sandbox.
        globals.raw_set("loadstring", Value::Nil).map_err(|e| e.to_string())?;
        globals.raw_set("dofile", Value::Nil).map_err(|e| e.to_string())?;
        globals.raw_set("loadfile", Value::Nil).map_err(|e| e.to_string())?;

        let package_loaded = self.modules.loaded.clone();
        let modkit_table = self.build_modkit_table().map_err(|e| e.to_string())?;
        package_loaded
            .raw_set("@modkit", modkit_table.clone())
            .map_err(|e| e.to_string())?;
        package_loaded
            .raw_set("modkit", modkit_table.clone())
            .map_err(|e| e.to_string())?;

        // Build custom `require` with single shared `package.loaded` cache + `@alias` lookup.
        let modules = self.modules.clone();
        let bridge_for_req = self.bridge.clone();
        let require_fn = lua
            .create_function(move |lua, raw_name: String| {
                if raw_name == "@modkit" || raw_name == "modkit" {
                    return modules.loaded.get::<Value>("@modkit");
                }
                let script = {
                    let mut b = bridge_for_req.lock().unwrap();
                    let current = b.call_context.mod_id.clone();
                    let script = b.bundle.resolve(Some(mod_of(&current)), &raw_name).cloned();
                    let script = script.ok_or_else(|| {
                        mlua::Error::runtime(format!("module {raw_name:?} not found in scripts/"))
                    })?;
                    let unit = unit_of(&b.sets, &script);
                    if unit != current {
                        b.required_by.entry(unit).or_default().insert(current);
                    }
                    script
                };
                modules.require(lua, &bridge_for_req, &script)
            })
            .map_err(|e| e.to_string())?;

        // Build `horizon` global API table.
        let horizon_table = self.build_horizon_table().map_err(|e| e.to_string())?;

        globals
            .raw_set("modkit", modkit_table)
            .map_err(|e| e.to_string())?;
        globals
            .raw_set("horizon", horizon_table)
            .map_err(|e| e.to_string())?;
        globals
            .raw_set("require", require_fn)
            .map_err(|e| e.to_string())?;
        let pkg_tbl = lua.create_table().map_err(|e| e.to_string())?;
        pkg_tbl
            .raw_set("loaded", package_loaded)
            .map_err(|e| e.to_string())?;
        globals
            .raw_set("package", pkg_tbl)
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    fn build_modkit_table(&self) -> mlua::Result<Table> {
        let lua = &self.lua;
        let modkit = lua.create_table()?;

        // modkit.mod(mod_id) -> mod handle
        let bridge_for_mod = self.bridge.clone();
        let modules_for_mod = self.modules.clone();
        modkit.set(
            "mod",
            lua.create_function(move |lua, mod_id: String| {
                let handle = lua.create_table()?;
                handle.set("id", mod_id)?;

                // M:entity(kind) -> entity builder
                let b_ent = bridge_for_mod.clone();
                handle.set(
                    "entity",
                    lua.create_function(move |lua, (_self, kind): (Table, String)| {
                        {
                            b_ent.lock().unwrap().entity_def(&kind);
                        }
                        let e_tbl = lua.create_table()?;
                        e_tbl.set("kind", kind.clone())?;

                        // E:goals({ { priority, goal_def }, ... })
                        let b_g = b_ent.clone();
                        let k_g = kind.clone();
                        e_tbl.set(
                            "goals",
                            lua.create_function(move |lua, (_self, list): (Table, Table)| {
                                let mut goals: Vec<RegisteredGoal> = Vec::new();
                                let unit = b_g.lock().unwrap().call_context.mod_id.clone();
                                for pair in list.sequence_values::<Table>() {
                                    let entry = pair?;
                                    let priority: i32 = entry.get(1)?;
                                    let def: Table = entry.get(2)?;
                                    let mut name: String =
                                        def.get::<Option<String>>("name")?.unwrap_or_else(|| {
                                            format!("luau_goal_{priority}")
                                        });
                                    // Goals are found by name again after a reload.
                                    if goals.iter().any(|goal| goal.name == name) {
                                        name = format!("{name}#{}", goals.len() + 1);
                                    }
                                    let flags = parse_goal_flags(def.get::<Option<Table>>("flags")?);
                                    let definition = lua.create_registry_value(def)?;
                                    goals.push(RegisteredGoal {
                                        unit: unit.clone(),
                                        priority,
                                        name,
                                        flags,
                                        definition,
                                    });
                                }
                                let mut b = b_g.lock().unwrap();
                                let ent = b.entity_def(&k_g);
                                for old in ent.goals.extract_if(.., |goal| goal.unit == unit) {
                                    let _ = lua.remove_registry_value(old.definition);
                                }
                                ent.goals.extend(goals);
                                Ok(())
                            })?,
                        )?;

                        // Lifecycle callbacks on E.
                        macro_rules! register_cb {
                            ($lua_name:literal, $field:ident) => {{
                                let b_cb = b_ent.clone();
                                let k_cb = kind.clone();
                                e_tbl.set(
                                    $lua_name,
                                    lua.create_function(
                                        move |lua, (_self, cb): (Table, Function)| {
                                            let key = lua.create_registry_value(cb)?;
                                            let mut b = b_cb.lock().unwrap();
                                            let unit = b.call_context.mod_id.clone();
                                            let callbacks = &mut b.entity_def(&k_cb).$field;
                                            for (_, old) in callbacks.extract_if(.., |(of, _)| *of == unit) {
                                                let _ = lua.remove_registry_value(old);
                                            }
                                            callbacks.push((unit, key));
                                            Ok(())
                                        },
                                    )?,
                                )?;
                            }};
                        }
                        register_cb!("on_spawned", on_spawned);
                        register_cb!("on_tick", on_tick);
                        register_cb!("on_hurt", on_hurt);
                        register_cb!("on_interact", on_interact);
                        register_cb!("on_death", on_death);

                        Ok(e_tbl)
                    })?,
                )?;

                // M:command(spec, perm_level, handler)
                let b_cmd = bridge_for_mod.clone();
                handle.set(
                    "command",
                    lua.create_function(
                        move |lua,
                              (_self, spec_str, perm_level, handler): (
                            Table,
                            String,
                            u8,
                            Function,
                        )| {
                            let unit = b_cmd.lock().unwrap().call_context.mod_id.clone();
                            let spec = CommandSpec::parse(&unit, &spec_str, perm_level)
                                .map_err(mlua::Error::runtime)?;
                            let key = lua.create_registry_value(handler)?;
                            b_cmd.lock().unwrap().registry.commands.push(
                                RegisteredCommand {
                                    spec,
                                    handler: key,
                                },
                            );
                            Ok(())
                        },
                    )?,
                )?;

                // M:script_set(name, modules)
                let b_set = bridge_for_mod.clone();
                let modules = modules_for_mod.clone();
                handle.set(
                    "script_set",
                    lua.create_function(move |lua, (_self, name, list): (Table, String, Value)| {
                        let names = match list {
                            Value::Table(list) => list.sequence_values().collect::<mlua::Result<Vec<String>>>()?,
                            one => vec![String::from_lua(one, lua)?],
                        };
                        let set = {
                            let mut b = b_set.lock().unwrap();
                            let unit = b.call_context.mod_id.clone();
                            if mod_of(&unit) != unit {
                                return Err(mlua::Error::runtime("a script set can't declare another; declare it from init"));
                            }
                            let set = ScriptSet { mod_id: unit, name, modules: names };
                            validate_set(&set, &b, |key| modules.is_loaded(key)).map_err(mlua::Error::runtime)?;
                            b.sets.push(set.clone());
                            set
                        };
                        modules.run_set(lua, &b_set, &set);
                        Ok(())
                    })?,
                )?;

                Ok(handle)
            })?,
        )?;

        // modkit.Goal(def_table) -> def_table with `every(timer_name, interval_ticks)` attached.
        let bridge_for_goal = self.bridge.clone();
        modkit.set(
            "Goal",
            lua.create_function(move |lua, def: Table| {
                let b_ev = bridge_for_goal.clone();
                if def.get::<Value>("every")?.is_nil() {
                    def.set(
                        "every",
                        lua.create_function(
                            move |lua, (this, name, interval): (Table, String, u64)| {
                                if interval == 0 {
                                    return Ok(true);
                                }
                                let now = b_ev.lock().unwrap().scheduler.game_time();
                                let timers: Table = match this.get::<Option<Table>>("_timers")? {
                                    Some(t) => t,
                                    None => {
                                        let t = lua.create_table()?;
                                        this.set("_timers", t.clone())?;
                                        t
                                    }
                                };
                                let next_due: Option<u64> = timers.get(name.as_str())?;
                                if next_due.is_none_or(|due| now >= due) {
                                    timers.set(name.as_str(), now.saturating_add(interval))?;
                                    Ok(true)
                                } else {
                                    Ok(false)
                                }
                            },
                        )?,
                    )?;
                }
                Ok(def)
            })?,
        )?;

        // modkit.tell(who, text)
        let bridge_for_tell = self.bridge.clone();
        modkit.set(
            "tell",
            lua.create_function(move |_, (who, text): (String, String)| {
                bridge_for_tell
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::Tell { who, text });
                Ok(())
            })?,
        )?;

        Ok(modkit)
    }

    fn build_horizon_table(&self) -> mlua::Result<Table> {
        let lua = &self.lua;
        let h = lua.create_table()?;

        // horizon.computer(block, { window, cell, inset })
        let b_computer = self.bridge.clone();
        h.set(
            "computer",
            lua.create_function(move |_, (block, options): (String, Table)| {
                // Not locked while reading: the table may run code of its own.
                let unit = b_computer.lock().unwrap().call_context.mod_id.clone();
                let def = crate::computer::Definition::read(&unit, &block, &options)
                    .map_err(mlua::Error::runtime)?;
                b_computer.lock().unwrap().registry.computers.insert(block, def);
                Ok(())
            })?,
        )?;

        // horizon.computer_lock(player, locked)
        let b_lock = self.bridge.clone();
        h.set(
            "computer_lock",
            lua.create_function(move |_, (player, locked): (Table, bool)| {
                let uuid: String = player.get("uuid")?;
                let unit = b_lock.lock().unwrap().call_context.mod_id.clone();
                let mod_id = unit.split('/').next().unwrap_or_default();
                Ok(crate::computer::set_locked(&uuid, mod_id, locked))
            })?,
        )?;

        // horizon.on(event_name, callback [, filter])
        let b_on = self.bridge.clone();
        h.set(
            "on",
            lua.create_function(
                move |lua, (event, callback, filter): (String, Function, Option<String>)| {
                    let key = lua.create_registry_value(callback)?;
                    let mut b = b_on.lock().unwrap();
                    let mod_id = b.call_context.mod_id.clone();
                    b.registry
                        .events
                        .entry(event)
                        .or_default()
                        .push(EventListener {
                            mod_id,
                            filter,
                            callback: key,
                        });
                    Ok(())
                },
            )?,
        )?;

        // horizon.game_time() -> number (persistent world ticks)
        let b_time = self.bridge.clone();
        h.set(
            "game_time",
            lua.create_function(move |_, ()| {
                Ok(b_time.lock().unwrap().scheduler.game_time() as mlua::Number)
            })?,
        )?;
        // horizon.ticks() alias backed by persistent world game_time.
        let b_ticks = self.bridge.clone();
        h.set(
            "ticks",
            lua.create_function(move |_, ()| {
                Ok(b_ticks.lock().unwrap().scheduler.game_time() as mlua::Number)
            })?,
        )?;

        // horizon.after(ticks, fn)
        let b_after = self.bridge.clone();
        h.set(
            "after",
            lua.create_function(move |lua, (ticks, cb): (u64, Function)| {
                let key = lua.create_registry_value(cb)?;
                let mut b = b_after.lock().unwrap();
                let mod_id = b.call_context.mod_id.clone();
                b.scheduler.schedule_after(ticks, mod_id, key);
                Ok(())
            })?,
        )?;

        // horizon.block, surface_height, raycast, raycast_blocks, has_line_of_sight
        for name in crate::live_world::FUNCTIONS {
            h.set(name, crate::live_world::function(lua, self.live.clone(), self.bridge.clone(), name)?)?;
        }

        // horizon.players() -> { PlayerInfo } (positions as native Luau `vector`)
        let b_players = self.bridge.clone();
        h.set(
            "players",
            lua.create_function(move |lua, ()| {
                let players = b_players.lock().unwrap().call_context.world.players();
                let out = lua.create_table_with_capacity(players.len(), 0)?;
                for (i, p) in players.iter().enumerate() {
                    out.set(i + 1, player_to_lua(lua, p)?)?;
                }
                Ok(out)
            })?,
        )?;

        // Output / deferred server action helpers.
        let b_ab = self.bridge.clone();
        h.set(
            "action_bar",
            lua.create_function(move |_, (who, text): (String, String)| {
                b_ab.lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::ActionBar { who, text });
                Ok(())
            })?,
        )?;

        let b_title = self.bridge.clone();
        h.set(
            "title",
            lua.create_function(move |_, (who, slot, text): (String, String, String)| {
                b_title
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::Title { who, slot, text });
                Ok(())
            })?,
        )?;

        let b_sum = self.bridge.clone();
        h.set(
            "summon",
            lua.create_function(
                move |_, (dim, kind, a, b, c): (String, String, Value, Option<f64>, Option<f64>)| {
                    let pos = if let (Some(y), Some(z)) = (b, c) {
                        // `as_f64` alone refuses whole numbers.
                        let x = a
                            .as_f64()
                            .or_else(|| a.as_i64().map(|x| x as f64))
                            .ok_or_else(|| mlua::Error::runtime("expected number for x coordinate"))?;
                        [x, y, z]
                    } else {
                        value_to_vec3(&a)?
                    };
                    b_sum
                        .lock()
                        .unwrap()
                        .scheduler
                        .queue_action(PendingAction::Summon {
                            dimension: dim,
                            kind,
                            pos,
                        });
                    Ok(())
                },
            )?,
        )?;

        let b_give = self.bridge.clone();
        h.set(
            "give_items",
            lua.create_function(move |_, (player, item_id, count): (String, String, u32)| {
                b_give
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::GiveItems {
                        player,
                        item_id,
                        count,
                    });
                Ok(())
            })?,
        )?;

        let b_cmd = self.bridge.clone();
        h.set(
            "run_command",
            lua.create_function(move |_, command: String| {
                b_cmd
                    .lock()
                    .unwrap()
                    .scheduler
                    .queue_action(PendingAction::RunCommand { command });
                Ok(())
            })?,
        )?;

        let b_fb = self.bridge.clone();
        h.set(
            "feedback",
            lua.create_function(move |_, text: String| {
                let mut b = b_fb.lock().unwrap();
                b.call_context.feedback.push(text);
                Ok(())
            })?,
        )?;

        let panel_tbl = lua.create_table()?;
        let bridge = self.bridge.clone();
        panel_tbl.set(
            "set",
            lua.create_function(move |_, (spec, player): (Value, Value)| {
                let json = crate::state::lua_value_to_json(&spec)
                    .ok_or_else(|| mlua::Error::runtime("horizon.panel.set expects serializable values"))?;
                let serde_json::Value::Object(mut op) = json else {
                    return Err(mlua::Error::runtime("horizon.panel.set expects a table"));
                };
                op.iter_mut().for_each(|(key, value)| empty_tables_are_lists(key, value));
                op.insert("op".to_owned(), "upsert".into());
                emit_ui(&bridge, op.into(), &player)
            })?,
        )?;
        for (name, op) in [
            ("open", serde_json::json!({ "op": "set_open", "open": true })),
            ("close", serde_json::json!({ "op": "set_open", "open": false })),
            ("toggle", serde_json::json!({ "op": "toggle" })),
            ("remove", serde_json::json!({ "op": "remove" })),
        ] {
            let bridge = self.bridge.clone();
            panel_tbl.set(
                name,
                lua.create_function(move |_, (id, player): (String, Value)| {
                    let mut op = op.clone();
                    op["id"] = id.into();
                    emit_ui(&bridge, op, &player)
                })?,
            )?;
        }
        let b_panel = self.bridge.clone();
        panel_tbl.set(
            "on_action",
            lua.create_function(move |lua, (panel_id, cb): (String, Function)| {
                let key = lua.create_registry_value(cb)?;
                let mut b = b_panel.lock().unwrap();
                let mod_id = b.call_context.mod_id.clone();
                b.registry
                    .panel_listeners
                    .entry(panel_id)
                    .or_default()
                    .push((mod_id, key));
                Ok(())
            })?,
        )?;
        h.set("ui", self.build_ui_table()?)?;
        h.set("panel", panel_tbl)?;
        let b_inspect = self.bridge.clone();
        h.set(
            "inspect_entity",
            lua.create_function(move |_, (id, label, player): (u32, Option<String>, Value)| {
                crate::note_inspect();
                let label = label.unwrap_or_else(|| "entity".to_owned());
                let op = serde_json::json!({ "op": "inspect_entity", "id": id, "label": label });
                emit_ui(&b_inspect, op, &player)
            })?,
        )?;
        let b_log = self.bridge.clone();
        h.set(
            "log",
            lua.create_function(move |_, text: String| {
                log::info!("[finality_lua] {text}");
                let logs = &mut b_log.lock().unwrap().logs;
                if logs.len() >= MAX_LOGS {
                    logs.drain(..MAX_LOGS / 2);
                }
                logs.push(text);
                Ok(())
            })?,
        )?;

        Ok(h)
    }

    /// Runs the scripts of a set again, outside its mod's `init`.
    pub(crate) fn run_set(&self, set: &ScriptSet) {
        self.watchdog.watch(&self.lua, || self.modules.run_set(&self.lua, &self.bridge, set));
    }

    /// Runs a mod's `scripts/init.luau`, if it has one.
    pub(crate) fn run_entry(&self, mod_id: &str) -> Result<(), String> {
        let script = self.bridge.lock().unwrap().bundle.modules.get(&format!("{mod_id}:init")).cloned();
        let Some(script) = script else {
            return Ok(());
        };
        self.watchdog.watch(&self.lua, || self.modules.run(&self.lua, &self.bridge, &script)).0.map(drop).map_err(|err| {
            let msg = format!("{mod_id}:{} failed to load: {err}", script.archive_path);
            let mut b = self.bridge.lock().unwrap();
            b.last_error = Some(msg.clone());
            b.failed.insert(mod_id.to_owned(), msg.clone());
            msg
        })
    }

    /// Advances `game_time` by 1 (or sets it explicitly), runs all due `after()` tasks
    /// with error isolation, and returns queued `PendingAction`s to drain against `ServerHost`.
    pub fn tick_scheduler(&self, game_time: Option<u64>) -> Vec<PendingAction> {
        let due = {
            let mut b = self.bridge.lock().unwrap();
            match game_time {
                Some(t) => b.scheduler.set_game_time(t),
                None => {
                    b.scheduler.advance_one_tick();
                }
            }
            b.scheduler.take_due()
        };
        for task in due {
            if let Ok(func) = self.lua.registry_value::<Function>(&task.callback) {
                self.call_isolated(&task.mod_id, "after", func, ());
            }
            let _ = self.lua.remove_registry_value(task.callback);
        }
        self.bridge.lock().unwrap().scheduler.take_actions()
    }

    /// Calls a Luau function with full error containment (never panics the server thread).
    pub fn call_isolated<A: mlua::IntoLuaMulti>(
        &self,
        mod_id: &str,
        context: &str,
        func: Function,
        args: A,
    ) -> Option<Value> {
        let prev = {
            let mut b = self.bridge.lock().unwrap();
            if b.stopped.contains(mod_id) {
                return None;
            }
            std::mem::replace(&mut b.call_context.mod_id, mod_id.to_owned())
        };
        let (result, stopped) = self.watchdog.watch(&self.lua, || func.call::<Value>(args));
        self.bridge.lock().unwrap().call_context.mod_id = prev;
        if stopped {
            log::error!("[finality_lua] {mod_id}:{context} was stopped. Nothing of {mod_id} runs until `/scripts reload {}`", mod_id.replace('/', " "));
            self.bridge.lock().unwrap().stopped.insert(mod_id.to_owned());
        }
        match result {
            Ok(v) => Some(v),
            Err(err) => {
                let msg = format!("[finality_lua] {mod_id}:{context}: {err}");
                log::warn!("{msg}");
                self.bridge.lock().unwrap().last_error = Some(msg);
                None
            }
        }
    }

    /// Runs the handler of the usage that was typed. `permission` is the level the command runs at: several usages may
    /// share their words, and the game only checked that one of them is allowed.
    pub fn dispatch_command(
        &self,
        invocation: &mod_api::CommandInvocation,
        permission: u8,
        player_table: Option<Table>,
    ) -> (bool, Vec<String>, Vec<PendingAction>) {
        let matched = {
            let b = self.bridge.lock().unwrap();
            b.registry
                .commands
                .iter()
                .find(|c| c.spec.perm_level <= permission && c.spec.matches(invocation))
                .and_then(|c| {
                    self.lua
                        .registry_value::<Function>(&c.handler)
                        .ok()
                        .map(|f| (c.spec.mod_id.clone(), c.spec.usage.clone(), f))
                })
        };
        let Some((mod_id, usage, func)) = matched else {
            return (false, Vec::new(), Vec::new());
        };
        let args_table = match crate::commands::invocation_args_to_lua(&self.lua, invocation) {
            Ok(t) => t,
            Err(err) => {
                log::warn!("[finality_lua] {mod_id}:command({usage}): {err}");
                return (true, Vec::new(), Vec::new());
            }
        };
        let player_val = player_table.map(Value::Table).unwrap_or(Value::Nil);
        self.bridge.lock().unwrap().call_context.feedback.clear();
        self.call_isolated(&mod_id, &format!("command({usage})"), func, (player_val, args_table));
        let mut b = self.bridge.lock().unwrap();
        let feedback = std::mem::take(&mut b.call_context.feedback);
        let actions = b.scheduler.take_actions();
        (true, feedback, actions)
    }

    /// Builds `horizon.ui` from `ui.luau`.
    fn build_ui_table(&self) -> mlua::Result<Table> {
        let bridge = self.bridge.clone();
        let emit = self.lua.create_function(move |_, (op, player): (Value, Value)| {
            let json = crate::state::lua_value_to_json(&op)
                .ok_or_else(|| mlua::Error::runtime("horizon.ui expects serializable values"))?;
            if let Some(id) = json.get("id").and_then(|id| id.as_str()).filter(|_| player.is_nil()) {
                let mut b = bridge.lock().unwrap();
                let owner = b.call_context.mod_id.clone();
                let windows = &mut b.registry.ui_windows;
                match json.get("op").and_then(|op| op.as_str()) {
                    Some("upsert") => _ = windows.insert(id.to_owned(), owner),
                    Some("remove") => _ = windows.remove(id),
                    _ => {}
                }
            }
            emit_ui(&bridge, json, &player)
        })?;
        // The players who have a window open.
        let bridge = self.bridge.clone();
        let viewers = self.lua.create_function(move |lua, id: String| {
            let b = bridge.lock().unwrap();
            let online = b.call_context.world.players();
            let players = b.ui.viewers(&id).into_iter().map(|(uuid, name)| {
                match online.iter().find(|p| p.uuid == uuid) {
                    Some(player) => player_to_lua(lua, player),
                    // Joined this very tick.
                    None => lua.create_table_from([("uuid", uuid), ("name", name)]),
                }
            });
            lua.create_sequence_from(players.collect::<mlua::Result<Vec<_>>>()?)
        })?;
        // One window per id: declaring it again replaces its listener too.
        let bridge = self.bridge.clone();
        let on_action = self.lua.create_function(move |lua, (id, cb): (String, Function)| {
            let key = lua.create_registry_value(cb)?;
            let mut b = bridge.lock().unwrap();
            let mod_id = b.call_context.mod_id.clone();
            let old = b.registry.panel_listeners.insert(id, vec![(mod_id, key)]);
            drop(b);
            for (_, key) in old.into_iter().flatten() {
                lua.remove_registry_value(key)?;
            }
            Ok(())
        })?;
        let log = self.lua.create_function({
            let bridge = self.bridge.clone();
            move |_, text: String| {
                log::warn!("[finality_lua] {text}");
                bridge.lock().unwrap().last_error = Some(text);
                Ok(())
            }
        })?;
        self.lua
            .load(include_str!("ui.luau"))
            .set_name("=horizon.ui")
            .call((emit, on_action, viewers, log))
    }

    /// Runs a player's waiting UI events until none is left or their time in this tick is used up.
    pub fn run_player_events(&self, player: &PlayerSnapshot) {
        loop {
            let Some(event) = self.bridge.lock().unwrap().ui.next_event(&player.uuid) else { return };
            let start = std::time::Instant::now();
            self.dispatch_player_action(player, event);
            self.bridge.lock().unwrap().ui.event_took(&player.uuid, start.elapsed());
        }
    }

    /// Handles one `PanelAction` a player's client sent: checks that it is about a panel this
    /// player has open, then runs the panel's listeners with `player` filled in. Game actions
    /// they queue (`run_command`, `summon`, ...) stay queued for the caller.
    pub fn dispatch_player_action(&self, player: &PlayerSnapshot, action: serde_json::Value) {
        let text = |name: &str| action.get(name).and_then(|v| v.as_str());
        let (Some(panel_id), Some(kind)) = (text("panel_id"), text("kind")) else {
            return;
        };
        {
            let mut b = self.bridge.lock().unwrap();
            if !b.ui.is_open(&player.uuid, panel_id) {
                return;
            }
            if kind == "close" {
                b.ui.closed_by_player(&player.uuid, panel_id);
            }
            b.call_context.feedback.clear();
        }
        // Keys go to the computer as they are; the window only draws and moves.
        let layout = {
            let b = self.bridge.lock().unwrap();
            let mut computers = b.registry.computers.values();
            computers.find(|c| c.window == panel_id).map(|c| c.layout)
        };
        if let Some(layout) = layout {
            let value = action.get("value").unwrap_or(&serde_json::Value::Null);
            crate::computer::act(player, panel_id, &layout, kind, value);
            if matches!(kind, "canvas_key" | "canvas_text" | "canvas_paste" | "canvas_scroll") {
                return;
            }
        }
        let arg = crate::state::json_to_lua_value(&self.lua, &action);
        if let (Ok(Value::Table(arg)), Ok(player)) = (arg, player_to_lua(&self.lua, player)) {
            let _ = arg.set("player", player);
            self.dispatch_panel_action(panel_id, arg);
        }
        // `horizon.feedback` answers the player, as in a command.
        let mut b = self.bridge.lock().unwrap();
        for text in std::mem::take(&mut b.call_context.feedback) {
            b.scheduler.queue_action(PendingAction::Tell { who: player.name.clone(), text });
        }
    }

    fn dispatch_panel_action(&self, panel_id: &str, arg: Table) {
        let listeners = {
            let b = self.bridge.lock().unwrap();
            b.registry
                .panel_listeners
                .get(panel_id)
                .into_iter()
                .flatten()
                .filter_map(|(mod_id, key)| {
                    self.lua
                        .registry_value::<Function>(key)
                        .ok()
                        .map(|f| (mod_id.clone(), f))
                })
                .collect::<Vec<_>>()
        };
        if listeners.is_empty() {
            return;
        }
        for (mod_id, func) in listeners {
            let _ = self.call_isolated(
                &mod_id,
                &format!("panel_action({panel_id})"),
                func,
                arg.clone(),
            );
        }
    }

    /// Dispatches `horizon.on(event_name, ...)` listeners matching `filter`.
    pub fn dispatch_event<A: mlua::IntoLuaMulti + Clone>(
        &self,
        event_name: &str,
        filter: Option<&str>,
        args: A,
    ) -> Vec<PendingAction> {
        let listeners = {
            let b = self.bridge.lock().unwrap();
            b.registry
                .events
                .get(event_name)
                .into_iter()
                .flatten()
                .filter(|l| match (&l.filter, filter) {
                    (None, _) => true,
                    (Some(expected), Some(actual)) => expected == actual,
                    (Some(_), None) => false,
                })
                .filter_map(|l| {
                    self.lua
                        .registry_value::<Function>(&l.callback)
                        .ok()
                        .map(|f| (l.mod_id.clone(), f))
                })
                .collect::<Vec<_>>()
        };
        for (mod_id, func) in listeners {
            self.call_isolated(&mod_id, event_name, func, args.clone());
        }
        self.bridge.lock().unwrap().scheduler.take_actions()
    }
}

/// Queues a UI operation for `player` (a player table, name or UUID), or for everyone if nil.
/// An empty Lua table says nothing about being a list or a map. In a panel everything but its
/// `style` is a list.
fn empty_tables_are_lists(key: &str, value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) if map.is_empty() && key != "style" => *value = Vec::<()>::new().into(),
        serde_json::Value::Object(map) => map.iter_mut().for_each(|(key, value)| empty_tables_are_lists(key, value)),
        serde_json::Value::Array(items) => items.iter_mut().for_each(|item| empty_tables_are_lists("", item)),
        _ => {}
    }
}

fn emit_ui(bridge: &Mutex<SharedBridge>, op: serde_json::Value, player: &Value) -> mlua::Result<()> {
    let who = match player {
        Value::Nil => {
            bridge.lock().unwrap().ui.emit(op, None);
            return Ok(());
        }
        Value::String(who) => who.to_str()?.to_owned(),
        Value::Table(player) => player.get("uuid")?,
        other => {
            let kind = other.type_name();
            return Err(mlua::Error::runtime(format!("expected a player, their name or UUID, got {kind}")));
        }
    };
    let mut b = bridge.lock().unwrap();
    // Someone who just left has no windows any more.
    if let Some(uuid) = b.ui.find(&who).map(str::to_owned) {
        b.ui.emit(op, Some(&uuid));
    }
    Ok(())
}

impl SharedBridge {
    /// What is registered for entity type `kind`, noting that the running unit adds to it.
    fn entity_def(&mut self, kind: &str) -> &mut EntityScriptDef {
        let unit = &self.call_context.mod_id;
        let def = self.registry.entities.entry(kind.to_owned()).or_insert_with(|| EntityScriptDef {
            kind: kind.to_owned(),
            ..Default::default()
        });
        if !def.scripted_by.contains(unit) {
            def.scripted_by.insert(unit.clone());
        }
        def
    }
}

impl ModuleCache {
    pub fn is_loaded(&self, key: &str) -> bool {
        self.loaded.contains_key(key).unwrap_or(false)
    }

    /// Returns the value of a module, running it the first time.
    fn require(&self, lua: &Lua, bridge: &Mutex<SharedBridge>, script: &LoadedScript) -> mlua::Result<Value> {
        let key = script.key();
        let cached = self.loaded.get::<Value>(key.as_str())?;
        if !cached.is_nil() {
            return Ok(cached);
        }
        let value = match self.run(lua, bridge, script)? {
            Value::Nil => Value::Boolean(true),
            value => value,
        };
        self.loaded.raw_set(key, &value)?;
        Ok(value)
    }

    /// Runs a script as part of its unit.
    fn run(&self, lua: &Lua, bridge: &Mutex<SharedBridge>, script: &LoadedScript) -> mlua::Result<Value> {
        if let Some(err) = &script.unreadable {
            return Err(mlua::Error::runtime(err));
        }
        let chunk = lua
            .load(&script.source)
            .set_name(script.chunk_name())
            .set_environment(self.env(lua, &script.mod_id)?);
        let previous = {
            let mut b = bridge.lock().unwrap();
            let unit = unit_of(&b.sets, script);
            std::mem::replace(&mut b.call_context.mod_id, unit)
        };
        let result = chunk.call(());
        bridge.lock().unwrap().call_context.mod_id = previous;
        result
    }

    /// Runs the scripts a set names. An error stops this set only.
    pub fn run_set(&self, lua: &Lua, bridge: &Mutex<SharedBridge>, set: &ScriptSet) {
        for name in &set.modules {
            let script = {
                let b = bridge.lock().unwrap();
                let find = |module: &str| b.bundle.modules.get(&format!("{}:{module}", set.mod_id)).cloned();
                find(name).or_else(|| find(&format!("{name}/init")))
            };
            // A folder without its own script is loaded by whoever requires from it.
            let Some(script) = script else { continue };
            if let Err(err) = self.require(lua, bridge, &script) {
                let msg = format!("{}:{} failed to load: {err}", set.unit(), script.archive_path);
                log::warn!("[finality_lua] {msg}");
                let mut b = bridge.lock().unwrap();
                b.last_error = Some(msg.clone());
                b.failed.insert(set.unit(), msg);
                return;
            }
        }
    }

    /// Global variables of one mod's scripts, on top of the shared read-only API. Works like
    /// the table Luau's own sandbox gives a thread, so built-in calls stay as fast.
    fn env(&self, lua: &Lua, mod_id: &str) -> mlua::Result<Table> {
        if let Some(env) = self.envs.raw_get::<Option<Table>>(mod_id)? {
            return Ok(env);
        }
        let meta = lua.create_table()?;
        meta.raw_set("__index", &self.globals)?;
        meta.set_readonly(true);
        let env = lua.create_table()?;
        env.set_metatable(Some(meta))?;
        env.set_safeenv(true);
        self.envs.raw_set(mod_id, &env)?;
        Ok(env)
    }
}

/// Converts a Luau `vector` value (or legacy `{x, y, z}` table) into `[f64; 3]`.
pub fn value_to_vec3(value: &Value) -> mlua::Result<[f64; 3]> {
    match value {
        Value::Vector(v) => Ok([v.x() as f64, v.y() as f64, v.z() as f64]),
        Value::Table(t) => {
            let x = t
                .get::<Option<f64>>("x")?
                .or_else(|| t.get::<Option<f64>>(1).ok().flatten())
                .ok_or_else(|| mlua::Error::runtime("expected vector with x/y/z"))?;
            let y = t
                .get::<Option<f64>>("y")?
                .or_else(|| t.get::<Option<f64>>(2).ok().flatten())
                .ok_or_else(|| mlua::Error::runtime("expected vector with x/y/z"))?;
            let z = t
                .get::<Option<f64>>("z")?
                .or_else(|| t.get::<Option<f64>>(3).ok().flatten())
                .ok_or_else(|| mlua::Error::runtime("expected vector with x/y/z"))?;
            Ok([x, y, z])
        }
        other => Err(mlua::Error::runtime(format!(
            "expected Luau vector, got {}",
            other.type_name()
        ))),
    }
}

/// Converts `[f64; 3]` to a native Luau `vector`.
pub fn vec3_to_lua(v: [f64; 3]) -> Vector {
    Vector::new(v[0] as f32, v[1] as f32, v[2] as f32)
}

pub fn hit_to_lua(lua: &Lua, hit: &crate::world_api::RaycastHit) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set(
        "block",
        vec3_to_lua([hit.block[0] as f64, hit.block[1] as f64, hit.block[2] as f64]),
    )?;
    t.set("position", vec3_to_lua(hit.position))?;
    t.set(
        "normal",
        vec3_to_lua([
            hit.normal[0] as f64,
            hit.normal[1] as f64,
            hit.normal[2] as f64,
        ]),
    )?;
    t.set("distance", hit.distance)?;
    Ok(t)
}

pub fn player_to_lua(lua: &Lua, p: &PlayerSnapshot) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, 14)?;
    t.set("id", p.entity_id)?;
    t.set("name", p.name.as_str())?;
    t.set("uuid", p.uuid.as_str())?;
    t.set("position", vec3_to_lua(p.position))?;
    let [x, y, z] = p.position;
    t.set("x", x)?;
    t.set("y", y)?;
    t.set("z", z)?;
    t.set("yaw", p.yaw)?;
    t.set("pitch", p.pitch)?;
    t.set("dimension", p.dimension.as_str())?;
    t.set("game_mode", p.game_mode)?;
    if let Some(item) = &p.held_item {
        let held = lua.create_table()?;
        held.set("item", item.as_str())?;
        t.set("held", held)?;
    }
    let effects = lua.create_table_with_capacity(p.effects.len(), 0)?;
    for (i, eff) in p.effects.iter().enumerate() {
        effects.set(i + 1, eff.as_str())?;
    }
    t.set("effects", effects)?;
    let armor = lua.create_table_with_capacity(p.armor.len(), 0)?;
    for (i, a) in p.armor.iter().enumerate() {
        armor.set(i + 1, a.as_str())?;
    }
    t.set("armor", armor)?;
    Ok(t)
}

pub fn nearby_to_lua(lua: &Lua, n: &NearbyEntitySnapshot) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, 7)?;
    t.set("id", n.id)?;
    t.set("velocity", vec3_to_lua(n.velocity))?;
    t.set("kind", n.kind.as_str())?;
    t.set("position", vec3_to_lua(n.position))?;
    t.set("distance", n.distance)?;
    t.set("hostile", n.hostile)?;
    Ok(t)
}

fn parse_goal_flags(table: Option<Table>) -> GoalFlags {
    let Some(table) = table else {
        return GoalFlags::NONE;
    };
    let mut flags = GoalFlags::NONE;
    for flag in table.sequence_values::<String>().flatten() {
        flags = match flag.to_ascii_lowercase().as_str() {
            "move" => flags.union(GoalFlags::MOVE),
            "look" => flags.union(GoalFlags::LOOK),
            "jump" => flags.union(GoalFlags::JUMP),
            "target" => flags.union(GoalFlags::TARGET),
            _ => flags,
        };
    }
    flags
}
