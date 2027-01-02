# Goblin encounter balance: cause, evidence and reproduction

This note records the encounter-behaviour fix, the raider stat tuning, and the
full-kit Cleric measurement for the three goblin scenarios.

## Reproduction

One exact command runs the whole measured table — seed `12345`, `100` runs per
scenario, both level-3 builds, doorway-3 / open-3 / open-2:

```text
cargo run -p tessera --example balance_table --quiet
```

The focused tests that pin the same fixtures and arrival evidence:

```text
cargo test -p tessera --test cleric_kit --test goblin_encounter --test sim_phase1 --test sim_phase2 -- --nocapture
```

`balance_table` prints one line per row plus the full summary JSON, including
`enemy_turns`, `enemy_attacks`, `enemy_attacks_on_player`, `enemy_attackers`,
`first_enemy_attack_turn`, `heal_applied`, `ward_absorbed`, `holy_damage`, and
the six explicit Cleric cast counters (`mend_uses`, `renewal_uses`,
`warding_light_uses`, `smite_uses`, `blinding_flash_uses`,
`consecrated_weapon_uses`).

## Prototype vs engine: the numbers and the stale key

| Quantity | `prototype_class_sim.py` | Engine `GoblinRaider` (pre-tune) | Engine `GoblinRaider` (final) |
|---|---|---|---|
| HP | `hp_formula(T=9, L=2) = 10 + 2*9 + (2-1)*(3 + 9//3) = 34` | Health 34, T9/L2 formula 34 | **34** (unchanged) |
| Accuracy | A13: `1*2 + 2*(13-10) = 8` | A13: 8 | **A15: 12** (+4) |
| Slash | 2–5, Agility-keyed | 2–5, Agility-keyed | **3–6** (+1 face) |
| Other stats | Might 9, T9, Will 6, Int 7 | same | same |

`Tuning_Combat.goblin_hp = 20` is a separate script-visible fixture key for the
demo `Goblin` patch (the Shield Bash assertion reads it). It is **not** the
spawned `GoblinRaider` HP: the raider's spawn HP is its own blueprint
`Health.hp` clamped by the derived `max_hp` formula (34). `goblin_encounter`
pins that distinction.

The raider's stats were raised only after the behaviour fix, and only as far as
needed: with the behaviour fix and the prototype stats the rows were still
100%/100% (Knight/Cleric open-3). Agility 15 alone left open-3 at 91%/96%;
slash 3–6 alone left it at 96%/100%; the pair lands 73%/75%. HP was not
changed (it had little effect because the raider's damage/hit rate is the
binding pressure; an HP-41 trial left open-3 at 98%/100%).

## Cause: the arrival seam was bump-attacks on packmates, not staggered arrival

The earlier hypothesis — "the open pack arrives staggered" — was not the cause.
The actual seam is the raider's `engine.path` call plus `step_or_bump`:

1. `raider_ai.luau` calls `engine.path(me, foe)` and steps to `path[1]`.
2. The script host's `path` ran occupancy-unaware A* over terrain only. All
   three raiders therefore chose the same first step toward the player.
3. A raider whose `path[1]` was occupied by a packmate queued `Step` there;
   `step_or_bump` turns a step onto **any** live actor into `Attack(defender)`.
   The blocked raider attacked its packmate instead of routing around it, and
   the pack formed a single-file queue through open space.
4. The scheduler runs equal-speed actors in entity-id order at 100 GT per turn;
   it did not stagger them. Detection in the doorway is LOS-gated by the wall
   at x=10 (only the raider in row 7 sees initially; the others wander until
   the doorway row opens), which is the intended choke behaviour.

Measured trace excerpt from a 100-run open-3 Knight baseline (tick 0):

```text
EVENT Move tick=0 from=(18,6) to=(17,7) handled
EVENT Attack(2v1) tick=0 attacker=...299 defender=...298   # raider hits raider
EVENT Attack(2v1) tick=0 attacker=...300 defender=...298   # third raider hits raider
```

The `enemy_attacks` vs `enemy_attacks_on_player` split makes the issue visible:
pre-fix open-3 recorded 1847 enemy attacks but only 896 were aimed at the
player; the remaining 951 were raider-on-raider bumps.

### Fix

`tessera_core::path::path_avoiding` adds an occupancy predicate to the same
deterministic A* (same neighbour order, costs and tie-breaking), and the script
host's `engine.path` supplies live broker occupancy: other actors are
impassable **except the goal cell**, which stays reachable so the final step
can still bump an adjacent foe. A blocked raider now waits or routes around;
in the open room the pack fans out around each other, while the single-cell
doorway still serializes through the choke. `knight_expert.luau` also checks
Charge's straight clear ray before queuing it, so the new flanking positions do
not cause refused-action loops.

