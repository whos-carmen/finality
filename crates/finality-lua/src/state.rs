//! Native nested NBT <-> serde_json::Value <-> mlua::Value state bridge backed by
//! Horizon's `EntityPartState` / `AttachmentType`.
//!
//! Replaces the old `finality_blob` + `loadstring` string-eval workaround with real
//! structured NBT inside each entity's attachment map.

use horizon_core::nbt::{Compound, JavaString, Tag};
use mod_api::{AttachmentCodec, AttachmentError, AttachmentType, Wire};
use serde_json::{Map, Value as JsonValue};

/// Persisted per-entity AI state.
///
/// Crosses the Horizon `Wire` boundary as canonical JSON text (opaque string) while
/// saving to chunk/entity NBT as true nested NBT compounds, lists, longs, doubles,
/// bytes (booleans), and strings.
#[derive(Clone, Debug, PartialEq, Eq, Wire)]
pub struct EntityAiState {
    pub json: String,
}

impl Default for EntityAiState {
    fn default() -> Self {
        Self {
            json: "{}".to_owned(),
        }
    }
}

impl EntityAiState {
    pub fn from_map(map: Map<String, JsonValue>) -> Self {
        let json = serde_json::to_string(&JsonValue::Object(map))
            .unwrap_or_else(|_| "{}".to_owned());
        Self { json }
    }

    pub fn to_map(&self) -> Map<String, JsonValue> {
        match serde_json::from_str::<JsonValue>(&self.json) {
            Ok(JsonValue::Object(map)) => map,
            _ => Map::new(),
        }
    }

    pub fn encode_nbt(&self) -> Result<Compound, AttachmentError> {
        let map = self.to_map();
        let mut compound = Compound::default();
        for (k, v) in map {
            if let Some(tag) = json_to_nbt(&v) {
                compound.insert(JavaString::from(k.as_str()), tag);
            }
        }
        Ok(compound)
    }

    pub fn decode_nbt(compound: &Compound) -> Result<Self, AttachmentError> {
        let mut map = Map::new();
        for (k, v) in compound.iter() {
            if let Ok(key) = k.to_string() { map.insert(key, nbt_to_json(v)); }
        }
        Ok(Self::from_map(map))
    }
}

fn encode_state(value: &EntityAiState) -> Result<Compound, AttachmentError> {
    value.encode_nbt()
}

fn decode_state(saved: &Compound) -> Result<EntityAiState, AttachmentError> {
    EntityAiState::decode_nbt(saved)
}

/// Process-wide attachment type storing per-mob Luau state (`finality_lua:state`).
pub static AI_STATE_ATTACHMENT: AttachmentType<EntityAiState> = AttachmentType {
    namespace: "finality_lua",
    name: "state",
    default: EntityAiState::default,
    codec: Some(AttachmentCodec {
        encode: encode_state,
        decode: decode_state,
    }),
    copy_on_death: false,
    sync: false,
};

/// Converts a `serde_json::Value` into a native `horizon_core::nbt::Tag`.
///
/// Encoding rules (lossless for every JSON/Luau primitive):
/// - `Bool(b)` -> `Tag::Byte(1 | 0)`
/// - `Number` (int) -> `Tag::Long(i64)` (integers never use `Byte`)
/// - `Number` (float) -> `Tag::Double(f.to_bits())`
/// - `String(s)` -> `Tag::String(JavaString)`
/// - `Array(arr)` -> `Tag::List(...)` (null elements skipped)
/// - `Object(obj)` -> `Tag::Compound(...)` (null values omitted)
/// - `Null` -> `None`
pub fn json_to_nbt(value: &JsonValue) -> Option<Tag> {
    match value {
        JsonValue::Null => None,
        JsonValue::Bool(b) => Some(Tag::Byte(if *b { 1 } else { 0 })),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Tag::Long(i))
            } else if let Some(u) = n.as_u64() {
                Some(Tag::Long(u as i64))
            } else {
                n.as_f64().map(|f| Tag::Double(f.to_bits()))
            }
        }
        JsonValue::String(s) => Some(Tag::String(JavaString::from(s.as_str()))),
        JsonValue::Array(items) => {
            let list = items.iter().filter_map(json_to_nbt).collect();
            Some(Tag::List(list))
        }
        JsonValue::Object(obj) => {
            let mut compound = Compound::default();
            for (k, v) in obj {
                if let Some(tag) = json_to_nbt(v) {
                    compound.insert(JavaString::from(k.as_str()), tag);
                }
            }
            Some(Tag::Compound(compound))
        }
    }
}

