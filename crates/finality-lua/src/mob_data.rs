//! `mob.data`: one Luau table for each mob, which every callback gets, from the mob's first callback until it leaves.
//!
//! What a mob saves is an [`EntityAiState`]. Turning it into a table and back is the dear part of a callback, so it is
//! done once to load it, and once a tick to see whether scripts changed it ([`LuauRuntime::settle`]).
use crate::runtime::LuauRuntime;
use crate::state::{EntityAiState, TooLarge, encode, state_to_lua_table};
use mlua::{Table, Value};

impl LuauRuntime {
    /// The `mob.data` of entity `id`.
    pub(crate) fn mob_data(&self, id: u32) -> mlua::Result<Table> {
        if let Some(table) = self.mob_data.raw_get::<Option<Table>>(id)? {
            return Ok(table);
        }
        let saved = self.bridge().lock().unwrap().entity_states.get(&id).cloned().unwrap_or_default();
        let table = state_to_lua_table(self.lua(), &saved)?;
        self.mob_data.raw_set(id, &table)?;
        Ok(table)
    }

    /// Whether the saved data of entity `id` is in memory.
    pub(crate) fn knows_mob(&self, id: u32) -> bool {
        self.mob_data.raw_get::<Option<Table>>(id).is_ok_and(|table| table.is_some())
            || self.bridge().lock().unwrap().entity_states.contains_key(&id)
    }

    /// Takes what entity `id` saved into memory.
    pub(crate) fn load_mob(&self, id: u32, saved: EntityAiState) {
        let _ = self.mob_data.raw_set(id, Value::Nil);
        let mut b = self.bridge().lock().unwrap();
        b.social.restore(id, &saved);
        b.touched.remove(&id);
        b.dirty_states.remove(&id);
        b.entity_states.insert(id, saved);
    }

    /// A callback has had the `mob.data` of entity `id`, and may have changed it.
    pub(crate) fn touched(&self, id: u32) {
        self.bridge().lock().unwrap().touched.insert(id);
    }

    /// Takes over what scripts changed in the `mob.data` of entity `id`, to be saved with the entity. On `TooLarge` it
    /// is as it was before again.
    pub(crate) fn settle(&self, id: u32) -> Result<(), TooLarge> {
        if !self.bridge().lock().unwrap().touched.remove(&id) {
            return Ok(());
        }
        let Ok(Some(table)) = self.mob_data.raw_get::<Option<Table>>(id) else {
            return Ok(());
        };
        let encoded = encode(&table);
        // What can't be saved must not seem to be kept: scripts get what was saved back.
        if !matches!(encoded, Ok((_, true))) {
            let _ = self.mob_data.raw_set(id, Value::Nil);
        }
        if encoded.is_err() {
            self.warn_once("mob.data is too large to save; what it held before is kept".into());
        }
        let (state, _) = encoded?;
        let mut b = self.bridge().lock().unwrap();
        if b.entity_states.get(&id).map_or(state.json != "{}", |saved| *saved != state) {
            b.social.restore(id, &state);
            b.entity_states.insert(id, state);
            b.dirty_states.insert(id);
        }
        Ok(())
    }

    /// What entity `id` would save now.
    pub fn entity_state(&self, id: u32) -> EntityAiState {
        let _ = self.settle(id);
        self.bridge().lock().unwrap().entity_states.get(&id).cloned().unwrap_or_default()
    }

    /// Gives scripts that were reloaded tables without anything of the old ones in them.
    pub(crate) fn renew_mob_data(&self) {
        let touched: Vec<u32> = self.bridge().lock().unwrap().touched.iter().copied().collect();
        for id in touched {
            let _ = self.settle(id);
        }
        let _ = self.mob_data.clear();
    }

    /// Entity `id` left, with what it saved.
    pub(crate) fn forget_mob(&self, id: u32) {
        let _ = self.mob_data.raw_set(id, Value::Nil);
        let mut b = self.bridge().lock().unwrap();
        b.social.remove(id);
        b.entity_states.remove(&id);
        b.touched.remove(&id);
        b.dirty_states.remove(&id);
    }

