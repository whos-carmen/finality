//! Reloading scripts a piece at a time.
//!
//! Scripts are divided into *units*: a mod (`my_mod`), or a set of its scripts that the mod
//! named with `M:script_set` (`my_mod/ai`). A reload clears and re-runs only the units it has
//! to: the ones asked for (or edited), the ones that `require` from them, and those scripting
//! the same entity type. Everything else keeps its timers, windows, commands and module state.

use crate::runtime::{LuauRuntime, SharedBridge};
use crate::scripts::{LoadedScript, ScriptBundle, load_bundle};
use mlua::{RegistryKey, Value};
use std::collections::BTreeSet;

/// Scripts of one mod that reload together, declared with `M:script_set(name, modules)`.
#[derive(Clone, Debug)]
pub struct ScriptSet {
    pub mod_id: String,
    pub name: String,
    /// Module names; each also covers the modules in the folder of that name.
    pub modules: Vec<String>,
}

impl ScriptSet {
    pub fn unit(&self) -> String {
        format!("{}/{}", self.mod_id, self.name)
    }

    fn covers(&self, module: &str) -> bool {
        self.modules.iter().any(|m| within(module, m))
    }
}

/// Whether `module` is `parent` or lies in the folder of that name.
fn within(module: &str, parent: &str) -> bool {
    module.strip_prefix(parent).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The mod a unit belongs to.
pub fn mod_of(unit: &str) -> &str {
    unit.split_once('/').map_or(unit, |(mod_id, _)| mod_id)
}

/// The unit a script belongs to.
pub(crate) fn unit_of(sets: &[ScriptSet], script: &LoadedScript) -> String {
    sets.iter()
        .find(|set| set.mod_id == script.mod_id && set.covers(&script.module_name))
        .map_or_else(|| script.mod_id.clone(), ScriptSet::unit)
}

/// What a reload did.
#[derive(Clone, Debug, Default)]
pub struct ReloadReport {
    pub generation: u64,
    /// What ran again: `my_mod` for all of a mod, `my_mod/ai` for one of its sets.
    pub reloaded: Vec<String>,
    /// One message per unit that failed. A script that doesn't parse leaves the running version
    /// of its unit in place.
    pub errors: Vec<String>,
    /// Whether mods now register other commands than before.
    pub commands_changed: bool,
}

impl LuauRuntime {
    /// Reloads whatever changed on disk. Each edit is tried once, so a broken file is reported
    /// once and not on every check.
    pub fn reload_if_changed(&mut self) -> Result<ReloadReport, String> {
        let next = load_bundle(&self.packages);
        let changed = {
            let b = self.bridge().lock().unwrap();
            let mut changed = BTreeSet::new();
            for (key, script) in &next.modules {
                if self.seen.modules.get(key).is_none_or(|old| (&old.source, &old.unreadable) != (&script.source, &script.unreadable)) {
                    changed.insert(unit_of(&b.sets, script));
                }
            }
            for (key, script) in &self.seen.modules {
                if !next.modules.contains_key(key) {
                    changed.insert(unit_of(&b.sets, script));
                }
            }
            changed
        };
        if changed.is_empty() {
            return Ok(ReloadReport { generation: self.generation(), ..Default::default() });
        }
        let report = self.reload_units(changed, &next);
        self.seen = next;
        Ok(report)
    }

    /// Reloads every mod's scripts, one mod's, or one of its sets. Saved entity state is kept.
    pub fn reload(&mut self, mod_id: Option<&str>, set: Option<&str>) -> Result<ReloadReport, String> {
        let next = load_bundle(&self.packages);
        let mut targets = self.reload_targets();
        for script in next.modules.values() {
            if !targets.iter().any(|(id, _)| *id == script.mod_id) {
                targets.push((script.mod_id.clone(), Vec::new()));
            }
        }
        let mut wanted = BTreeSet::new();
        if let Some(mod_id) = mod_id {
            let Some((_, sets)) = targets.iter().find(|(id, _)| id == mod_id) else {
                let known: Vec<_> = targets.into_iter().map(|(id, _)| id).collect();
                return Err(format!("no scripts from a mod called \"{mod_id}\"; there are: {}", known.join(", ")));
            };
            match set {
                None => _ = wanted.insert(mod_id.to_owned()),
                Some(set) if sets.iter().any(|s| s == set) => _ = wanted.insert(format!("{mod_id}/{set}")),
                Some(set) if sets.is_empty() => {
                    return Err(format!("{mod_id} has no script sets, so no \"{set}\""));
                }
                Some(set) => {
                    return Err(format!("{mod_id} has no script set called \"{set}\"; there are: {}", sets.join(", ")));
                }
            }
        } else {
            wanted.extend(targets.into_iter().map(|(id, _)| id));
        }
        // A whole mod includes the files of its sets.
        let wanted = with_sets(&self.bridge().lock().unwrap().sets, wanted);
        let report = self.reload_units(wanted.clone(), &next);
        let sets = self.bridge().lock().unwrap().sets.clone();
        self.seen.replace(&next, |script| {
            let unit = unit_of(&sets, script);
            wanted.contains(&unit) || wanted.contains(&script.mod_id)
        });
        Ok(report)
    }

    /// The mods that have scripts and the names of their sets.
    pub fn reload_targets(&self) -> Vec<(String, Vec<String>)> {
        let b = self.bridge().lock().unwrap();
        let mods: BTreeSet<&String> = b.bundle.modules.values().map(|s| &s.mod_id).collect();
        mods.into_iter()
            .map(|id| {
                let sets = b.sets.iter().filter(|set| set.mod_id == *id).map(|set| set.name.clone());
                (id.clone(), sets.collect())
            })
            .collect()
    }

    fn reload_units(&mut self, mut wanted: BTreeSet<String>, next: &ScriptBundle) -> ReloadReport {
        let sets = self.bridge().lock().unwrap().sets.clone();
        let mut errors = Vec::new();
        wanted.retain(|unit| match self.check_syntax(unit, &sets, next) {
            Ok(()) => true,
            Err(err) => {
                errors.push(err);
                false
            }
        });
        if wanted.is_empty() {
            self.bridge().lock().unwrap().last_error = errors.last().cloned();
            return ReloadReport { generation: self.generation(), errors, ..Default::default() };
        }

        self.renew_mob_data();
        let commands_before = self.command_specs();
        let (affected, old_windows) = {
            let mut b = self.bridge().lock().unwrap();
            // A unit that failed to start may have been waiting for exactly this change.
            let affected = affected_units(&b, wanted.iter().chain(b.failed.keys()).cloned().collect());
            self.forget_modules(&b, &affected);
            let old_windows = self.unload(&mut b, &affected);
            b.bundle.replace(next, |script| wanted.contains(&unit_of(&sets, script)));
            b.failed.retain(|unit, _| !affected.contains(unit));
            b.stopped.retain(|unit| !affected.contains(unit));
            b.warned.clear();
            // Running a mod's own scripts declares its sets again.
            b.sets.retain(|set| !affected.contains(&set.mod_id));
            b.registry.generation += 1;
            b.last_error = None;
            (affected, old_windows)
        };
        self.bridge().lock().unwrap().ui.emit(serde_json::json!({ "op": "reload_assets" }), None);

        let mut reloaded = Vec::new();
        let order = self.bridge().lock().unwrap().bundle.package_order.clone();
        for mod_id in order {
            if affected.contains(&mod_id) {
                let _ = self.run_entry(&mod_id);
                reloaded.push(mod_id);
                continue;
            }
            for set in sets.iter().filter(|set| set.mod_id == mod_id && affected.contains(&set.unit())) {
                self.run_set(set);
                reloaded.push(set.unit());
            }
        }

        let commands_changed = self.command_specs() != commands_before;
        let mut b = self.bridge().lock().unwrap();
        // A window the new scripts did not declare again has nobody left to draw it.
        let kept = b.registry.ui_windows.clone();
        for id in old_windows.into_iter().filter(|id| !kept.contains_key(id)) {
            b.ui.emit(serde_json::json!({ "op": "remove", "id": id }), None);
        }
        errors.extend(b.failed.values().cloned());
        ReloadReport { generation: b.registry.generation, reloaded, errors, commands_changed }
    }

    /// Parses the scripts of `unit` that are in use, so that a half-typed edit is caught
    /// before the running version is torn down. Files nothing has loaded may be anything.
    fn check_syntax(&self, unit: &str, sets: &[ScriptSet], next: &ScriptBundle) -> Result<(), String> {
        for (key, script) in &next.modules {
            let used = script.module_name == "init" || self.modules.is_loaded(key);
            if used && unit_of(sets, script) == unit {
                if let Some(err) = &script.unreadable {
                    return Err(format!("{unit}: {err} (still running the previous version)"));
                }
                self.lua()
                    .load(&script.source)
                    .set_name(script.chunk_name())
                    .into_function()
                    .map_err(|err| format!("{unit}: {err} (still running the previous version)"))?;
            }
        }
        Ok(())
    }

    /// Drops everything `units` registered and returns the windows they had declared.
    fn unload(&self, b: &mut SharedBridge, units: &BTreeSet<String>) -> Vec<String> {
        let mut keys: Vec<RegistryKey> = b.scheduler.take_tasks_of(units);
        let registry = &mut b.registry;
        let kinds: Vec<_> = registry
            .entities
            .iter()
            .filter(|(_, def)| !def.scripted_by.is_disjoint(units))
            .map(|(kind, _)| kind.clone())
            .collect();
        for def in kinds.iter().filter_map(|kind| registry.entities.remove(kind)) {
            keys.extend(def.goals.into_iter().map(|g| g.definition));
            let callbacks = [def.on_spawned, def.on_tick, def.on_hurt, def.on_interact, def.on_death];
            keys.extend(callbacks.into_iter().flatten().map(|(_, key)| key));
        }
        keys.extend(registry.commands.extract_if(.., |c| units.contains(&c.spec.mod_id)).map(|c| c.handler));
        for listeners in registry.events.values_mut() {
            keys.extend(listeners.extract_if(.., |l| units.contains(&l.mod_id)).map(|l| l.callback));
        }
        for listeners in registry.panel_listeners.values_mut() {
            keys.extend(listeners.extract_if(.., |(unit, _)| units.contains(unit)).map(|(_, key)| key));
        }
        registry.computers.retain(|_, c| !units.contains(&c.unit));
        registry.events.retain(|_, l| !l.is_empty());
        registry.panel_listeners.retain(|_, l| !l.is_empty());
        for key in keys {
            let _ = self.lua().remove_registry_value(key);
        }
        for users in b.required_by.values_mut() {
            users.retain(|unit| !units.contains(unit));
        }
        registry.ui_windows.extract_if(|_, owner| units.contains(owner)).map(|(id, _)| id).collect()
    }

    /// Forgets the cached modules of `units`, and the global variables of mods reloaded whole.
    fn forget_modules(&self, b: &SharedBridge, units: &BTreeSet<String>) {
        for (key, script) in &b.bundle.modules {
            if units.contains(&unit_of(&b.sets, script)) {
                let _ = self.modules.loaded.raw_set(key.as_str(), Value::Nil);
            }
        }
        for unit in units {
            let _ = self.modules.envs.raw_set(unit.as_str(), Value::Nil);
        }
    }
}

/// `units` plus the sets of every mod in it.
fn with_sets(sets: &[ScriptSet], mut units: BTreeSet<String>) -> BTreeSet<String> {
    for set in sets {
        if units.contains(&set.mod_id) {
            units.insert(set.unit());
        }
    }
    units
}

/// `units` plus every unit that holds something of theirs: modules it required from them, or
/// callbacks on the same entity type. A mod's own scripts declare its sets, so those follow.
fn affected_units(b: &SharedBridge, mut units: BTreeSet<String>) -> BTreeSet<String> {
    loop {
        let before = units.len();
        units = with_sets(&b.sets, units);
        for (unit, users) in &b.required_by {
            if units.contains(unit) {
                units.extend(users.iter().cloned());
            }
        }
        for def in b.registry.entities.values() {
            if !def.scripted_by.is_disjoint(&units) {
                units.extend(def.scripted_by.iter().cloned());
            }
        }
        if units.len() == before {
            return units;
        }
    }
}

/// Checks a new `M:script_set` declaration against the mod's scripts and other sets.
pub(crate) fn validate_set(
    set: &ScriptSet,
    b: &SharedBridge,
    is_loaded: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let name = &set.name;
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!("script set name {name:?} may only use letters, digits, _ and -"));
    }
    if set.modules.is_empty() {
        return Err(format!("script set \"{name}\" names no scripts"));
    }
    for module in &set.modules {
        if within("init", module) {
            return Err(format!("script set \"{name}\" can't hold init, which declares the sets"));
        }
        let mut members = b
            .bundle
            .modules
            .iter()
            .filter(|(_, s)| s.mod_id == set.mod_id && within(&s.module_name, module))
            .peekable();
        if members.peek().is_none() {
            return Err(format!("script set \"{name}\": there is no scripts/{module}.luau or scripts/{module}/"));
        }
        if let Some((_, script)) = members.find(|(key, _)| is_loaded(key)) {
            return Err(format!(
                "script set \"{name}\": {} was already required; declare the set before that",
                script.archive_path
            ));
        }
    }
    for other in b.sets.iter().filter(|other| other.mod_id == set.mod_id) {
        if other.name == *name {
            return Err(format!("script set \"{name}\" is declared twice"));
        }
        let shared = set
            .modules
            .iter()
            .find(|m| other.modules.iter().any(|o| within(m, o) || within(o, m)));
        if let Some(module) = shared {
            return Err(format!("{module} is in both script sets \"{name}\" and \"{}\"", other.name));
        }
    }
    Ok(())
}
