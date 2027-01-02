//! Headless batch runner: scenario + build TOMLs, seeded runs, JSON output.
//!
//! The runner is plumbing only. It loads content, spawns a scenario's actors,
//! drives the energy clock with each actor's own policy script, and reports the
//! phase-1 metrics. Every rule that decides what an actor *does* lives in a
//! Luau policy script (`sim/policies/`), and every combat number lives in the
//! rules script and the content tuning — nothing here computes a formula.
//!
//! Determinism: a fresh broker + sim is built per run, seeded from the run's
//! own named stream derived from the master seed, and all metrics are integers.
//! The output of a run is therefore a pure function of (seed, scenario, build,
//! content).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use hecs::Entity;
use serde::Deserialize;
use tessera_core::ecs::EntityBroker;
use tessera_core::events::{Health, PART_HEALTH, PART_POSITION, Position};
use tessera_core::rng::SimRng;
use tessera_core::tiles::TileRegistry;
use tessera_core::vfs::{DirVfs, Vfs};
use tessera_core::world::World;
use tessera_core::zone::{WorldMap, load_zones};

use crate::Sim;
use crate::mods::{Overlay, apply_mod_patches, discover_sources};
use crate::scripting::ScriptBridge;

/// The prototype's stalemate cap: 120 game turns = 12 000 game-time units.
pub const MAX_TURNS: i64 = 120;
/// How many consecutive player turns may leave the clock unchanged before the
/// batch reports a refused-action loop instead of spinning silently.
pub const NO_PROGRESS_TURNS: u32 = 8;
/// Game-time units per turn (the scheduler clock's units).
pub const TURN_UNITS: i64 = 100;

/// Content loaded once and reused by every run in a batch: the composed
/// filesystem overlay, its blueprint world, the script sources, and the zones.
pub struct SimPack {
    data: PathBuf,
    registry: tessera_mods::ModRegistry,
    world: Arc<World>,
    /// Script sources in deterministic load order (`path`, `source`).
    scripts: Vec<(String, String)>,
    zones: WorldMap,
}

impl SimPack {
    /// Load base data + mods from `data` / `mods` (the same overlay the demo
    /// binary builds, minus the render-only atlas).
    pub fn load(data: &Path, mods: &Path) -> anyhow::Result<SimPack> {
        let base = DirVfs::new(data);
        let sources = if mods.is_dir() {
            discover_sources(mods)?
        } else {
            Vec::new()
        };
        let registry = match tessera_mods::ModRegistry::build(sources) {
            Ok(reg) => reg,
            Err(errors) => {
                let joined = errors.iter().map(|e| e.to_string()).collect::<Vec<_>>();
                anyhow::bail!("mod loading errors: {}", joined.join("; "));
            }
        };
        let overlay = Overlay::new(Box::new(base), &registry);
        let tiles = TileRegistry::load(&overlay)?;
        let broker = Arc::new(RwLock::new(EntityBroker::new()));
        let bridge = ScriptBridge::new(broker.clone());
        let world = build_world(&overlay, &bridge)?;
        apply_mod_patches(&world, &registry)
            .map_err(|e| anyhow::anyhow!("applying mod patches: {e}"))?;
        let zones = load_zones(&overlay, &tiles)?;
        let mut scripts = Vec::new();
        for path in overlay.list("scripts").unwrap_or_default() {
            if path.ends_with(".luau") {
                let source = overlay.read_to_string(&path)?;
                scripts.push((path, source));
            }
        }
        drop(overlay);
        Ok(SimPack {
            data: data.to_path_buf(),
            registry,
            world: Arc::new(world),
            scripts,
            zones,
        })
    }

    /// The loaded zones, by id.
    pub fn zones(&self) -> &WorldMap {
        &self.zones
    }

    /// The blueprint world (content inspection for tests and reporting).
    pub fn world(&self) -> Arc<World> {
        self.world.clone()
    }

