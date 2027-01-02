//! Reproducible seeded balance table for the three goblin encounter rows.
//!
//! Runs exactly the measured fixture: seed 12345, 100 runs per scenario, for
//! both the level-3 Knight and the level-3 Cleric, over doorway-3, open-3 and
//! open-2. Prints one machine-readable line per row plus the full summary JSON
//! so a band change or a re-measurement has one exact command:
//!
//! ```text
//! cargo run -p tessera --example balance_table --quiet
//! ```

use std::path::PathBuf;

use tessera::sim_run::{self, RunResult, SimSummary};
use tessera::{BuildSpec, SimPack};

const SEED: u64 = 12345;
const RUNS: u32 = 100;

const SCENARIOS: [(&str, &str); 3] = [
    ("sim/scenarios/doorway_3_goblins.toml", "doorway-3"),
    ("sim/scenarios/open_3_goblins.toml", "open-3"),
    ("sim/scenarios/open_2_goblins.toml", "open-2"),
];

const BUILDS: [(&str, &str); 2] = [
    ("sim/builds/knight_human_lv3.toml", "knight"),
    ("sim/builds/cleric_human_lv3.toml", "cleric"),
];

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

fn main() {
    let pack = pack();
    println!("seed={SEED} runs={RUNS}");
    for (build_path, class) in BUILDS {
        for (scenario_path, scenario) in SCENARIOS {
            let results = run(&pack, scenario_path, build_path);
            let s = SimSummary::from_runs(&results);
            println!(
                "{class} {scenario}: wins={}/{} win_rate={}% mean_turns={} median_turns={} \
                 enemy_turns={} enemy_attacks={} enemy_attacks_on_player={} \
                 enemy_attackers={} first_attack_turn_mean={} \
                 heal_applied={} ward_absorbed={} holy_damage={} \
                 uses[mend={} renewal={} warding_light={} smite={} blinding_flash={} \
                 consecrated_weapon={}]",
                s.wins,
                s.runs,
                s.win_rate_pct,
                s.mean_turns,
                s.median_turns,
                results.iter().map(|r| r.enemy_turns).sum::<i64>(),
                s.enemy_attacks,
                s.enemy_attacks_on_player,
                s.enemy_attackers,
                s.mean_first_enemy_attack_turn,
                s.heal_applied,
                s.ward_absorbed,
                s.holy_damage,
                s.mend_uses,
                s.renewal_uses,
                s.warding_light_uses,
                s.smite_uses,
                s.blinding_flash_uses,
                s.consecrated_weapon_uses
            );
            println!("{}", s.to_json());
        }
    }
}