/// Converts a native `horizon_core::nbt::Tag` back into a `serde_json::Value`.
pub fn nbt_to_json(tag: &Tag) -> JsonValue {
    match tag {
        Tag::End => JsonValue::Null,
        Tag::Byte(b) => JsonValue::Bool(*b != 0),
        Tag::Short(s) => JsonValue::from(*s),
        Tag::Int(i) => JsonValue::from(*i),
        Tag::Long(l) => JsonValue::from(*l),
        Tag::Float(bits) => {
            let f = f32::from_bits(*bits) as f64;
            serde_json::Number::from_f64(f)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null)
        }
        Tag::Double(bits) => {
            let f = f64::from_bits(*bits);
            serde_json::Number::from_f64(f)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null)
        }
        Tag::ByteArray(bytes) => {
            JsonValue::Array(bytes.iter().map(|b| JsonValue::from(*b)).collect())
        }
        Tag::String(s) => JsonValue::String(s.to_string().unwrap_or_default()),
        Tag::List(items) => JsonValue::Array(items.iter().map(nbt_to_json).collect()),
        Tag::Compound(compound) => {
            let mut map = Map::new();
            for (k, v) in compound.iter() {
                if let Ok(key) = k.to_string() { map.insert(key, nbt_to_json(v)); }
            }
            JsonValue::Object(map)
        }
        Tag::IntArray(ints) => JsonValue::Array(ints.iter().map(|i| JsonValue::from(*i)).collect()),
        Tag::LongArray(longs) => {
            JsonValue::Array(longs.iter().map(|l| JsonValue::from(*l)).collect())
        }
    }
}

/// Lossily converts a Luau value into JSON, stripping non-serializable values
/// (functions, threads, userdata) instead of failing a save.
/// Native Luau `vector` values serialize as `{ x, y, z }` objects.
/// None for a value that has no JSON, or is too large.
pub fn lua_value_to_json(value: &mlua::Value) -> Option<JsonValue> {
    Encoder::new(false).value(value).ok().flatten()
}

const MAX_STATE_DEPTH: usize = 32;
/// Values one saved table may hold, however they are nested. A table that is reached twice counts twice.
const MAX_STATE_VALUES: usize = 50_000;

/// Marks a key that is a number in saved tables, `{ [42] = true }` as `"#42"`: JSON and NBT only have text keys.
/// A text key that starts with it gets a second one.
const NUMBER_KEY: char = '#';

/// The text of a number that is a key.
fn number_key(n: f64) -> String {
    format!("{NUMBER_KEY}{n}")
}

/// A key of a saved table as the script had it.
fn saved_key(lua: &mlua::Lua, key: &str) -> mlua::Result<mlua::Value> {
    if let Some(rest) = key.strip_prefix(NUMBER_KEY) {
        if rest.starts_with(NUMBER_KEY) {
            return Ok(mlua::Value::String(lua.create_string(rest)?));
        }
        if let Ok(n) = rest.parse::<f64>() {
            return Ok(mlua::Value::Number(n));
        }
    }
    Ok(mlua::Value::String(lua.create_string(key)?))
}

/// A text key of a saved table as the script had it, for code that reads the JSON itself.
pub(crate) fn saved_text_key(key: &str) -> &str {
    key.strip_prefix(NUMBER_KEY).filter(|rest| rest.starts_with(NUMBER_KEY)).unwrap_or(key)
}