    /// The world closed.
    pub(crate) fn forget_mobs(&self) {
        let _ = self.mob_data.clear();
        let mut b = self.bridge().lock().unwrap();
        b.entity_states.clear();
        b.touched.clear();
        b.dirty_states.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rt: &LuauRuntime, id: u32, script: &str) {
        let data = rt.mob_data(id).unwrap();
        rt.lua().load(format!("local data = ... {script}")).call::<()>(data).unwrap();
        rt.touched(id);
    }

    fn saved(rt: &LuauRuntime, id: u32) -> String {
        rt.entity_state(id).json
    }

    #[test]
    fn callbacks_share_one_table_which_is_saved_once() {
        let rt = LuauRuntime::new(Vec::new()).unwrap();
        run(&rt, 1, "data.list = { 1, 2 }; data.n = 1");
        run(&rt, 1, "table.insert(data.list, 3); data.n += 1");
        run(&rt, 2, "assert(next(data) == nil)");
        assert!(rt.bridge().lock().unwrap().dirty_states.is_empty(), "nothing is converted before it is asked for");
        assert_eq!(saved(&rt, 1), r#"{"list":[1,2,3],"n":2}"#);
        assert_eq!(saved(&rt, 2), "{}");
        let dirty = |rt: &LuauRuntime| std::mem::take(&mut rt.bridge().lock().unwrap().dirty_states);
        assert_eq!(dirty(&rt).into_iter().collect::<Vec<_>>(), [1]);
        run(&rt, 1, "data.n = 2");
        saved(&rt, 1);
        assert!(dirty(&rt).is_empty(), "what stayed the same is not saved again");
    }

    #[test]
    fn what_cannot_be_saved_does_not_seem_kept() {
        let rt = LuauRuntime::new(Vec::new()).unwrap();
        run(&rt, 1, "data.at = vector.create(1, 2, 3); data.f = print; data.inf = math.huge; data.n = 1; data.list = { 1, print }");
        assert_eq!(saved(&rt, 1), r#"{"at":{"x":1.0,"y":2.0,"z":3.0},"list":[1],"n":1}"#);
        run(&rt, 1, "assert(type(data.at) == 'table' and data.at.y == 2 and not data.f and not data.inf and #data.list == 1)");
        run(&rt, 1, "setmetatable(data, { __index = { ghost = 1 } })");
        saved(&rt, 1);
        run(&rt, 1, "assert(data.ghost == nil and data.n == 1)");
        // Too much of it: all is as it was.
        run(&rt, 1, "data.n = 2; for i = 1, 60000 do data[i] = i end");
        assert!(rt.settle(1).is_err());
        run(&rt, 1, "assert(data.n == 1 and data[1] == nil)");
        assert!(saved(&rt, 1).contains(r#""n":1"#));
    }

    #[test]
    fn aliases_and_readonly_tables_are_saved_as_plain_tables() {
        let rt = LuauRuntime::new(Vec::new()).unwrap();
        run(&rt, 1, "data.a = {x = 1}; data.b = data.a; data.c = table.freeze({y = 2})");
        assert!(rt.settle(1).is_ok());
        run(&rt, 1, "assert(data.a.x == 1 and data.b.x == 1 and data.a ~= data.b and not table.isfrozen(data.c))");
        run(&rt, 1, "data.a = string.rep('ก', 21846)");
        assert!(rt.settle(1).is_err(), "modified UTF-8 exceeds the disk limit");
        run(&rt, 1, "assert(data.a.x == 1)");
    }

    #[test]
    fn a_mob_that_comes_back_has_what_it_saved() {
        let rt = LuauRuntime::new(Vec::new()).unwrap();
        run(&rt, 1, "data.n = 5");
        let kept = rt.entity_state(1);
        rt.forget_mob(1);
        assert!(!rt.knows_mob(1));
        run(&rt, 1, "assert(data.n == nil)");
        rt.load_mob(1, kept);
        run(&rt, 1, "assert(data.n == 5); data.n = 6");
        rt.renew_mob_data();
        run(&rt, 1, "assert(data.n == 6)");
        rt.forget_mobs();
        run(&rt, 1, "assert(data.n == nil)");
    }
}
