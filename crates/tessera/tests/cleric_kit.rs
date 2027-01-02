//! Cleric balance fixtures: the level-3 builds, the expert policy, the seeded
//! goblin batches, and the three approved Cleric bands.
//!
//! The runs go through the real engine path: shipped content, the campaign mod,
//! the Cleric blueprint (Restoration III / Aegis I / Radiance III / Devotion I),
//! the Cleric expert policy and the goblin raiders. The band bounds are read
//! out of the scenario files, so the tuning data — never a test constant — is
//! what a batch is measured against.
//!
//! Measured here: the three approved goblin rows (3 goblins doorway, 3 goblins
//! open, 2 goblins open). Deliberately NOT measured, and not asserted, by
//! decision: graveyard/undead and cult rosters (blocked on the holy bonus of a
//! later creature/loot slice), the Blessing-inclusive ability set, ranks IV-V,
//! builds above level 6, terrain/holy-ground staging, and morale-on results.
//! No fixture for any of those exists here, and
//! `deferred_bands_are_not_measured` asserts the scenario tables carry no band
//! for them.
//!
//! Reproduce the whole table (seed 12345, 100 runs, both classes, all three
//! scenarios) with:
//!
//! ```text
//! cargo run -p tessera --example balance_table --quiet
//! ```

use std::path::PathBuf;

use tessera::sim_run::{self, RunResult, SimSummary};
use tessera::{BuildSpec, SimPack};

const DOORWAY_3: &str = "sim/scenarios/doorway_3_goblins.toml";
const OPEN_3: &str = "sim/scenarios/open_3_goblins.toml";
const OPEN_2: &str = "sim/scenarios/open_2_goblins.toml";

const CLERIC: &str = "sim/builds/cleric_human_lv3.toml";
const CLERIC_CREATED: &str = "sim/builds/cleric_human_lv3_created.toml";
const KNIGHT: &str = "sim/builds/knight_human_lv3.toml";

/// The pinned seed and run count the bands are measured at. A change to either
/// number is a re-measurement, not a re-tune.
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

fn run(pack: &SimPack, scenario: &str, build_id: &str, runs: u32, seed: u64) -> Vec<RunResult> {
    let scenario = pack.scenario(scenario).expect("loading scenario");
    let build = build(pack, build_id);
    sim_run::run_batch(pack, &scenario, &build, runs, seed).expect("running the batch")
}

fn band(pack: &SimPack, scenario: &str, key: &str) -> (i64, i64) {
    let scenario = pack.scenario(scenario).expect("loading scenario");
    let band = scenario
        .band
        .get(key)
        .unwrap_or_else(|| panic!("scenario '{}' declares no '{key}' band", scenario.id));
    assert_eq!(band.len(), 2, "'{key}' band must be [low, high]");
    (band[0], band[1])
}

fn row(results: &[RunResult]) -> SimSummary {
    SimSummary::from_runs(results)
}

fn assert_in_band(scenario: &str, key: &str, band: (i64, i64), summary: &SimSummary) {
    assert!(
        (band.0..=band.1).contains(&summary.win_rate_pct),
        "{scenario} '{key}' win rate {} outside the approved [{}, {}] band",
        summary.win_rate_pct,
        band.0,
        band.1
    );
}

// ---------------------------------------------------------------------------
// The fixtures: builds, policy, scenarios and their declared bands
// ---------------------------------------------------------------------------