/// The value holds more than [`MAX_STATE_VALUES`].
#[derive(Debug)]
pub struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("too much script state to save")
    }
}
impl std::error::Error for TooLarge {}

/// The disk writer replaces strings that exceed its modified UTF-8 limit with an empty string.
fn check_saved_string(text: &str, prefix: usize) -> Result<(), TooLarge> {
    let max = usize::from(u16::MAX) - prefix;
    if text.len() > max || (text.len() > max / 2 && text.encode_utf16().map(|c| match c {
        1..=127 => 1,
        0..=2047 => 2,
        _ => 3,
    }).sum::<usize>() > max) {
        return Err(TooLarge);
    }
    Ok(())
}

struct Encoder {
    /// For a saved table: keeps number keys apart from text.
    saved: bool,
    left: usize,
    /// Whether what was saved gives the same table back: nothing was left out or turned into something else.
    exact: bool,
    /// The tables being converted, outermost first. One that comes up again inside itself is left out.
    path: Vec<*const std::ffi::c_void>,
    seen: std::collections::HashSet<*const std::ffi::c_void>,
}

impl Encoder {
    fn new(saved: bool) -> Self {
        Self { saved, left: MAX_STATE_VALUES, exact: true, path: Vec::new(), seen: Default::default() }
    }

    fn value(&mut self, value: &mlua::Value) -> Result<Option<JsonValue>, TooLarge> {
        self.left = self.left.checked_sub(1).ok_or(TooLarge)?;
        let json = self.convert(value)?;
        // A vector is saved as a table.
        self.exact &= json.is_some() && !matches!(value, mlua::Value::Vector(_));
        Ok(json)
    }

    fn convert(&mut self, value: &mlua::Value) -> Result<Option<JsonValue>, TooLarge> {
        Ok(match value {
            mlua::Value::Boolean(b) => Some(JsonValue::Bool(*b)),
            mlua::Value::Integer(i) => Some(JsonValue::from(*i)),
            mlua::Value::Number(n) => serde_json::Number::from_f64(*n).map(JsonValue::Number),
            mlua::Value::Vector(v) => {
                let axes = [("x", v.x()), ("y", v.y()), ("z", v.z())];
                let finite = axes.iter().all(|(_, n)| n.is_finite());
                finite.then(|| JsonValue::Object(axes.map(|(name, n)| (name.to_owned(), JsonValue::from(f64::from(n)))).into_iter().collect()))
            }
            mlua::Value::String(s) => {
                if let Ok(s) = s.to_str() {
                    if self.saved { check_saved_string(&s, 0)?; }
                    Some(JsonValue::String(s.to_owned()))
                } else { None }
            },
            mlua::Value::Table(t) => {
                if self.path.len() > MAX_STATE_DEPTH || self.path.contains(&t.to_pointer()) {
                    return Ok(None);
                }
                if self.saved && self.exact {
                    self.exact = !t.is_readonly() && t.metatable().is_none()
                        && (self.path.is_empty() || self.seen.insert(t.to_pointer()));
                }
                self.path.push(t.to_pointer());
                let list = if self.saved && self.path.len() == 1 { None } else { self.array_len(t) };
                let table = match list {
                    Some(len) => self.list(t, len)?,
                    None => JsonValue::Object(self.map(t)?),
                };
                self.path.pop();
                Some(table)
            }
            mlua::Value::Nil
            | mlua::Value::Function(_)
            | mlua::Value::Thread(_)
            | mlua::Value::UserData(_)
            | mlua::Value::LightUserData(_)
            | mlua::Value::Error(_)
            | mlua::Value::Buffer(_)
            | mlua::Value::Other(_) => None,
        })
    }

    fn list(&mut self, t: &mlua::Table, len: usize) -> Result<JsonValue, TooLarge> {
        let mut items = Vec::new();
        for i in 1..=len {
            if let Ok(v) = t.raw_get::<mlua::Value>(i) {
                items.extend(self.value(&v)?);
            }
        }
        Ok(JsonValue::Array(items))
    }

