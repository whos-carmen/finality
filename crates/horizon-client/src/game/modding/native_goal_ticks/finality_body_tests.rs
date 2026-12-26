use super::*;
use crate::game::native_entity_refs::tests::with_game;
use finality_lua::ScriptPackage;
use horizon_client::mobs::living::wrap;
use horizon_core::nbt::Tag;
use mod_api::Holder;
use std::sync::Arc;

const COW: u32 = 71;

const SCRIPT: &str = r#"
    local kit = require("@modkit")
    kit.mod("body"):entity("minecraft:cow"):goals({{1, kit.Goal({
        name = "body", flags = {"look"},
        can_use = function(self, mob)
            assert(not pcall(mob.turn_body, mob, 0 / 0) and not pcall(mob.turn_body, mob, 0, 0))
            return true
        end,
        tick = function(self, mob)
            self.ticks = (self.ticks or 0) + 1
            local p = mob.position
            mob:look_at(p.x + 8, p.y + 1.2, p.z) -- 90 degrees to its left: more than a neck turns
            if self.ticks <= 20 then
                mob:hold_body()
            elseif self.ticks <= 30 then
                mob:turn_body(-90, 6)
            end
        end,
    })}})
"#;

/// `mob:hold_body` and `mob:turn_body` in the game's own mob pass, and what clients are told: where the body is while a
/// goal asks for it, and nothing before and after.
#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_goals_hold_and_turn_a_body() {
    if crate::game::native_entity_refs::tests::run_fresh_cases(
        "game::native_goal_ticks::finality_body_tests::finality_goals_hold_and_turn_a_body",
        "FINALITY_BODY_TEST",
        &["body"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(dir.path().join("scripts/init.luau"), SCRIPT).unwrap();
    finality_lua::register_packages(vec![ScriptPackage {
        mod_id: "body".into(),
        path: dir.path().to_owned(),
    }]);
    mod_platform::testing::with_mods(vec![finality_lua::mod_entry()].into(), || {
        crate::game::api_values::install_parts(&[finality_lua::mod_entry()]).unwrap();
        with_game(|game| {
            game.options.dedicated = Some(Vec::new());
            let mut chunk = crate::chunk::Chunk::empty(0, 0);
            chunk.lit = true;
            game.world.chunks.insert((0, 0), Arc::new(chunk));
            let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
            let mut cow = Mob::new(COW, kind, Vec3::new(3.5, 80.0, 3.5), 0.0);
            cow.no_gravity = true;
            cow.ai.goals.clear();
            cow.ai.targets.clear();
            game.mobs.push(cow);
            mobs::part_goals::attach(&mut game.mobs[0]);
            let _world = mod_api::__private::PhaseOwner::scope(mod_api::__private::ModPhase::World);
            // Head and body of the cow after a tick, and the body clients are sent.
            let tick = |game: &mut super::super::Game<'_>| {
                game.world.game_time += 1;
                game.tick_creature_entities().unwrap();
                let host: &mut dyn mod_api::ServerHost = game;
                let level = host.levels().list_levels()[0];
                game.native_level_tick_post(level);
                let host: &mut dyn mod_api::ServerHost = game;
                let store = host.attachments();
                let sent = store.saved(Holder::Entity(COW), "finality_lua", "body").unwrap();
                let decoded = store.decoded(Holder::Entity(COW), "finality_lua", "body").unwrap();
                let sent = match (decoded, sent.as_ref().and_then(|saved| saved.get(&"yaw".into()))) {
                    (Some(yaw), _) => yaw.downcast_ref::<f32>().copied(),
                    (None, Some(Tag::Float(bits))) => Some(f32::from_bits(*bits)),
                    _ => None,
                };
                (game.mobs[0].head_yaw, game.mobs[0].body_yaw, sent)
            };
            // Asked for in 20 of the goal's ticks, which are every other one of the game's.
            let mut held = 0;
            for _ in 0..36 {
                let (head, body, sent) = tick(game);
                if sent.is_some() {
                    held += 1;
                    assert_eq!((body, sent), (0.0, Some(0.0)));
                    assert!(head.abs() <= 75.0, "the head left its neck: {head}");
                }
            }
            assert!(held >= 33, "held for {held} ticks");
            // Then it turns there, 6 degrees a tick, and stays: that is where the head looks.
            let mut last = 0.0;
            for _ in 0..24 {
                let (_, body, sent) = tick(game);
                assert!(body <= last && last - body <= 6.001, "{last} to {body}");
                assert_eq!(sent, Some(body));
                last = body;
            }
            assert!(wrap(last + 90.0).abs() < 0.01, "turned to {last}");
            for _ in 0..8 {
                tick(game);
            }
            let (_, body, sent) = tick(game);
            assert_eq!(sent, None, "nothing asks for it any more");
            assert!(wrap(body + 90.0).abs() < 1.0);
        });
    });
}