    /// Read any composed content file (scenario, build, policy).
    pub fn read_text(&self, path: &str) -> anyhow::Result<String> {
        let base = DirVfs::new(&self.data);
        let overlay = Overlay::new(Box::new(base), &self.registry);
        Ok(overlay.read_to_string(path)?)
    }

    /// Parse a scenario file out of the composed content tree.
    pub fn scenario(&self, path: &str) -> anyhow::Result<Scenario> {
        let text = self.read_text(path)?;
        Ok(ScenarioSpec::from_toml(&text)?.resolve())
    }

    /// Parse a build file out of the composed content tree.
    pub fn build(&self, path: &str) -> anyhow::Result<BuildSpec> {
        let text = self.read_text(path)?;
        BuildSpec::from_toml(&text)
    }
}

fn build_world(vfs: &dyn Vfs, bridge: &ScriptBridge) -> anyhow::Result<World> {
    use tessera_core::world::RenderTile;
    let mut world = World::new();
    world.register_component::<RenderTile>("Render")?;
    world.register_part::<Position>(PART_POSITION)?;
    world.register_part::<tessera_core::turns::ActorEnergy>(tessera_core::turns::PART_ENERGY)?;
    world.register_part::<Health>(PART_HEALTH)?;
    for path in vfs.list("scripts").unwrap_or_default() {
        if !path.ends_with(".luau") {
            continue;
        }
        let source = vfs.read_to_string(&path)?;
        bridge.load(&path, &path, &source)?;
    }
    bridge.sync_schemas(&mut world)?;
    world.load(vfs)?;
    Ok(world)
}

/// The scenario file's shape.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioSpec {
    pub scenario: ScenarioHead,
    #[serde(default)]
    pub enemies: Vec<EnemyGroup>,
    #[serde(default)]
    pub band: BTreeMap<String, Vec<i64>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioHead {
    pub id: String,
    pub map: String,
    #[serde(default = "default_turn_cap")]
    pub turn_cap: i64,
    pub player_spawn: [i32; 2],
    #[serde(default)]
    pub start_alertness: Option<String>,
}

fn default_turn_cap() -> i64 {
    MAX_TURNS * TURN_UNITS
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnemyGroup {
    pub blueprint: String,
    pub spawn_cells: Vec<[i32; 2]>,
}

/// A resolved scenario: the file's head plus its band table.
#[derive(Debug, Clone)]
pub struct Scenario {
    pub id: String,
    pub map: String,
    pub turn_cap: i64,
    pub player_spawn: (i32, i32),
    pub enemies: Vec<EnemyGroup>,
    pub band: BTreeMap<String, Vec<i64>>,
}

impl ScenarioSpec {
    pub fn from_toml(text: &str) -> anyhow::Result<ScenarioSpec> {
        Ok(toml::from_str(text)?)
    }

    pub fn resolve(self) -> Scenario {
        Scenario {
            id: self.scenario.id,
            map: self.scenario.map,
            turn_cap: self.scenario.turn_cap,
            player_spawn: (self.scenario.player_spawn[0], self.scenario.player_spawn[1]),
            enemies: self.enemies,
            band: self.band,
        }
    }
}

/// The build file's shape.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildSpec {
    pub build: BuildHead,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildHead {
    pub id: String,
    pub blueprint: String,
    /// VFS path of the policy script this build runs (e.g.
    /// `sim/policies/knight_expert.luau`).
    pub policy: String,
    /// Optional progression preset: the character's build state established
    /// before turn 0. When present, the run is a pure function of the preset
    /// too, and the report echoes it beside the seed.
    #[serde(default)]
    pub progression: Option<BuildProgression>,
}

fn default_build_level() -> i64 {
    1
}

/// The progression preset in a build file: the race, the level reached through
/// the native experience path, the final learned ranks, and the purchase
/// decisions that fund those ranks. All integer data, applied through the same
/// creation and rank-commit seams the console uses, so a preset is
/// reproducible and RNG-free.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildProgression {
    /// A `Race_*` blueprint id (the same presets character creation resolves).
    pub race: String,
    /// The character level established through the experience threshold path.
    #[serde(default = "default_build_level")]
    pub level: i64,
    /// The teacher the recorded purchases buy from. Absent means the master
    /// blade stub the campaign's martial builds use; a class whose ladder the
    /// blade master does not teach names its own teacher here.
    #[serde(default)]
    pub teacher: Option<String>,
    /// The final learned rank per `Skill_*` id, checked after the purchases.
    #[serde(default)]
    pub ranks: BTreeMap<String, i64>,
    /// The purchase decisions, as `[skill, rank]` pairs advanced one rung at a
    /// time through the teacher stub. Their sum funds the final rank map.
    #[serde(default)]
    pub spent: Vec<(String, i64)>,
    /// The attribute choice a Human character requires at creation (ignored for
    /// races that take no choice).
    #[serde(default)]
    pub attribute: Option<String>,
}