## Measured before/after (same final content, seed 12345, 100 runs)

Before the path fix (occupancy-unaware A*):

| Row | Win | Enemy attacks (total) | On player | Attacker-runs | First attack turn |
|---|---:|---:|---:|---:|---:|
| Knight doorway-3 | 100% | 1925 | 817 | 219 | 11 |
| Knight open-3 | 100% | 1847 | 896 | 220 | 11 |
| Knight open-2 | 100% | 950 | 621 | 158 | 11 |
| Cleric doorway-3 | 100% | 2126 | 1460 | 227 | 10 |
| Cleric open-3 | 100% | 1989 | 1443 | 249 | 10 |
| Cleric open-2 | 100% | 1053 | 987 | 192 | 10 |

After the occupancy-aware path fix:

| Row | Win | Enemy attacks (total / on player) | Attacker-runs | First attack turn |
|---|---:|---:|---:|---:|
| Knight doorway-3 | 100% | 1146 / 1146 | 286 | 13 |
| Knight open-3 | 73% | 3413 / 3413 | 300 | 7 |
| Knight open-2 | 100% | 1358 / 1358 | 200 | 8 |
| Cleric doorway-3 | 96% | 2665 / 2665 | 300 | 10 |
| Cleric open-3 | 75% | 4162 / 4162 | 300 | 10 |
| Cleric open-2 | 100% | 1356 / 1356 | 200 | 10 |

After the fix every resolved enemy attack is aimed at the player (friendly
fire is zero), every open-3 run has all three raiders attacking (300
attacker-runs over 100 runs), and the open pack lands more than twice the
pressure of the doorway choke from an earlier turn. The doorway still chokes:
on the Knight row not every run has all three raiders landing blows (286
attacker-runs vs 300 in the open).

## Final measured bands (seed 12345, 100 runs)

| Scenario | Build | Win rate | Band | Result |
|---|---|---:|---|---|
| doorway-3 | Knight | 100% | 90–100 | pass |
| open-3 | Knight | 73% | 55–85 | pass |
| open-2 | Knight | 100% | 90–100 | pass |
| doorway-3 | Cleric | 96% | 90–100 | pass |
| open-3 | Cleric | 75% | 50–85 | pass |
| open-2 | Cleric | 100% | 90–100 | pass |

## Cleric full-kit evidence

`cleric_expert.luau` now exercises all six combat abilities (no ability
magnitudes were changed; `Ability_BlindingFlash` was added to the Cleric
blueprint's granted list so the policy can cast it). Warding Light is timed to
six cells from the nearest raider (800 GT window) so the pool is live on
arrival instead of expiring while the pack crosses the room; Renewal and
Consecrated Weapon prep at eight/seven cells.

Totals over the 100-run rows:

| Row | Mend | Renewal | Warding Light | Smite | Blinding Flash | Consecrated Weapon | Heal | Ward absorbed | Holy |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Cleric doorway-3 | 186 | 132 | 155 | 669 | 182 | 271 | 3127 | 654 | 6681 |
| Cleric open-3 | 281 | 117 | 100 | 530 | 173 | 237 | 4709 | 736 | 5301 |
| Cleric open-2 | 65 | 101 | 100 | 473 | 108 | 174 | 1097 | 521 | 4728 |

Every measured Cleric row has nonzero use counts for all six abilities and
nonzero ward absorption. The pre-tuning baseline had zero Renewal, Blinding
Flash and Consecrated Weapon casts, and ward absorption 0/8/0 because the ward
was cast at turn 0 and expired before the raiders arrived.

## Tests pinned

- `crates/tessera/tests/cleric_kit.rs`: both class rows asserted inside their
  bands (no pinned 100% open-3), all six Cleric cast counters > 0 per row, ward
  absorption > 0 per row, no friendly-fire attacks, report/JSON fields.
- `crates/tessera/tests/goblin_encounter.rs`: prototype formula/stale key
  distinction, tuned profile, and the open-pressure vs doorway-choke arrival
  probe.
- `crates/tessera/tests/sim_phase1.rs`, `sim_phase2.rs`: open-3 bands asserted
  instead of the former pinned 100%.
- `crates/tessera-core/src/path.rs`: occupancy-aware A* detours around blocked
  cells, still reaches an occupied goal, and returns no path through a blocked
  single-cell choke.