    fn map(&mut self, t: &mlua::Table) -> Result<Map<String, JsonValue>, TooLarge> {
        let mut map = Map::new();
        t.for_each(|k: mlua::Value, v: mlua::Value| {
            let key = match k {
                mlua::Value::String(s) => match s.to_str() {
                    Ok(s) => {
                        let escaped = self.saved && s.starts_with(NUMBER_KEY);
                        if self.saved {
                            check_saved_string(&s, usize::from(escaped)).map_err(mlua::Error::external)?;
                        }
                        if escaped { format!("{NUMBER_KEY}{}", &*s) } else { s.to_owned() }
                    },
                    Err(_) => {
                        self.exact = false;
                        return Ok(());
                    }
                },
                mlua::Value::Integer(i) if self.saved => number_key(i as f64),
                mlua::Value::Number(f) if self.saved && f.is_finite() => number_key(f),
                mlua::Value::Integer(i) => i.to_string(),
                mlua::Value::Number(f) if f.is_finite() => f.to_string(),
                _ => {
                    self.exact = false;
                    return Ok(());
                }
            };
            if let Some(value) = self.value(&v).map_err(mlua::Error::external)? {
                map.insert(key, value);
            }
            Ok(())
        }).map_err(|_| TooLarge)?;
        Ok(map)
    }

    /// The length of a table that is a list, counting from 1 without a gap (matching Luau/JSON conventions).
    fn array_len(&mut self, t: &mlua::Table) -> Option<usize> {
        let (mut max_index, mut count) = (0usize, 0usize);
        for (k, v) in t.pairs::<mlua::Value, mlua::Value>().flatten() {
            if matches!(
                v,
                mlua::Value::Function(_)
                    | mlua::Value::Thread(_)
                    | mlua::Value::UserData(_)
                    | mlua::Value::LightUserData(_)
                    | mlua::Value::Error(_)
            ) {
                self.exact = false;
                continue;
            }
            let index = match k {
                mlua::Value::Integer(i) if i >= 1 => i as usize,
                mlua::Value::Number(f) if f >= 1.0 && f.fract() == 0.0 => f as usize,
                _ => return None,
            };
            max_index = max_index.max(index);
            count += 1;
        }
        (count > 0 && max_index == count).then_some(max_index)
    }
}

/// Converts a `serde_json::Value` into a Luau value.
pub fn json_to_lua_value(lua: &mlua::Lua, value: &JsonValue) -> mlua::Result<mlua::Value> {
    decode(lua, value, false)
}

fn decode(lua: &mlua::Lua, value: &JsonValue, saved: bool) -> mlua::Result<mlua::Value> {
    match value {
        JsonValue::Null => Ok(mlua::Value::Nil),
        JsonValue::Bool(b) => Ok(mlua::Value::Boolean(*b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(mlua::Value::Integer(i as mlua::Integer))
            } else {
                Ok(mlua::Value::Number(n.as_f64().unwrap_or(0.0)))
            }
        }
        JsonValue::String(s) => Ok(mlua::Value::String(lua.create_string(s)?)),
        JsonValue::Array(items) => {
            let table = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, item) in items.iter().enumerate() {
                table.set(i + 1, decode(lua, item, saved)?)?;
            }
            Ok(mlua::Value::Table(table))
        }
        JsonValue::Object(obj) => {
            let table = lua.create_table_with_capacity(0, obj.len())?;
            for (k, v) in obj {
                let value = decode(lua, v, saved)?;
                if saved { table.set(saved_key(lua, k)?, value)? } else { table.set(k.as_str(), value)? }
            }
            Ok(mlua::Value::Table(table))
        }
    }
}

/// Converts a Luau table into an `EntityAiState`, stripping non-serializable entries.
pub fn lua_table_to_state(table: &mlua::Table) -> Result<EntityAiState, TooLarge> {
    Ok(encode(table)?.0)
}