impl BuildSpec {
    pub fn from_toml(text: &str) -> anyhow::Result<BuildSpec> {
        Ok(toml::from_str(text)?)
    }
}

/// One run's metric row (the phase-1 subset). Integer-only by construction:
/// no float ever enters an outcome, so the JSON is byte-stable across
/// platforms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunResult {
    pub run: u32,
    pub win: bool,
    pub turns: i64,
    pub hp_left_pct: i64,
    pub damage_dealt: i64,
    pub damage_taken: i64,
    pub kills: i64,
    pub stalemate: bool,
    /// Non-player scheduled turns resolved in this run.
    pub enemy_turns: i64,
    /// Of those, the turns a stagger skip consumed (the no-stun-lock metric).
    pub enemy_skips: i64,
    /// `enemy_skips * 100 / enemy_turns` (integer; 0 when no enemy acted).
    pub stagger_lock_pct: i64,
    /// HP the heal applicator actually restored in this run (the clamped
    /// amount, so overheal is not counted).
    pub heal_applied: i64,
    /// Damage an absorb pool consumed instead of HP in this run.
    pub ward_absorbed: i64,
    /// Holy-typed damage dealt in this run (smites and consecrated blows).
    pub holy_damage: i64,
    /// Resolved enemy attacks, the subset aimed at the player, distinct
    /// enemies that landed one on the player, and the turn of the first attack
    /// on the player (`-1` when no enemy attacked the player).
    pub enemy_attacks: i64,
    pub enemy_attacks_on_player: i64,
    pub enemy_attackers: i64,
    pub first_enemy_attack_turn: i64,
    /// Successful casts of each Cleric combat ability in this run.
    pub mend_uses: i64,
    pub renewal_uses: i64,
    pub warding_light_uses: i64,
    pub smite_uses: i64,
    pub blinding_flash_uses: i64,
    pub consecrated_weapon_uses: i64,
}

impl RunResult {
    /// One JSON object (no JSON dependency: the payload is flat and
    /// integer/bool only, so a hand-written line cannot drift from the shape).
    pub fn to_json(&self) -> String {
        format!(
            "{{\"run\":{},\"win\":{},\"turns\":{},\"hp_left_pct\":{},\
             \"damage_dealt\":{},\"damage_taken\":{},\"kills\":{},\"stalemate\":{},\
             \"enemy_turns\":{},\"enemy_skips\":{},\"stagger_lock_pct\":{},\
             \"heal_applied\":{},\"ward_absorbed\":{},\"holy_damage\":{},\"enemy_attacks\":{},\"enemy_attacks_on_player\":{},\"enemy_attackers\":{},\"first_enemy_attack_turn\":{},\"mend_uses\":{},\"renewal_uses\":{},\"warding_light_uses\":{},\"smite_uses\":{},\"blinding_flash_uses\":{},\"consecrated_weapon_uses\":{}}}",
            self.run,
            self.win,
            self.turns,
            self.hp_left_pct,
            self.damage_dealt,
            self.damage_taken,
            self.kills,
            self.stalemate,
            self.enemy_turns,
            self.enemy_skips,
            self.stagger_lock_pct,
            self.heal_applied,
            self.ward_absorbed,
            self.holy_damage,
            self.enemy_attacks,
            self.enemy_attacks_on_player,
            self.enemy_attackers,
            self.first_enemy_attack_turn,
            self.mend_uses,
            self.renewal_uses,
            self.warding_light_uses,
            self.smite_uses,
            self.blinding_flash_uses,
            self.consecrated_weapon_uses
        )
    }
}