#[test]
fn level_three_cleric_builds_carry_the_reference_ranks() {
    let pack = pack();
    let reference = build(&pack, CLERIC);
    assert_eq!(reference.build.blueprint, "Cleric");
    assert_eq!(reference.build.policy, "sim/policies/cleric_expert.luau");
    assert!(
        reference.build.progression.is_none(),
        "the reference build takes the blueprint's own level-3 rank table"
    );

    // The created route reaches the same ranks through creation + purchases.
    let created = build(&pack, CLERIC_CREATED);
    let preset = created.build.progression.expect("created build preset");
    assert_eq!(preset.race, "Race_Human");
    assert_eq!(preset.level, 3);
    assert_eq!(
        preset.ranks,
        std::collections::BTreeMap::from([
            ("Skill_Restoration".to_string(), 3),
            ("Skill_Aegis".to_string(), 1),
            ("Skill_Radiance".to_string(), 3),
            ("Skill_Devotion".to_string(), 1),
        ]),
        "the level-3 Cleric ladder: Restoration III / Aegis I / Radiance III / Devotion I"
    );
    // The purchases fund those ranks one rung at a time.
    assert_eq!(
        preset.spent,
        vec![
            ("Skill_Restoration".to_string(), 2),
            ("Skill_Restoration".to_string(), 3),
            ("Skill_Radiance".to_string(), 2),
            ("Skill_Radiance".to_string(), 3),
        ]
    );

    // The policy script is real content, not a placeholder: it drives all six
    // measured combat abilities and never casts Blessing.
    let policy = pack
        .read_text(&created.build.policy)
        .expect("reading the expert policy");
    for ability in [
        "Ability_Mend",
        "Ability_Renewal",
        "Ability_WardingLight",
        "Ability_Smite",
        "Ability_BlindingFlash",
        "Ability_ConsecratedWeapon",
    ] {
        assert!(
            policy.contains(ability),
            "the expert policy drives {ability}"
        );
    }
    assert!(
        !policy.contains(r#""Ability_Blessing""#),
        "the measured bands exclude Blessing: the policy must not cast it"
    );
}

#[test]
fn the_created_build_reaches_the_reference_ranks_and_bands() {
    let pack = pack();
    // The created route applies the preset through the same creation and
    // purchase seams the console uses; it must land in the same band as the
    // blueprint's baked rank table. The two build ids fork different per-run
    // seeds (the run seed labels include the build id), so once the band has
    // real losses the exact win counts can differ by a run; assert the band,
    // not count equality.
    let reference = row(&run(&pack, DOORWAY_3, CLERIC, 25, SEED));
    let created = row(&run(&pack, DOORWAY_3, CLERIC_CREATED, 25, SEED));
    let band = band(&pack, DOORWAY_3, "cleric");
    assert_in_band(DOORWAY_3, "cleric", band, &reference);
    assert_in_band(DOORWAY_3, "cleric", band, &created);
    assert!(
        created.heal_applied > 0 && created.holy_damage > 0,
        "the creation-route build heals and smites like the reference build"
    );
}

#[test]
fn approved_bands_are_declared_in_the_scenario_data() {
    let pack = pack();
    assert_eq!(band(&pack, DOORWAY_3, "cleric"), (90, 100));
    assert_eq!(band(&pack, OPEN_3, "cleric"), (50, 85));
    assert_eq!(band(&pack, OPEN_2, "cleric"), (90, 100));
    // The Knight rows the same runs must keep green.
    assert_eq!(band(&pack, DOORWAY_3, "expert"), (90, 100));
    assert_eq!(band(&pack, OPEN_3, "expert"), (55, 85));
    assert_eq!(band(&pack, OPEN_2, "expert"), (90, 100));
}

#[test]
fn deferred_bands_are_not_measured() {
    let pack = pack();
    // Only the two measured keys exist: no undead/cult roster, no
    // Blessing-inclusive row, no terrain or morale row has a fixture here.
    for scenario in [DOORWAY_3, OPEN_3, OPEN_2] {
        let resolved = pack.scenario(scenario).expect("loading scenario");
        let keys: Vec<&String> = resolved.band.keys().collect();
        assert_eq!(
            keys,
            vec!["cleric", "expert"],
            "{scenario} declares only the measured band rows"
        );
        for group in &resolved.enemies {
            assert_eq!(
                group.blueprint, "GoblinRaider",
                "{scenario}: only the goblin raider roster is measured"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Measured bands
// ---------------------------------------------------------------------------

#[test]
fn cleric_bands_are_measured() {
    let pack = pack();

    let doorway = row(&run(&pack, DOORWAY_3, CLERIC, RUNS, SEED));
    let open_three = row(&run(&pack, OPEN_3, CLERIC, RUNS, SEED));
    let open_two = row(&run(&pack, OPEN_2, CLERIC, RUNS, SEED));
    println!(
        "cleric rows: doorway {}% open3 {}% open2 {}% (heal {} / {} / {}, ward {} / {} / {}, \
         holy {} / {} / {}, enemy_attacks {} / {} / {}, enemy_attackers {} / {} / {}, \
         uses mend {} / {} / {}, renewal {} / {} / {}, warding_light {} / {} / {}, \
         smite {} / {} / {}, blinding_flash {} / {} / {}, consecrated_weapon {} / {} / {})",
        doorway.win_rate_pct,
        open_three.win_rate_pct,
        open_two.win_rate_pct,
        doorway.heal_applied,
        open_three.heal_applied,
        open_two.heal_applied,
        doorway.ward_absorbed,
        open_three.ward_absorbed,
        open_two.ward_absorbed,
        doorway.holy_damage,
        open_three.holy_damage,
        open_two.holy_damage,
        doorway.enemy_attacks_on_player,
        open_three.enemy_attacks_on_player,
        open_two.enemy_attacks_on_player,
        doorway.enemy_attackers,
        open_three.enemy_attackers,
        open_two.enemy_attackers,
        doorway.mend_uses,
        open_three.mend_uses,
        open_two.mend_uses,
        doorway.renewal_uses,
        open_three.renewal_uses,
        open_two.renewal_uses,
        doorway.warding_light_uses,
        open_three.warding_light_uses,
        open_two.warding_light_uses,
        doorway.smite_uses,
        open_three.smite_uses,
        open_two.smite_uses,
        doorway.blinding_flash_uses,
        open_three.blinding_flash_uses,
        open_two.blinding_flash_uses,
        doorway.consecrated_weapon_uses,
        open_three.consecrated_weapon_uses,
        open_two.consecrated_weapon_uses
    );

    assert_in_band(
        DOORWAY_3,
        "cleric",
        band(&pack, DOORWAY_3, "cleric"),
        &doorway,
    );
    assert_in_band(OPEN_3, "cleric", band(&pack, OPEN_3, "cleric"), &open_three);
    assert_in_band(OPEN_2, "cleric", band(&pack, OPEN_2, "cleric"), &open_two);

    // Every measured row carries the three ability-kit channels: the healer is
    // actually healing, the ward is actually absorbing (timed to be live on
    // arrival, not expired in transit), and every run lands holy damage.
    for summary in [&doorway, &open_three, &open_two] {
        assert!(
            summary.heal_applied > 0,
            "the Cleric rows must show applied healing"
        );
        assert!(
            summary.holy_damage > 0,
            "the Cleric rows must show holy damage"
        );
        assert!(
            summary.ward_absorbed > 0,
            "the Cleric rows must show ward absorption in every measured row"
        );
        // Explicit per-ability cast counters prove the whole six-ability combat
        // kit is exercised, not just the aggregate heal/ward/holy channels.
        for (name, uses) in [
            ("Mend", summary.mend_uses),
            ("Renewal", summary.renewal_uses),
            ("Warding Light", summary.warding_light_uses),
            ("Smite", summary.smite_uses),
            ("Blinding Flash", summary.blinding_flash_uses),
            ("Consecrated Weapon", summary.consecrated_weapon_uses),
        ] {
            assert!(
                uses > 0,
                "the measured Cleric rows must use {name} (got {uses})"
            );
        }
        // No raider attacks a packmate: every resolved enemy attack is aimed
        // at the player (the occupancy-aware path seam).
        assert_eq!(
            summary.enemy_attacks, summary.enemy_attacks_on_player,
            "no enemy attack may target another enemy"
        );
    }
}

#[test]
fn knight_rows_are_unchanged() {
    let pack = pack();

    let doorway = row(&run(&pack, DOORWAY_3, KNIGHT, RUNS, SEED));
    let open_three = row(&run(&pack, OPEN_3, KNIGHT, RUNS, SEED));
    let open_two = row(&run(&pack, OPEN_2, KNIGHT, RUNS, SEED));
    println!(
        "knight rows: doorway {}% open3 {}% open2 {}%",
        doorway.win_rate_pct, open_three.win_rate_pct, open_two.win_rate_pct
    );

    // The existing Knight acceptance rows, now in their approved bands: doorway
    // >= 90, open-3 [55, 85], open-2 >= 90. The occupancy-aware raider path
    // gives the open pack simultaneous pressure, so the open-3 row is measured
    // inside its band rather than pinned at 100.
    assert_in_band(
        DOORWAY_3,
        "expert",
        band(&pack, DOORWAY_3, "expert"),
        &doorway,
    );
    assert_in_band(OPEN_3, "expert", band(&pack, OPEN_3, "expert"), &open_three);
    assert_in_band(OPEN_2, "expert", band(&pack, OPEN_2, "expert"), &open_two);
    // A Knight carries none of the Cleric channels: the new metric plumbing
    // must not invent healing, absorption or holy damage for it.
    for summary in [&doorway, &open_three, &open_two] {
        assert_eq!(summary.heal_applied, 0, "the Knight does not heal");
        assert_eq!(summary.holy_damage, 0, "the Knight deals no holy damage");
        assert_eq!(summary.ward_absorbed, 0, "the Knight carries no ward");
    }
}

// ---------------------------------------------------------------------------
// Determinism and the report shape
// ---------------------------------------------------------------------------

#[test]
fn cleric_batches_are_seed_reproducible() {
    let pack = pack();
    let first = run(&pack, DOORWAY_3, CLERIC, 10, 777);
    let second = run(&pack, DOORWAY_3, CLERIC, 10, 777);
    assert_eq!(
        first, second,
        "a fixed seed reproduces every Cleric row and metric"
    );
    let other = run(&pack, DOORWAY_3, CLERIC, 10, 4242);
    assert_ne!(
        first, other,
        "a different seed is a different batch (the band is not seed luck)"
    );
}

#[test]
fn the_report_carries_the_ability_kit_channels() {
    let pack = pack();
    let build = build(&pack, CLERIC);
    let results = run(&pack, DOORWAY_3, CLERIC, 10, SEED);
    let summary = SimSummary::from_runs(&results);
    let report = sim_run::report_json_build(&results, &summary, &build, SEED);
    for field in [
        "\"heal_applied\":",
        "\"ward_absorbed\":",
        "\"holy_damage\":",
        "\"stagger_lock_pct\":",
        "\"enemy_attacks\":",
        "\"enemy_attacks_on_player\":",
        "\"enemy_attackers\":",
        "\"first_enemy_attack_turn\":",
        "\"mend_uses\":",
        "\"renewal_uses\":",
        "\"warding_light_uses\":",
        "\"smite_uses\":",
        "\"blinding_flash_uses\":",
        "\"consecrated_weapon_uses\":",
        "\"summary\":true",
    ] {
        assert!(report.contains(field), "the report must carry {field}");
    }
    // One line per run plus the summary and the build echo.
    assert_eq!(report.lines().count(), results.len() + 2);
    assert!(report.contains("\"id\":\"cleric_human_lv3\""));
}
