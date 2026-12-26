use super::*;
use crate::game::native_entity_refs::tests::with_game;
use finality_lua::ScriptPackage;

/// A Luau goal's `mob:attack` lands its mob's own blow once, on a mob or a player, the victim's Luau `on_hurt`
/// hears it, and a target that isn't there or is the mob itself is refused.
#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_luau_goal_attacks_and_the_victim_hears_it() {
    if crate::game::native_entity_refs::tests::run_fresh_cases(
        "game::native_goal_ticks::finality_attack_tests::finality_luau_goal_attacks_and_the_victim_hears_it",
        "FINALITY_ATTACK_TEST",
        &["attack"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
        local kit = require("@modkit")
        local mod = kit.mod("striker")
        local hurt_by = {}
        mod:entity("minecraft:pig"):on_hurt(function(mob, hit) table.insert(hurt_by, hit.causing) end)
        local calls = 0
        mod:entity("minecraft:zombie"):goals({{1, kit.Goal({
            name = "strike", flags = {"move"},
            can_use = function(self, mob)
                calls += 1
                mob.data.hurt_by = hurt_by[1]
                mob.data.blows = #hurt_by
                if calls == 1 then
                    assert(not pcall(function() mob:attack("pig") end), "a kind is no target")
                    mob:attack(5000) -- nobody
                elseif calls == 2 then
                    mob:attack(mob.id) -- itself
                elseif calls == 3 then
                    mob:attack({ id = 96, kind = "minecraft:pig" })
                else
                    mob:attack(5000) -- a player, once one with this id is in sight
                end
                return false
            end,
        })}})
        "#,
    )
    .unwrap();
    finality_lua::register_packages(vec![ScriptPackage {
        mod_id: "striker".into(),
        path: dir.path().to_owned(),
    }]);
    mod_platform::testing::with_mods(vec![finality_lua::mod_entry()].into(), || {
        crate::game::api_values::install_parts(&[finality_lua::mod_entry()]).unwrap();
        with_game(|game| {
            game.options.dedicated = Some(Vec::new());
            let mut chunk = crate::chunk::Chunk::empty(0, 0);
            chunk.lit = true;
            game.world.chunks.insert((0, 0), std::sync::Arc::new(chunk));
            for (id, kind, x) in [(95, "minecraft:zombie", 3.5), (96, "minecraft:pig", 4.5)] {
                let kind = game.res.mob_types().get(kind).unwrap().clone();
                let mut mob = Mob::new(id, kind, Vec3::new(x, 65.0, 3.5), 0.0);
                mob.on_ground = true;
                mob.ai.goals.clear();
                mob.ai.targets.clear();
                game.mobs.push(mob);
            }
            mobs::part_goals::attach(&mut game.mobs[0]);
            let health = |game: &super::super::Game<'_>, id| {
                game.mobs.iter().find(|m| m.id == id).unwrap().health
            };
            let (zombie, pig) = (health(game, 95), health(game, 96));
            // A selector asks for new goals every other tick.
            for tick in 1..=10 {
                game.world.game_time += 1;
                game.tick_mobs().unwrap();
                if tick <= 4 {
                    assert_eq!(health(game, 96), pig, "nothing it may strike yet");
                }
            }
            assert_eq!(health(game, 95), zombie);
            assert_eq!(health(game, 96), pig - 3.0, "one blow of a zombie");
            let player = tests::view_player([4.5, 65.0, 3.5]);
            let events = tests::tick_goals_as(game, 0, Some(player), Some(([1, 2, 3, 4], 5000)));
            assert!(
                events.iter().any(|event| format!("{event:?}").contains("AttackPlayer(3.0")),
                "{events:?}"
            );
            let rt = finality_lua::runtime().unwrap();
            let rt = rt.lock().unwrap();
            let json = rt.entity_state(95).json;
            assert!(json.contains("\"hurt_by\":95") && json.contains("\"blows\":1"), "{json}");
        });
    });
}