/// The run seed for `run`: the master seed forked along the run's own named
/// stream label, so a run is reproducible alone and adding runs never changes
/// an existing run's sequence.
pub fn run_seed(master: u64, scenario: &str, build: &str, run: u32) -> u64 {
    let mut stream =
        SimRng::from_seed(master).fork(label_hash(&format!("sim:{scenario}:{build}:{run}")));
    (u64::from(stream.next_u32()) << 32) | u64::from(stream.next_u32())
}

/// The same stable string hash the engine uses for named streams.
fn label_hash(label: &str) -> u64 {
    let mut acc: u64 = 0xcbf2_9ce4_8422_2325;
    for b in label.bytes() {
        acc ^= b as u64;
        acc = acc.wrapping_mul(0x0000_0100_0000_01b3);
    }
    acc
}

/// Play one run of `scenario` under `build` with the given seed.
pub fn run_one(
    pack: &SimPack,
    scenario: &Scenario,
    build: &BuildSpec,
    run: u32,
    seed: u64,
) -> anyhow::Result<RunResult> {
    let zone =
        pack.zones.get(&scenario.map).cloned().ok_or_else(|| {
            anyhow::anyhow!("scenario {}: unknown map {}", scenario.id, scenario.map)
        })?;
    // The build's policy script is selected explicitly (it is not part of the
    // auto-loaded `scripts/` tree, so two policies never both act in one run).
    let policy = pack.read_text(&build.build.policy).map_err(|e| {
        anyhow::anyhow!(
            "build {}: reading policy {}: {e}",
            build.build.id,
            build.build.policy
        )
    })?;

    let broker = Arc::new(RwLock::new(EntityBroker::new()));
    let bridge = ScriptBridge::new(broker.clone());
    // The world-state singleton is the policy anchor scripts read through
    // `engine.world_state()`; it exists before any spawn so its id is stable.
    let world_state = {
        let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
        b.spawn()
    };
    let world = pack.world.clone();
    bridge.set_world(world.clone());
    bridge.set_world_state_entity(world_state);
    for (path, source) in &pack.scripts {
        bridge
            .load(path, path, source)
            .map_err(|e| anyhow::anyhow!("loading script {path}: {e}"))?;
    }
    bridge
        .load(&build.build.policy, &build.build.policy, &policy)
        .map_err(|e| anyhow::anyhow!("loading policy {}: {e}", build.build.policy))?;

    let spawn = |blueprint: &str, at: (i32, i32)| -> anyhow::Result<Entity> {
        let mut b = broker.write().unwrap_or_else(|p| p.into_inner());
        let e = world
            .spawn_blueprint(blueprint, &mut b)
            .map_err(|e| anyhow::anyhow!("spawning {blueprint:?}: {e}"))?;
        b.insert_part(
            e,
            PART_POSITION,
            Box::new(Position::from_point(tessera_core::events::Point::new(
                at.0, at.1,
            ))) as Box<dyn tessera_core::ecs::Part>,
        )?;
        Ok(e)
    };
    let mut player = spawn(&build.build.blueprint, scenario.player_spawn)?;
    let mut enemies: Vec<Entity> = Vec::new();
    for group in &scenario.enemies {
        for cell in &group.spawn_cells {
            enemies.push(spawn(&group.blueprint, (cell[0], cell[1]))?);
        }
    }

    let mut sim = Sim::from_shared(
        broker.clone(),
        Some(bridge.clone()),
        zone.clone(),
        player,
        None,
    );
    sim.reseed(seed);
    // Establish the build state before turn 0. The preset goes through the same
    // creation and rank-commit seams the console uses, so the run stays a pure
    // function of (seed, scenario, build) with the build carrying progression.
    if let Some(preset) = &build.build.progression {
        player = apply_build_progression(&mut sim, &world, &build.build.blueprint, preset)
            .map_err(|e| anyhow::anyhow!("build {}: {e}", build.build.id))?;
    }
    for e in &enemies {
        sim.schedule_actor(*e).map_err(|e| anyhow::anyhow!("{e}"))?;
    }

    let (player_max, enemy_max) = {
        let b = broker.read().unwrap_or_else(|p| p.into_inner());
        let pm = hp_of(&b, player).unwrap_or(0);
        let em: i64 = enemies.iter().filter_map(|e| hp_of(&b, *e)).sum();
        (pm, em)
    };

    // Play until a scenario end condition or the stalemate cap. The cap is the
    // prototype's `max_turns`, which binds before the scenario's headroom cap.
    let cap_ticks = MAX_TURNS * TURN_UNITS;
    let mut stalemate = false;
    let mut win = false;
    let mut stalled = 0u32;
    loop {
        let b = broker.read().unwrap_or_else(|p| p.into_inner());
        let player_dead = hp_of(&b, player).map(|h| h <= 0).unwrap_or(true);
        // A raider that died leaves the map; "alive" is therefore "still in
        // the world with hp > 0", and a cleared room is the win condition.
        let alive = enemies
            .iter()
            .filter(|e| hp_of(&b, **e).map(|h| h > 0).unwrap_or(false))
            .count();
        drop(b);
        if alive == 0 {
            win = true;
            break;
        }
        if player_dead {
            break;
        }
        if sim.ticks() as i64 >= cap_ticks {
            stalemate = true;
            break;
        }
        // A turn that leaves the clock exactly where it was made no progress:
        // a policy that keeps queuing a refused action (an ability the actor
        // cannot legally use) would otherwise spin here forever. Fail loudly
        // instead of hanging the batch.
        let before = sim.ticks();
        sim.policy_turn()?;
        if sim.ticks() == before {
            stalled += 1;
            anyhow::ensure!(
                stalled <= NO_PROGRESS_TURNS,
                "{} run {}: {NO_PROGRESS_TURNS} consecutive player turns left the clock \
                 unchanged (the policy is queuing actions the sim refuses)",
                scenario.id,
                run + 1
            );
        } else {
            stalled = 0;
        }
    }

    let b = broker.read().unwrap_or_else(|p| p.into_inner());
    let hp_now = hp_of(&b, player).unwrap_or(0);
    let enemy_hp_now: i64 = enemies.iter().filter_map(|e| hp_of(&b, *e)).sum();
    let kills = enemies
        .iter()
        .filter(|e| hp_of(&b, **e).map(|h| h <= 0).unwrap_or(true))
        .count() as i64;
    let ticks = sim.ticks() as i64;
    let (enemy_turns, enemy_skips) = sim.enemy_turns_public();
    let enemy = sim.enemy_metrics_public();
    let kit = sim.kit_metrics_public();
    Ok(RunResult {
        run,
        win,
        turns: ticks / TURN_UNITS,
        hp_left_pct: if player_max > 0 {
            (hp_now.max(0) * 100) / player_max
        } else {
            0
        },
        damage_dealt: (enemy_max - enemy_hp_now).max(0),
        damage_taken: (player_max - hp_now).max(0),
        kills,
        stalemate,
        enemy_turns: enemy_turns as i64,
        enemy_skips: enemy_skips as i64,
        stagger_lock_pct: if enemy_turns > 0 {
            (enemy_skips as i64 * 100) / enemy_turns as i64
        } else {
            0
        },
        heal_applied: kit.heal_applied,
        ward_absorbed: kit.ward_absorbed,
        holy_damage: kit.holy_damage,
        enemy_attacks: enemy.attacks as i64,
        enemy_attacks_on_player: enemy.attacks_on_player as i64,
        enemy_attackers: enemy.attackers as i64,
        first_enemy_attack_turn: enemy
            .first_attack_tick
            .map(|t| (t / TURN_UNITS as u64) as i64)
            .unwrap_or(-1),
        mend_uses: kit.mend_uses,
        renewal_uses: kit.renewal_uses,
        warding_light_uses: kit.warding_light_uses,
        smite_uses: kit.smite_uses,
        blinding_flash_uses: kit.blinding_flash_uses,
        consecrated_weapon_uses: kit.consecrated_weapon_uses,
    })
}

