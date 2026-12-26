use super::*;
use crate::game::native_entity_refs::tests::with_game;
use finality_lua::{LuauRuntime, ScriptPackage, goals::LuauGoal, world_api::collect_all_entities};
use mod_api::{Goal, GoalContext, GoalFlags};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_rotation_pose_reaches_luau_goal() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
local kit = require("@modkit")
kit.mod("pose_probe"):entity("minecraft:cow"):goals({{1, kit.Goal({
    name = "pose", flags = {"look"},
    can_use = function(self, mob)
        return mob.head_yaw == 170 and mob.head_pitch == -20 and mob.body_yaw == -175
    end,
})}})
"#,
    )
    .unwrap();
    with_game(|game| {
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut cow = Mob::new(9876, kind, Vec3::new(0.5, 65.0, 0.5), 0.0);
        cow.head_yaw = 170.0;
        cow.head_pitch = -20.0;
        cow.body_yaw = -175.0;
        let rt = Arc::new(Mutex::new(
            LuauRuntime::new(vec![ScriptPackage {
                mod_id: "pose_probe".into(),
                path: dir.path().to_owned(),
            }])
            .unwrap(),
        ));
        let mut goal = LuauGoal::new(
            rt,
            "pose_probe".into(),
            "minecraft:cow".into(),
            "pose".into(),
            GoalFlags::LOOK,
        );
        let mut world = game.mob_world_base(&[]);
        world.goal_host = Some(game);
        let mut backend = GoalCx {
            blows: None,
            m: &mut cow,
            w: &world,
            host: game,
        };
        assert!(goal.can_use(&mut GoalContext::new(&mut backend)));
    });
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_perception_load() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
local kit = require("@modkit")
kit.mod("probe"):entity("minecraft:cow"):goals({{1, kit.Goal({
    name="sense", flags={"look"},
    can_use=function(self, mob)
        local case = math.floor(horizon.ticks()/100)
        if case == 1 or case == 4 or case == 5 then
            local p = mob.eye_position
            assert(mob:can_see(p + vector.create(0,0,3)))
            assert(not mob:can_see(p + vector.create(0,0,24)))
            assert(not mob:can_see(p - vector.create(0,0,3)))
        end
        if case >= 2 then
            local sounds = mob:heard()
            if case == 2 then return #sounds == 0 end
            if case == 3 or case == 5 then return #sounds == 16 and sounds[1].muffled end
            return #sounds == 1 and sounds[1].muffled
        end
        return true
    end,
})}})
"#,
    )
    .unwrap();
    with_game(|game| {
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        for x in 0..2 {
            for z in 0..3 {
                game.world
                    .chunks
                    .insert((x, z), Arc::new(horizon_client::chunk::Chunk::empty(x, z)));
            }
        }
        for x in 0..32 {
            for y in 64..69 {
                game.world.set(x, y, 23, stone).unwrap();
            }
        }
        let level = game.level(game.dim.id()).unwrap();
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut added = 0;
        for count in [100, 250, 500] {
            for i in added..count {
                let p = Vec3::new((i % 25) as f64 + 0.5, 65., (i / 25) as f64 + 0.5);
                game.mobs.push(Mob::new(9000 + i, kind.clone(), p, 0.));
            }
            added = count;
            game.reset_entity_residency();
            for (case, label) in ["idle", "vision", "far512", "burst16", "mixed1", "mixed16"]
                .iter()
                .enumerate()
            {
                let rt = Arc::new(Mutex::new(
                    LuauRuntime::new(vec![ScriptPackage {
                        mod_id: "probe".into(),
                        path: dir.path().to_owned(),
                    }])
                    .unwrap(),
                ));
                let mut goals: Vec<_> = (0..count)
                    .map(|_| {
                        LuauGoal::new(
                            rt.clone(),
                            "probe".into(),
                            "minecraft:cow".into(),
                            "sense".into(),
                            GoalFlags::LOOK,
                        )
                    })
                    .collect();
                let mut times = vec![];
                let mut prep = vec![];
                for tick in 0..24 {
                    let start = Instant::now();
                    let peers = collect_all_entities(game, level);
                    {
                        let runtime = rt.lock().unwrap();
                        runtime.tick_scheduler(Some(case as u64 * 100 + tick));
                        if tick % 10 == 0 {
                            let n = match case {
                                2 => 512,
                                3 | 5 => 16,
                                4 => 1,
                                _ => 0,
                            };
                            for j in 0..n {
                                let x = if case == 2 { 200. } else { 4.5 + j as f64 };
                                runtime.observe_game_event(
                                    level,
                                    "minecraft:explode",
                                    [x, 65., 28.5],
                                    None,
                                );
                            }
                        }
                        runtime.publish_population(vec![(level, vec![], peers)]);
                    }
                    let publish = start.elapsed();
                    let mut mobs = std::mem::take(&mut game.mobs);
                    let mut world = game.mob_world_base(&[]);
                    world.goal_host = Some(game);
                    let start = Instant::now();
                    let mut calls = 0;
                    for (cow, goal) in mobs
                        .iter_mut()
                        .filter(|m| (9000..9000 + count).contains(&m.id))
                        .zip(&mut goals)
                    {
                        let mut backend = GoalCx {
                            blows: None,
                            m: cow,
                            w: &world,
                            host: game,
                        };
                        assert!(
                            goal.can_use(&mut GoalContext::new(&mut backend)),
                            "{label} tick {tick}, cow {}",
                            cow.id
                        );
                        calls += 1;
                    }
                    assert_eq!(calls, count);
                    if tick >= 3 {
                        times.push(start.elapsed());
                        prep.push(publish);
                    }
                    game.mobs = mobs;
                }
                times.sort();
                prep.sort();
                println!(
                    "SENSE,{label},{count},{:.4},{:.4},{:.4}",
                    times[10].as_secs_f64() * 1000.,
                    times[19].as_secs_f64() * 1000.,
                    prep[10].as_secs_f64() * 1000.
                );
            }
        }
    });
}

