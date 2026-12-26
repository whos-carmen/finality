use super::*;
use crate::game::native_entity_refs::tests::with_game_at;
use finality_lua::{AI_STATE_ATTACHMENT, ScriptPackage};
use mod_api::Holder;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const COW: u32 = 91;
const OWN: u32 = 92;
const PIG: u32 = 93;

const COUNTING: &str = r#"
    local mod = require("@modkit").mod("counter")
    for _, kind in ipairs(KINDS) do
        mod:entity(kind):on_tick(function(mob) mob.data.ticks = (mob.data.ticks or 0) + 1 end)
    end
    mod:entity("minecraft:pig"):on_hurt(function() end)
"#;

#[cfg(unix)]
/// The prepared resources with a mob type `counter:own`, as the content loader copies a mod's from its template.
fn resources_with_own_mob(at: &Path) -> PathBuf {
    let base = PathBuf::from(std::env::var_os("HORIZON_TEST_RESOURCES").unwrap());
    let root = at.join("resources");
    std::fs::create_dir(&root).unwrap();
    for entry in std::fs::read_dir(&base).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "entity-types.json" {
            let types = std::fs::read(entry.path()).unwrap();
            let mut types: serde_json::Value = serde_json::from_slice(&types).unwrap();
            types["counter:own"] = types["minecraft:cow"].clone();
            types["counter:own"]["template"] = "minecraft:cow".into();
            std::fs::write(root.join("entity-types.json"), types.to_string()).unwrap();
        } else {
            std::os::unix::fs::symlink(entry.path(), root.join(entry.file_name())).unwrap();
        }
    }
    root
}

/// A Luau `on_tick` runs once each tick of a living mob, of vanilla or of a mod, and what it changes in `mob.data` is
/// saved. A reload may add and remove it, and while no script has one the game doesn't keep track of what ticks.
#[cfg(unix)]
#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_on_tick_runs_for_vanilla_mobs_too() {
    if crate::game::native_entity_refs::tests::run_fresh_cases(
        "game::native_goal_ticks::finality_on_tick_tests::finality_on_tick_runs_for_vanilla_mobs_too",
        "FINALITY_ON_TICK_TEST",
        &["on_tick"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    let script = |kinds: &str| {
        let source = COUNTING.replace("KINDS", kinds);
        std::fs::write(dir.path().join("scripts/init.luau"), source).unwrap();
    };
    script(r#"{ "minecraft:cow", "counter:own" }"#);
    finality_lua::register_packages(vec![ScriptPackage {
        mod_id: "counter".into(),
        path: dir.path().to_owned(),
    }]);
    mod_platform::testing::with_mods(vec![finality_lua::mod_entry()].into(), || {
        crate::game::api_values::install_parts(&[finality_lua::mod_entry()]).unwrap();
        with_game_at(resources_with_own_mob(dir.path()), |game| {
            game.options.dedicated = Some(Vec::new());
            let mut chunk = crate::chunk::Chunk::empty(0, 0);
            chunk.lit = true;
            game.world.chunks.insert((0, 0), Arc::new(chunk));
            for (id, kind, x) in [
                (COW, "minecraft:cow", 1.0),
                (OWN, "counter:own", 5.0),
                (PIG, "minecraft:pig", 9.0),
            ] {
                let kind = game.res.mob_types().get(kind).unwrap().clone();
                let mut mob = Mob::new(id, kind, Vec3::new(x, 80.0, 0.5), 0.0);
                mob.no_ai = true;
                mob.no_gravity = true;
                game.mobs.push(mob);
            }
            let _world = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
            horizon_client::set_entity_attachment_snapshot(finality_lua::snapshot_entity_attachments);
            // How often each mob's saved data says it ticked, after `ticks` more of them.
            let after = |game: &mut super::super::Game<'_>, ticks: usize| {
                for _ in 0..ticks {
                    game.world.game_time += 1;
                    game.tick_creature_entities().unwrap();
                    let host: &mut dyn mod_api::ServerHost = game;
                    let level = host.levels().list_levels()[0];
                    game.native_level_tick_post(level);
                }
                [COW, OWN, PIG].map(|id| {
                    let saved = AI_STATE_ATTACHMENT.get(game, Holder::Entity(id)).unwrap();
                    let data: serde_json::Value =
                        serde_json::from_str(&saved.json).unwrap_or_default();
                    data["ticks"].as_i64().unwrap_or(0)
                })
            };
            assert_eq!(after(game, 5), [5, 5, 0]);
            // Dying, it goes on ticking until it falls over.
            game.mobs
                .iter_mut()
                .find(|mob| mob.id == COW)
                .unwrap()
                .health = 0.0;
            assert_eq!(after(game, 3), [5, 8, 0]);
            game.mobs
                .iter_mut()
                .find(|mob| mob.id == COW)
                .unwrap()
                .health = 10.0;

            script(r#"{ "minecraft:pig" }"#);
            assert!(finality_lua::reload(None, None).unwrap().errors.is_empty());
            assert_eq!(after(game, 2), [5, 8, 2]);
            assert!(game.native_tick_round().is_listening());

            script("{}");
            assert!(finality_lua::reload(None, None).unwrap().errors.is_empty());
            assert!(!game.native_tick_round().is_listening());
            assert_eq!(after(game, 2), [5, 8, 2]);

            // A save or unload inside this tick must see the change even though the level has not flushed.
            script(r#"{ "minecraft:cow" }"#);
            assert!(finality_lua::reload(None, None).unwrap().errors.is_empty());
            game.world.game_time += 1;
            game.tick_creature_entities().unwrap();
            for unload in [false, true] {
                let chunks = game.entity_chunks(&[(0, 0)].into_iter().collect(), unload);
                let cow = chunks.iter().flat_map(|(_, tags)| tags)
                    .find(|tag| horizon_client::entity_nbt::kind(tag).as_deref() == Some("minecraft:cow"))
                    .expect("cow was saved");
                let data = cow.get(horizon_mod_runtime::attachments::ATTACHMENTS_KEY).unwrap()
                    .get("finality_lua").unwrap().get("state").unwrap().get("value").unwrap();
                assert_eq!(data.get("ticks"), Some(&horizon_core::nbt::Tag::Long(6)));
            }

        });
    });
}