/// The master-tier teacher stub the campaign builds buy from (the one teacher
/// the slice ships).
const BUILD_TEACHER: &str = "Teacher_MasterBlade";

fn rank_of(sim: &Sim, entity: Entity, skill: &str) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<tessera_core::abilities::Skills>(
            entity,
            &tessera_core::ecs::PartTypeId::new(tessera_core::abilities::PART_SKILLS),
        )
        .map(|s| s.rank(skill))
        .unwrap_or(0)
}

fn level_of(sim: &Sim, entity: Entity) -> i64 {
    let broker = sim.broker().read().unwrap_or_else(|p| p.into_inner());
    broker
        .typed_part::<tessera_core::stats::Level>(
            entity,
            &tessera_core::ecs::PartTypeId::new(tessera_core::stats::PART_LEVEL),
        )
        .map(|l| l.level)
        .unwrap_or(1)
}

/// Apply a build's progression preset to `sim` and return the resulting player.
/// Creation establishes the race, the rank-I kit and the starting budget; the
/// experience path reaches the preset level; the recorded purchases advance the
/// ranks through the native invariant seam. No RNG is consumed, so the run's
/// seeded streams are untouched by the preset.
pub fn apply_build_progression(
    sim: &mut Sim,
    world: &World,
    class_id: &str,
    preset: &BuildProgression,
) -> anyhow::Result<Entity> {
    let created = sim
        .create_character(world, class_id, &preset.race, preset.attribute.as_deref())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let entity = created.entity;

    let level = preset.level.max(1);
    let needed = sim.xp_to_reach_level(level);
    if needed > 0 {
        sim.award_xp(entity, needed, tessera_core::events::XpSource::Console)
            .map_err(|e| anyhow::anyhow!("experiencing to level {level}: {e}"))?;
    }
    let reached = level_of(sim, entity);
    anyhow::ensure!(
        reached == level,
        "preset level {level} but the experience path reached {reached}"
    );

    let teacher = preset.teacher.as_deref().unwrap_or(BUILD_TEACHER);
    for (skill, target) in &preset.spent {
        let target = *target;
        anyhow::ensure!(
            (0..=tessera_core::abilities::MAX_RANK).contains(&target),
            "purchase '{skill}' targets rank {target} outside the shared cap"
        );
        loop {
            let current = rank_of(sim, entity, skill);
            if current >= target {
                break;
            }
            let out = sim
                .train_rank(world, teacher, skill)
                .map_err(|e| anyhow::anyhow!("purchase '{skill}' to rank {target}: {e}"))?;
            anyhow::ensure!(
                out.rank == current + 1,
                "purchase '{skill}' advanced to rank {} (expected {})",
                out.rank,
                current + 1
            );
        }
    }

    for (skill, declared) in &preset.ranks {
        let actual = rank_of(sim, entity, skill);
        anyhow::ensure!(
            actual == *declared,
            "preset declares '{skill}' at rank {declared}, purchases reached {actual}"
        );
    }
    Ok(entity)
}