#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_social_populated_goals() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
local kit = require("@modkit")
local cow = kit.mod("herd_probe"):entity("minecraft:cow")
cow:goals({{1, kit.Goal({
    name="social", flags={"move"},
    can_use=function(self, mob)
        local tick = horizon.ticks()
        assert(mob.dimension == "minecraft:overworld")
        if tick == 0 then
            mob:set_group("herd", "north")
            mob:set_group("family", tostring(math.floor(mob.id / 10)))
            self.id = mob:social_id()
            if mob.id == 9000 then
                assert(mob:emit_signal("alarm", {group="family", radius=32, duration=2}))
            end
            return #mob:signals() == 0
        end
        assert(self.id == mob:social_id())
        local family = mob:group_neighbors("family", 32)
        assert(family.count == 9 and family.center and family.spread > 0)
        assert(family.members[1].social_id ~= self.id and family.members[1].velocity)
        local alarms = mob:signals("alarm")
        local hears = tick <= 2 and mob.id > 9000 and mob.id < 9010
        assert(#alarms == (hears and 1 or 0))
        if tick == 1 then
            assert(mob:group_neighbors("herd", 32).count == 99)
            assert(mob:nearest("minecraft:cow", 3).social_id)
        end
        return true
    end,
})}})
"#,
    )
    .unwrap();
    let rt = Arc::new(Mutex::new(
        LuauRuntime::new(vec![ScriptPackage {
            mod_id: "herd_probe".into(),
            path: dir.path().to_owned(),
        }])
        .unwrap(),
    ));
    with_game(|game| {
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut goals = Vec::new();
        for i in 0..100 {
            let p = Vec3::new(2.0 * f64::from(i % 10), 65., 2.0 * f64::from(i / 10));
            game.mobs.push(Mob::new(9000 + i, kind.clone(), p, 0.0));
            goals.push(LuauGoal::new(
                rt.clone(),
                "herd_probe".into(),
                "minecraft:cow".into(),
                "social".into(),
                GoalFlags::MOVE,
            ));
        }
        game.reset_entity_residency();
        let level = game.level(game.dim.id()).unwrap();
        let mut timings = Vec::new();
        for tick in 0..46 {
            let peers = collect_all_entities(game, level);
            assert_eq!(
                peers
                    .iter()
                    .filter(|p| (9000..9100).contains(&p.id))
                    .count(),
                100
            );
            {
                let runtime = rt.lock().unwrap();
                runtime.publish_population(vec![(level, vec![], peers)]);
                runtime.tick_scheduler(Some(tick));
            }
            let mut mobs = std::mem::take(&mut game.mobs);
            let mut world = game.mob_world_base(&[]);
            world.goal_host = Some(game);
            let start = Instant::now();
            for (cow, goal) in mobs
                .iter_mut()
                .filter(|m| (9000..9100).contains(&m.id))
                .zip(&mut goals)
            {
                let mut backend = GoalCx {
                    blows: None,
                    m: cow,
                    w: &world,
                    host: game,
                };
                assert!(
                    goal.can_use(&mut GoalContext::new(&mut backend)),
                    "tick {tick}, cow {}",
                    cow.id
                );
            }
            if tick >= 5 {
                timings.push(start.elapsed());
            }
            // The real level settles mob.data before publishing the next snapshot.
            let runtime = rt.lock().unwrap();
            for id in 9000..9100 {
                runtime.entity_state(id);
            }
            game.mobs = mobs;
        }
        timings.sort();
        println!(
            "100 Luau goals with nine family members each, median {:?}, p95 {:?}",
            timings[20], timings[38]
        );
    });
}

