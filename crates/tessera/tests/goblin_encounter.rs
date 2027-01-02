//! Goblin encounter balance evidence: stat/formula provenance, the stale
//! fixture key, and the measured arrival-pressure probe.
//!
//! The engine raider (GoblinRaider) is calibrated from the class prototype:
//! the shared hp formula at L2/T9 is 34, and the pre-tuning accuracy 8 (A13)
//! and 2-5 slash matched the prototype's enemy row. `Tuning_Combat.goblin_hp`
//! is a separate script-visible fixture key for the demo Goblin (20); it is
//! NOT the spawned raider HP. After the occupancy-aware path fix restored
//! simultaneous open-pack pressure, the raider's agility and carried slash
//! were raised only as far as needed to land the approved bands.
//!
//! Reproduce the table (seed 12345, 100 runs, both classes, all three
//! scenarios):
//!
//! ```text
//! cargo run -p tessera --example balance_table --quiet
//! ```

use std::path::PathBuf;

use tessera::sim_run::{self, RunResult, SimSummary};
use tessera::{BuildSpec, SimPack};
use tessera_core::combat::Weapon;
use tessera_core::events::Health;
use tessera_core::kinds::TuningValue;
use tessera_core::stats::{AttributeName, Attributes, Level};

const DOORWAY_3: &str = "sim/scenarios/doorway_3_goblins.toml";
const OPEN_3: &str = "sim/scenarios/open_3_goblins.toml";
const KNIGHT: &str = "sim/builds/knight_human_lv3.toml";
const CLERIC: &str = "sim/builds/cleric_human_lv3.toml";
const SEED: u64 = 12345;
const RUNS: u32 = 100;

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data")
}

fn pack() -> SimPack {
    SimPack::load(&data_dir().join("base"), &data_dir().join("mods"))
        .expect("loading the shipped data pack + campaign mod")
}

fn build(pack: &SimPack, id: &str) -> BuildSpec {
    pack.build(id).expect("loading the build fixture")
}

fn run(pack: &SimPack, scenario: &str, build_id: &str) -> Vec<RunResult> {
    let scenario = pack.scenario(scenario).expect("loading scenario");
    let build = build(pack, build_id);
    sim_run::run_batch(pack, &scenario, &build, RUNS, SEED).expect("running the batch")
}

fn library_part<T: serde::de::DeserializeOwned + std::fmt::Debug + 'static>(
    pack: &SimPack,
    id: &str,
    part: &str,
) -> T {
    let world = pack.world();
    let lib = world.library().read().expect("library lock");
    let bp = lib.get(id).unwrap_or_else(|| panic!("blueprint '{id}'"));
    bp.part(part)
        .unwrap_or_else(|| panic!("'{id}' has no parts.{part}"))
        .clone()
        .try_into()
        .unwrap_or_else(|e| panic!("'{id}' parts.{part} does not parse: {e}"))
}

#[test]
fn goblin_raider_uses_the_prototype_hp_formula_and_tuned_fitted_profile() {
    let pack = pack();
    let health: Health = library_part(&pack, "GoblinRaider", "Health");
    let attrs: Attributes = library_part(&pack, "GoblinRaider", "Attributes");
    let level: Level = library_part(&pack, "GoblinRaider", "Level");
    let weapon: Weapon = library_part(&pack, "GoblinRaider", "Weapon");

    // Shared hp_formula(T=9, L=2) = 10 + 2*9 + (2-1)*(3 + 9//3) = 34.
    let max_hp = 10 + 2 * attrs.toughness + (level.level - 1) * (3 + attrs.toughness / 3);
    assert_eq!(attrs.toughness, 9);
    assert_eq!(level.level, 2);
    assert_eq!(max_hp, 34);
    assert_eq!(health.hp, 34, "the raider spawns at its formula max HP");

    // Post-behaviour-fix tuning: only accuracy (+4 from A15) and the carried
    // slash (3-6) moved; HP and the rest of the prototype row stay put.
    assert_eq!(attrs.agility, 15);
    assert_eq!(attrs.might, 9);
    assert_eq!(attrs.will, 6);
    assert_eq!(weapon.lo, 3);
    assert_eq!(weapon.hi, 6);
    assert_eq!(weapon.dtype.as_str(), "slash");
    assert_eq!(weapon.stat, Some(AttributeName::Agility));
    assert_eq!(weapon.reach, 1);

    // The stale script-visible fixture key is the demo Goblin's 20, not the
    // spawned raider HP.
    let tuning = pack
        .world()
        .tuning_values("Tuning_Combat")
        .expect("Tuning_Combat table");
    assert_eq!(tuning.get("goblin_hp"), Some(&TuningValue::Int(20)));
    assert_ne!(
        health.hp, 20,
        "Tuning_Combat.goblin_hp must not be mistaken for the raider's HP"
    );
}

#[test]
fn open_packs_arrive_together_while_the_doorway_stays_a_choke() {
    let pack = pack();

    let knight_doorway = run(&pack, DOORWAY_3, KNIGHT);
    let knight_open = run(&pack, OPEN_3, KNIGHT);
    let cleric_open = run(&pack, OPEN_3, CLERIC);

    let kd = SimSummary::from_runs(&knight_doorway);
    let ko = SimSummary::from_runs(&knight_open);
    let co = SimSummary::from_runs(&cleric_open);

    println!(
        "arrival probe knight: doorway attackers={} first_turn={} attacks_on_player={} | \
         open3 attackers={} first_turn={} attacks_on_player={}",
        kd.enemy_attackers,
        kd.mean_first_enemy_attack_turn,
        kd.enemy_attacks_on_player,
        ko.enemy_attackers,
        ko.mean_first_enemy_attack_turn,
        ko.enemy_attacks_on_player
    );
    println!(
        "arrival probe cleric open3: attackers={} first_turn={} attacks_on_player={}",
        co.enemy_attackers, co.mean_first_enemy_attack_turn, co.enemy_attacks_on_player
    );

    // Open-3: every run has all three raiders attacking the player (300
    // distinct attacker-runs over 100 runs), and no raider ever attacks a
    // packmate.
    assert!(
        knight_open.iter().all(|r| r.enemy_attackers == 3),
        "all three open-room raiders must reach and attack the player in every run"
    );
    assert_eq!(ko.enemy_attackers, 300);
    assert_eq!(co.enemy_attackers, 300);
    assert!(
        knight_open
            .iter()
            .all(|r| r.enemy_attacks == r.enemy_attacks_on_player)
    );
    assert!(
        cleric_open
            .iter()
            .all(|r| r.enemy_attacks == r.enemy_attacks_on_player)
    );

    // Doorway: the single-cell choke still serializes the pack (not every run
    // has all three raiders landing blows), and the open pack lands far more
    // pressure on the player from an earlier turn than the choked doorway.
    assert!(
        kd.enemy_attackers < 300,
        "the doorway choke must hold at least one raider off some runs (got {})",
        kd.enemy_attackers
    );
    assert!(
        ko.enemy_attacks_on_player > kd.enemy_attacks_on_player * 2,
        "open-3 pressure {} must dwarf doorway {}",
        ko.enemy_attacks_on_player,
        kd.enemy_attacks_on_player
    );
    assert!(
        ko.mean_first_enemy_attack_turn < kd.mean_first_enemy_attack_turn,
        "the open pack must reach the player earlier than the doorway pack"
    );
}