fn hp_of(broker: &EntityBroker, entity: Entity) -> Option<i64> {
    broker
        .typed_part::<Health>(entity, &PART_HEALTH.into())
        .map(|h| h.hp as i64)
}

/// Run `scenario` under `build` for `runs` runs at `master_seed`.
pub fn run_batch(
    pack: &SimPack,
    scenario: &Scenario,
    build: &BuildSpec,
    runs: u32,
    master_seed: u64,
) -> anyhow::Result<Vec<RunResult>> {
    let mut out = Vec::with_capacity(runs as usize);
    for run in 0..runs {
        let seed = run_seed(master_seed, &scenario.id, &build.build.id, run);
        out.push(run_one(pack, scenario, build, run, seed)?);
    }
    Ok(out)
}

/// The phase-1 report: one JSON line per run plus the summary line.
pub fn report_json(results: &[RunResult], summary: &SimSummary, policy: &str, seed: u64) -> String {
    let mut text = String::new();
    for r in results {
        text.push_str(&r.to_json());
        text.push('\n');
    }
    text.push_str(&summary.to_json());
    text.push_str(&format!(
        "\n{{\"policy\":\"{}\",\"seed\":{}}}",
        policy, seed
    ));
    text
}

/// The batch report with the build's identity and its progression decision
/// section echoed verbatim beside the seed, so a run records the build state it
/// is a pure function of, not just the seed. Identical inputs therefore produce
/// byte-identical reports including the recorded build decisions.
pub fn report_json_build(
    results: &[RunResult],
    summary: &SimSummary,
    build: &BuildSpec,
    seed: u64,
) -> String {
    let mut text = String::new();
    for r in results {
        text.push_str(&r.to_json());
        text.push('\n');
    }
    text.push_str(&summary.to_json());
    let progression = match &build.build.progression {
        Some(p) => progression_json(p),
        None => "null".to_string(),
    };
    text.push_str(&format!(
        "\n{{\"policy\":\"{}\",\"seed\":{},\"build\":{{\"id\":\"{}\",\"progression\":{}}}}}",
        build.build.policy, seed, build.build.id, progression
    ));
    text
}