/// [`lua_table_to_state`], and whether [`state_to_lua_table`] gives the same table back.
pub(crate) fn encode(table: &mlua::Table) -> Result<(EntityAiState, bool), TooLarge> {
    let mut encoder = Encoder::new(true);
    let state = match encoder.value(&mlua::Value::Table(table.clone()))? {
        Some(JsonValue::Object(map)) => EntityAiState::from_map(map),
        _ => EntityAiState::default(),
    };
    Ok((state, encoder.exact))
}

/// Converts an `EntityAiState` into a fresh Luau table.
pub fn state_to_lua_table(lua: &mlua::Lua, state: &EntityAiState) -> mlua::Result<mlua::Table> {
    let map = state.to_map();
    let table = lua.create_table_with_capacity(0, map.len())?;
    for (k, v) in map {
        table.set(saved_key(lua, &k)?, decode(lua, &v, true)?)?;
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a script gets back from a table it saved, through NBT, as `check(t)` sees it.
    fn reload(lua: &mlua::Lua, table: &str, check: &str) -> bool {
        let table = lua.load(table).eval::<mlua::Table>().unwrap();
        let saved = lua_table_to_state(&table).unwrap().encode_nbt().unwrap();
        let back = state_to_lua_table(lua, &EntityAiState::decode_nbt(&saved).unwrap()).unwrap();
        lua.load(format!("local t = ... return {check}")).call::<bool>(back).unwrap()
    }

    #[test]
    fn number_keys_are_still_numbers_when_they_come_back() {
        let lua = mlua::Lua::new();
        for (table, check) in [
            ("{ seen = { [42] = true, [-7] = 'x', [1.5] = 2 } }", "t.seen[42] == true and t.seen[-7] == 'x' and t.seen[1.5] == 2"),
            ("{ seen = { [42] = true } }", "t.seen['42'] == nil"),
            ("{ 'a', 'b' }", "#t == 2 and t[1] == 'a' and t[2] == 'b'"),
            ("{ 'a', name = 'b' }", "t[1] == 'a' and t.name == 'b'"),
            ("{ list = { 1, nil, 3 } }", "t.list[1] == 1 and t.list[2] == nil and t.list[3] == 3"),
            ("{ ['#1'] = 1, ['##'] = 2, ['42'] = 3, ['#x'] = 4 }", "t['#1'] == 1 and t['##'] == 2 and t['42'] == 3 and t['#x'] == 4 and t[1] == nil"),
        ] {
            assert!(reload(&lua, table, check), "{table}");
        }
        // Saved before number keys were kept apart: text, as it was.
        let old = EntityAiState { json: r##"{"42":true,"#x":1}"##.into() };
        let table = state_to_lua_table(&lua, &old).unwrap();
        assert!(table.get::<bool>("42").unwrap() && table.get::<i32>("#x").unwrap() == 1);
        // What goes to a player's UI has no such marks.
        let spec = lua.load("return { [3] = 'c', ['#a'] = 1 }").eval::<mlua::Value>().unwrap();
        assert_eq!(lua_value_to_json(&spec), Some(serde_json::json!({ "3": "c", "#a": 1 })));
    }

    #[test]
    fn linked_and_huge_tables_end() {
        let lua = mlua::Lua::new();
        let linked = "(function()
            local first, last = nil, nil
            for i = 1, 50 do
                local node = { i = i, prev = last }
                if last then last.next = node else first = node end
                last = node
            end
            return { first = first, name = 'list' }
        end)()";
        assert!(reload(&lua, linked, "t.name == 'list' and t.first.i == 1 and t.first.next.i == 2 and t.first.next.prev == nil"));
        // No loop, but every level holds the one below twice.
        let doubled = "local t = { 1 } for _ = 1, 30 do t = { a = t, b = t } end return t";
        let table = lua.load(doubled).eval::<mlua::Table>().unwrap();
        assert!(lua_table_to_state(&table).is_err());
        assert_eq!(lua_value_to_json(&mlua::Value::Table(table)), None);
    }
}