/// Live price of line-of-sight checks a mod makes itself, with the real block
/// lookup behind every voxel. Each of 100 cows checks up to 24 neighbours per
/// callback; tick 1 also proves the per-callback ray budget raises an error.
#[test]
#[ignore = "requires prepared vanilla data"]
fn finality_los_populated_goals() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("scripts")).unwrap();
    std::fs::write(
        dir.path().join("scripts/init.luau"),
        r#"
local kit = require("@modkit")
kit.mod("los_probe"):entity("minecraft:cow"):goals({{1, kit.Goal({
    name="los", flags={"move"},
    can_use=function(self, mob)
        if horizon.ticks() == 1 then
            local eye = mob.eye_position
            local ok, err = 0, nil
            for _ = 1, 40 do
                local good, e = pcall(function()
                    return mob:has_line_of_sight(eye + vector.create(0, 0, 2))
                end)
                if not good then err = e break end
                ok += 1
            end
            assert(ok == 32 and err and string.find(tostring(err), "budget", 1, true), tostring(err))
            return true
        end
        local checked = 0
        for _, peer in ipairs(mob:nearby(12)) do
            if checked == 24 then break end
            mob:has_line_of_sight(peer.position)
            checked += 1
        end
        return true
    end,
})}})
"#,
    )
    .unwrap();
    let rt = Arc::new(Mutex::new(
        LuauRuntime::new(vec![ScriptPackage {
            mod_id: "los_probe".into(),
            path: dir.path().to_owned(),
        }])
        .unwrap(),
    ));
    with_game(|game| {
        let kind = game.res.mob_types().get("minecraft:cow").unwrap().clone();
        let mut goals = Vec::new();
        for i in 0..100 {
            let p = Vec3::new(2.0 * f64::from(i % 10), 65., 2.0 * f64::from(i / 10));
            game.mobs.push(Mob::new(9000 + i, kind.clone(), p, 0.0));
            goals.push(LuauGoal::new(
                rt.clone(),
                "los_probe".into(),
                "minecraft:cow".into(),
                "los".into(),
                GoalFlags::MOVE,
            ));
        }
        game.reset_entity_residency();
        let level = game.level(game.dim.id()).unwrap();
        let mut timings = Vec::new();
        for tick in 0..46 {
            let peers = collect_all_entities(game, level);
            {
                let runtime = rt.lock().unwrap();
                runtime.publish_population(vec![(level, vec![], peers)]);
                runtime.tick_scheduler(Some(tick));
            }
            let mut mobs = std::mem::take(&mut game.mobs);
            let mut world = game.mob_world_base(&[]);
            world.goal_host = Some(game);
            let start = Instant::now();
            for (cow, goal) in mobs
                .iter_mut()
                .filter(|m| (9000..9100).contains(&m.id))
                .zip(&mut goals)
            {
                let mut backend = GoalCx {
                    blows: None,
                    m: cow,
                    w: &world,
                    host: game,
                };
                assert!(
                    goal.can_use(&mut GoalContext::new(&mut backend)),
                    "tick {tick}, cow {}: {:?}",
                    cow.id,
                    rt.lock().unwrap().bridge().lock().unwrap().last_error
                );
            }
            if tick >= 5 {
                timings.push(start.elapsed());
            }
            game.mobs = mobs;
        }
        timings.sort();
        println!(
            "100 Luau goals with 24 line-of-sight rays each, median {:?}, p95 {:?}",
            timings[20], timings[38]
        );
    });
}