/// One deterministic JSON object for a progression preset. The rank map is a
/// sorted map, so the text is stable across platforms and runs.
fn progression_json(p: &BuildProgression) -> String {
    let ranks: Vec<String> = p
        .ranks
        .iter()
        .map(|(k, v)| format!("\"{k}\":{v}"))
        .collect();
    let spent: Vec<String> = p
        .spent
        .iter()
        .map(|(k, v)| format!("[\"{k}\",{v}]"))
        .collect();
    let attribute = match &p.attribute {
        Some(a) => format!("\"{a}\""),
        None => "null".to_string(),
    };
    let teacher = match &p.teacher {
        Some(t) => format!("\"{t}\""),
        None => "null".to_string(),
    };
    format!(
        "{{\"race\":\"{}\",\"level\":{},\"teacher\":{},\"attribute\":{},\
         \"ranks\":{{{}}},\"spent\":[{}]}}",
        p.race,
        p.level,
        teacher,
        attribute,
        ranks.join(","),
        spent.join(",")
    )
}

/// Aggregate a batch: the summary appended after the per-run rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimSummary {
    pub runs: u32,
    pub wins: u32,
    pub win_rate_pct: i64,
    pub mean_turns: i64,
    pub median_turns: i64,
    pub mean_hp_left_pct: i64,
    /// Aggregate no-stun-lock metric over the batch (skips / enemy turns).
    pub stagger_lock_pct: i64,
    /// Batch totals for the ability-kit channels: healing applied, damage a
    /// ward pool absorbed, and holy damage dealt.
    pub heal_applied: i64,
    pub ward_absorbed: i64,
    pub holy_damage: i64,
    /// Arrival-pressure metrics: resolved enemy attacks (total and aimed at
    /// the player), distinct attackers on the player tallied across runs, and
    /// the mean turn of the first attack on the player over the runs where one
    /// occurred (`-1` when none did).
    pub enemy_attacks: i64,
    pub enemy_attacks_on_player: i64,
    pub enemy_attackers: i64,
    pub mean_first_enemy_attack_turn: i64,
    /// Batch totals for the explicit Cleric ability-use counters.
    pub mend_uses: i64,
    pub renewal_uses: i64,
    pub warding_light_uses: i64,
    pub smite_uses: i64,
    pub blinding_flash_uses: i64,
    pub consecrated_weapon_uses: i64,
}

impl SimSummary {
    pub fn from_runs(results: &[RunResult]) -> SimSummary {
        let runs = results.len() as u32;
        let wins = results.iter().filter(|r| r.win).count() as u32;
        let mut turns: Vec<i64> = results.iter().map(|r| r.turns).collect();
        turns.sort_unstable();
        let median_turns = if turns.is_empty() {
            0
        } else {
            turns[turns.len() / 2]
        };
        let mean_turns = if turns.is_empty() {
            0
        } else {
            turns.iter().sum::<i64>() / turns.len() as i64
        };
        let wins_with_hp: Vec<i64> = results
            .iter()
            .filter(|r| r.win)
            .map(|r| r.hp_left_pct)
            .collect();
        let mean_hp_left_pct = if wins_with_hp.is_empty() {
            0
        } else {
            wins_with_hp.iter().sum::<i64>() / wins_with_hp.len() as i64
        };
        let total_enemy_turns: i64 = results.iter().map(|r| r.enemy_turns).sum();
        let total_skips: i64 = results.iter().map(|r| r.enemy_skips).sum();
        let first_turns: Vec<i64> = results
            .iter()
            .map(|r| r.first_enemy_attack_turn)
            .filter(|t| *t >= 0)
            .collect();
        let mean_first_enemy_attack_turn = if first_turns.is_empty() {
            -1
        } else {
            first_turns.iter().sum::<i64>() / first_turns.len() as i64
        };
        SimSummary {
            runs,
            wins,
            win_rate_pct: if runs == 0 {
                0
            } else {
                (wins as i64 * 100) / runs as i64
            },
            mean_turns,
            median_turns,
            mean_hp_left_pct,
            stagger_lock_pct: if total_enemy_turns > 0 {
                (total_skips * 100) / total_enemy_turns
            } else {
                0
            },
            heal_applied: results.iter().map(|r| r.heal_applied).sum(),
            ward_absorbed: results.iter().map(|r| r.ward_absorbed).sum(),
            holy_damage: results.iter().map(|r| r.holy_damage).sum(),
            enemy_attacks: results.iter().map(|r| r.enemy_attacks).sum(),
            enemy_attacks_on_player: results.iter().map(|r| r.enemy_attacks_on_player).sum(),
            enemy_attackers: results.iter().map(|r| r.enemy_attackers).sum(),
            mean_first_enemy_attack_turn,
            mend_uses: results.iter().map(|r| r.mend_uses).sum(),
            renewal_uses: results.iter().map(|r| r.renewal_uses).sum(),
            warding_light_uses: results.iter().map(|r| r.warding_light_uses).sum(),
            smite_uses: results.iter().map(|r| r.smite_uses).sum(),
            blinding_flash_uses: results.iter().map(|r| r.blinding_flash_uses).sum(),
            consecrated_weapon_uses: results.iter().map(|r| r.consecrated_weapon_uses).sum(),
        }
    }

    pub fn to_json(&self) -> String {
        format!(
            "{{\"summary\":true,\"runs\":{},\"wins\":{},\"win_rate\":{},\
             \"mean_turns\":{},\"median_turns\":{},\"mean_hp_left_pct\":{},\
             \"stagger_lock_pct\":{},\"heal_applied\":{},\"ward_absorbed\":{},\
             \"holy_damage\":{},\"enemy_attacks\":{},\"enemy_attacks_on_player\":{},\"enemy_attackers\":{},\"mean_first_enemy_attack_turn\":{},\"mend_uses\":{},\"renewal_uses\":{},\"warding_light_uses\":{},\"smite_uses\":{},\"blinding_flash_uses\":{},\"consecrated_weapon_uses\":{}}}",
            self.runs,
            self.wins,
            self.win_rate_pct,
            self.mean_turns,
            self.median_turns,
            self.mean_hp_left_pct,
            self.stagger_lock_pct,
            self.heal_applied,
            self.ward_absorbed,
            self.holy_damage,
            self.enemy_attacks,
            self.enemy_attacks_on_player,
            self.enemy_attackers,
            self.mean_first_enemy_attack_turn,
            self.mend_uses,
            self.renewal_uses,
            self.warding_light_uses,
            self.smite_uses,
            self.blinding_flash_uses,
            self.consecrated_weapon_uses
        )
    }
}
