# S5 — Cleric: heals, wards, holy damage, Devotion (spec)

Status: implemented on `main` (2027-01-02). This document records the approved
behavioral contract; the merged implementation and runnable evidence are linked
from [the Cleric design flow](../design/cleric.md) and the
[exact headless trace](../verification/cleric-kit-trace.txt).
The pre-implementation baseline sections below remain useful for provenance;
where they say a capability is missing or planned, the merged implementation
and the verification links take precedence.
Product owner: moto. Unresolved product questions are escalated, not guessed.

## 0. Clean start and scope

- S5 starts from `origin/main` only. Every builder card must ignore, and must not
  read, copy, port or cite, any earlier Cleric attempt: files in the main
  checkout, the `tessera-s5` worktree, branch `s5-cleric-restoration-aegis`,
  or PR #104. Builders branch from `origin/main` after prerequisite content is
  merged there; nothing stacks on this spec branch.
- This card delivers **only** `docs/specs/s5-cleric.md` (this document). No
  `crates/` change is made from the spec card itself.
- S6 (Sanctuary, Consecrate) and S8 (Withering, holy-vs-undead/shadow/demon
  bonus) are **out of scope**. S5 lands exactly the playable Cleric slice below.

## 1. Authoritative sources (all verified to exist)

Vault (Obsidian, `Projects/Tessera/Specs/` unless noted):

| Source | Verified path |
|---|---|
| Balance Summary (current tuning pins, bands) | `Balance Summary.md` |
| Integer combat calibration prototype | `prototype_formula_sim.py` |
| Class-balance sim v3 (T dict, hp_formula, K) | `prototype_class_sim.py` |
| Combat formulas (heal formula, untrained penalty) | `Combat Formulas.md` |
| Combat sim spec (band targets, staging) | `Combat Sim Spec.md` |
| Slice roadmap S5 row | `Slice Implementation Roadmap.md` |
| Numbers history (pass-4 changes) | `Slice Numbers.md` |
| Slice readiness checklist | `Slice Readiness.md` |
| Items and Gear (starting kit, armor load) | `../Design/Items and Gear.md` |
| Cleric class note (ranks, kit, spread) | `../Design/Classes/Cleric.md` |
| Data-model mapping (K/T → TOML tables) | `Content Schema Sketch.md` |

Repo docs on `origin/main`: `docs/roadmap.md` S5 row (§79–85), `docs/architecture.md`
§6 (scripting) and §8 (mods/data), `docs/specs/s1-stats.md`, `s2-combat.md`,
`s3-abilities.md`, `s4-progression.md`, `s4b-ui-shell.md`.

Code seams cited below carry `file:line` refs against 36610ff.

## 2. Fixed product decisions (binding)

1. **Withering is S8.** The enemy Shadow-Bolt/Withering status and any healing
   halving are not built here. Withered/Festering rows exist only as vault
   planning; no S5 content applies them.
2. **Sanctuary and Consecrate are S6** (Aegis II and Devotion IV). Not built,
   not stubbed, not measured here.
3. **Holy bonus vs undead/demon/shadow is S8.** S5 holy damage is a plain
   `DamageType::Holy` entry in the existing resist/threshold maps; the
   prototype's +50% vs undead is explicitly *not* wired. Undead/cult scenarios
   are therefore **unmeasured** in S5 (§11).
4. **Restoration is in the Divine family (label only, no mechanical effect).**
   Family names carry no resistance, scaling or grant semantics.
5. **Blessing is in; Devotion I is a starting skill.** Fear/curse resistance is
   *not wired* (no fear/curse statuses exist in S5): Blessing grants only its
   accuracy bonus and (documented but inert) a resistance note. Balance-band
   runs use the Balance Summary ability set **without Blessing**; a
   Blessing-inclusive band is unmeasured (§11).
6. **Starting tuning is tunable data, not native constants** — every number in
   §5 lives in mod TOML (Tuning/Ability/Status blueprints), never in Rust
   literals. Numbers match `Balance Summary.md` / prototype pass-4 constants.
7. **Radiance I makes the mace trained for melee blows** ("mace trained") — it
   removes the untrained Accuracy penalty for the Cleric's blunt weapon in
   normal melee resolution. It is not a Smite-only rider and does not touch
   Smite (which is an ability strike, not a weapon attack).
8. **Mend and Warding Light are self-only** until allies exist.
9. **Blinding Flash is radius 1** around a point — no new cone-targeting system.
10. **Playable is required** (§12): character creation selection + starting
    kit, ability bar with charges/cooldowns, native world-rendered overlays for
    HP/ward/statuses, message-log reporting of heals, ward absorbs and holy
    hits. **Never use egui for game UI**; egui remains dev console/inspector
    only (S4b constraint, unchanged).

## 3. What exists on `origin/main` vs what S5 builds

Verified present and reusable:

- **Ability/status framework** (S3): `parts.Ability` (kind/target), `parts.Charges`
  `{max, recharge, cooldown}` (GT), wind-up telegraphs, per-target resolution
  loop, `parts.Effect {applies, push, potency, value_self, script}`
  (`crates/tessera-core/src/effects/resolve.rs:126-209, 439-486`).
- **Status engine**: `StatusInstance {seq, duration_remaining, stacks, value,
  tags, modifiers}`, refresh/stack/independent counting (cap 8), absolute-GT
  elapse via the scheduler (`effects/status.rs:27-313`, `turns.rs:448`). The
  instance **`value` pool field** is already persisted — this is the ward pool
  (reserved in S3 §3.1 for exactly this).
- **Holy damage type**: `DamageType::Holy` exists in the closed native enum
  (`combat.rs:58-78`); resist/threshold maps are per-damage-type. No content
  uses it yet.
- **Ally-relation seam**: `TargetRelation {SelfActor, Ally, Enemy}` from
  `parts.Team.id` equality and `RelationPolicy {self_target, allies, enemies}`
  with `FRIENDLY/HOSTILE/SELF_ONLY` consts and `legal_targets_filtered`
  (`targeting.rs:41-130, 193-245`). The default `legal_targets()` applies the
  hostile default and **no ability data field authors a policy yet** — S5 adds
  the declaration (§8.2).
- **AbilityEffective cache**: per-rank keys already include `ward`
  (`abilities.rs:42-48`) — computed by `rules/abilities.luau` with no consumer
  today. The ward magnitude rides this existing key.
- **Progression**: generic class/skill/teacher/tome schemas
  (`progression.rs:35-161`), `starting_skills(class)` rank-I grant, S4 tuning
  keys in `tuning-progression.toml` (`start_skill_points 6`, human bonus 2,
  2 pts/level to 10 then 3, `xp_per_level_base 100`, teacher tiers
  village/town/master/legendary = 2/3/4/5 max rank, `tome_max_rank 2`,
  rank_cost 1/2/3/5/8, class discount). Character creation `create_character`
  is data-generic (`crates/tessera/src/sim/progression_flow.rs:122-390`) —
  Knight-only because `classes.toml` ships only `[Knight]`.
- **UI shell** (S4b, native, no egui in game UI): HUD HP bar, stats, status
  chips, wind-up indicator, persistent message log, ability bar with digit keys
  1-7, aim-cursor previews (`crates/tessera/src/ui/*`).
- **Player feedback**: typed Subevents → pure `project_action` → ≤1
  `PlayerMessage` per action, view-gated (`crates/tessera/src/player_log.rs`,
  `player_projection.rs`).
- **Save**: postcard, `SAVE_FORMAT_VERSION = 5`, whitelisted hooks include
  `Health, StatusEffects, AbilityResources, Skills, Progression, Class, Race,
  Teacher, Tome`; `Derived/Combat/AbilityEffective` are `NON_PERSISTENT`
  (`save.rs:35-55, 645-746`). `StatusInstance.value` and charges persist
  already.
- **Balance harness**: seeded batch sim with scenario/build/zone TOMLs, JSON
  metrics and band asserts (`crates/tessera/tests/sim_phase1.rs`,
  `sim_phase2.rs`, `knight_kit.rs`, `knight_vanguard.rs`; per-ability
  end-to-end traces and headless examples).

Verified **missing** (S5 must build):

1. **No heal primitive.** `Effect` has no heal; the native `TakeDamage`
   applicator only subtracts (`sim/handlers.rs:614-646`). No `Healed` event.
   `DerivedStat::healing` is reserved-but-uncomputed (s1 §4.2).
2. **No ward absorb.** Nothing consumes a status `value` as an absorb pool;
   "ward before HP" ordering is fixed in S3 but unimplemented.
3. **No ability-declared targeting policy.** (Seam exists; data field missing.)
4. **No HoT periodic tick.** The per-tick heal-over-time seam is reserved in
   S3 §4.7 but not built (needed for Renewal).
5. **No Cleric content.** No class row, no Restoration/Aegis/Radiance/Devotion
   skills, no Mend/Warding Light/Renewal/Smite/Blinding
   Flash/Consecrated-Weapon/Blessing abilities, no Warded/Regenerating
   statuses, no Cleric teacher, no starting-kit items, no Cleric balance
   builds/policies/scenarios, no `cleric_kit_trace`.
6. **`ignores AC` strike semantics** do not exist for ability damage (see §8.3).
7. **Last Stand `hp_floor` is not applied** in the native damage path — see §9
   (prerequisite card).

## 4. Native/script boundary

Follow the architecture split (roadmap S5 row; `docs/architecture.md` §6):

**Native owns primitives, invariants and cache-based hot loops:**
- The `Healed` event, the heal applicator (clamped, §6), the ward-absorb seam
  in the `TakeDamage` applicator (§6), the `hp_floor` fix (§9), event ordering,
  legality (`legal_targets`/policy evaluation), charge/cooldown consumption,
  status elapse, save whitelists, RNG stream plumbing.
- The hot loop stays the existing per-target resolution walk
  (`resolve.rs:439-486`); heal/absorb are dispatches inside it, not new
  per-frame scans.

**Scripts own rules, AI policy and tuning:**
- `rules/stats.luau` computes `Derived.healing` from Tuning_Combat
  (`heal_will_pct` = 3; Will factor = `(100 + 3*(Will-10))/100`, integer math,
  the shape pre-pinned in s2 §214).
- `rules/abilities.luau` fills the `AbilityEffective` per-rank values
  (damage/mult/acc_bonus/recharge_pct/charges/**ward**) for the new abilities.
- Cleric AI/expert policy script (band runs), scripted reactive content where a
  declarative part does not express it (Zapper `engine.on("Attack")` pattern is
  the template).
- Player death/respawn policy stays on the **player** blueprint
  (`player_respawn.luau`, already on the Player actor). Cleric heal/ward
  decision policy likewise lives on the Cleric player blueprint/entity — never
  in an enemy script. Enemy scripts stay goblin/raider-only.

Comment guard: any `crates/` change must not mention milestones, cards, specs,
`§`, or `t_<hex>` ids (enforced by
`crates/tessera-core/tests/no_milestone_refs.rs`). Planning vocabulary lives
only under `docs/`.

## 5. Ability set and tuning (data, not constants)

One turn = 100 GT. Will factor = `(100 + 3*(Will-10))/100` (integer //).
Cleric L3 baseline (Cleric.md spread Might 10 / Agility 9 / Toughness 12 /
Will 13 / Intellect 11): Will 13 ⇒ factor 109/100.

| Ability | Skill (rank I) | Charges/Cooldown | Magnitude | Target | Notes |
|---|---|---|---|---|---|
| **Mend** | Restoration I | 3 charges, recharge 2500 GT (~1/25 turns) | heal `35% × max_HP × Will factor` (Will 13 ⇒ 38%); ≥ 1 | self only | instant; overheal discarded |
| **Warding Light** | Aegis I | 2 charges, recharge 2000 GT (~1/20 turns) | Warded absorb pool = `8 × Will factor` (= 8), duration 800 GT (~8 turns) | self only | re-cast refreshes the pool to the new value |
| **Renewal** | Restoration III | cooldown 3500 GT (~35 turns) | Regenerating: heal 4% of max_HP per turn, 10 turns | self | needs the HoT tick seam (§6.3); rank III ⇒ not on a starting kit |
| **Smite** | Radiance I | 4 charges, recharge 700 GT (~1/7 turns) | 8–10 holy + stat bonus (Will) | line, range 5 | ignores AC **and** block; single target |
| **Blinding Flash** | Radiance II | cooldown 2000 GT (~20 turns) | Blinded (accuracy −30), duration 300 GT, potency 75 vs Will | area radius 1 at a point | reuses existing `Status_Blinded`; no cone system |
| **Consecrated Weapon** | Radiance III | cooldown 1500 GT (~15 turns) | +4 flat holy damage on the wielder's melee blows, 1000 GT (10 turns) | self | rank III ⇒ not starting |
| **Blessing** | Devotion I | cooldown 3000 GT (~30 turns) | +accuracy buff, 2000 GT (~20 turns); fear/curse resist declared but inert | self | starting skill; **excluded from measured bands** |

Ranks II–V of each family (Cleanse, Greater Mend, Overflowing Grace,
Sanctuary, Aegis Pulse, Hallowed Ground, Bulwark of Radiance, Vigil, Discern,
Consecrate, Miracle, Turn Undead, Sunburst) are **out of S5** (S6/S8/deferred).
They appear in the skill grants tables only as unreachable-in-S5 rows where the
S4 schema requires full rank tables — otherwise omit; do not stub behaviors.

Prototype cross-check (constants in `prototype_class_sim.py`, pass-4 values):
`cl_mend_rech=2500`, `cl_ward_rech=2000`, `cl_ward_base=8`, `cl_smite_rech=700`,
`cl_smite_lo=8`, `cl_smite_hi=10`, `cl_smite_range=5`, `flash cd=2000`,
`cl_cw_cd=1500`, `cw_bonus=4`, `cl_renew_cd=3500`. All agree with
`Balance Summary.md` rows 31–32. **Combat Formulas.md still carries the legacy
"Mend 40%" constant (its row 69 and worked example row 116); treat 35% as
current** (Balance Summary + class note + prototype agree on 35).

Class baseline data (Cleric.md + Items and Gear + prototype `E('Cleric',…)`):
HP = shared `hp_formula` `10 + 2*T + (L-1)*(3 + T/3)` (L3/T12 ⇒ 48);
AC 6 in a Brigandine set (resist slash 20 / pierce 15); mace 4–8 blunt,
Might-keyed, reach 1; kit: mace, Brigandine set, holy symbol, bandages, a
potion, small coin purse. Armor-load check 20 vs 2×Might ⇒ at threshold, 0%
speed penalty (Items and Gear row).

## 6. Mechanics: heals, wards, holy damage

### 6.1 Heal primitive

- New typed event `Healed { target, amount: i32 }` dispatched by the heal
  applicator; handlers.rs gains an applicator mirroring `TakeDamage`'s shape.
- **Clamp at max**: `hp = min(hp + amount, max_hp)`; discarded overflow is part
  of the reported amount semantics: the message reports *applied* heal, not
  requested. Amount ≥ 1 enforced by the caller formula (minimum 1).
- Negative healing does not exist: damage is never routed through `Healed`
  (Withering's "halve heals" hook is S8 and consumes the `Healed` seam later).
- `Derived.healing` becomes a computed stat (rules/stats.luau): the Will-factor
  percent used by heal formulas. Cache-based: read via `parts.Derived`, never
  recomputed per hit.

### 6.2 Ward absorb (Warded status)

- `Status_Warded`: duration 800 GT, instance `value` = absorb pool. Reuse of
  the persisted `StatusInstance.value` field means **no new save part** (§10).
- **Ordering (invariant)**: in the `TakeDamage` applicator, before the HP
  write: consume the live `Warded` pool first — reduce pool by `min(pool,
  amount)`, emit a typed `WardAbsorbed {target, absorbed, remaining}` subevent
  when absorbed > 0, carry the remainder into the HP subtraction. Then the
  `hp_floor` clamp applies to the HP result (§9). A fully absorbed hit still
  counts as a hit for block/reactive purposes? **Decision: yes** — ward is an
  HP-layer mechanism; hit/block/reactives resolve in the attack pipeline before
  damage application, unchanged.
- Pool exhaustion removes the instance (emit `StatusExpired`); re-cast while a
  live Warded exists refreshes duration and sets the pool to the new value.
- Native consumes the pool (invariant in Rust); scripts set the pool amount.

### 6.3 Renewal / HoT tick

- `Status_Regenerating`: duration 1000 GT, tick every 100 GT healing 4% of
  max_HP (≥1), clamped by §6.1, reported as a heal.
- Implementation of the reserved S3 §4.7 seam: a per-status `tick` GT interval
  field on the status blueprint; the scheduler's elapse path (which already
  decrements in deterministic order at absolute-GT boundaries) fires the tick
  heal when a tick boundary crosses. Deterministic: ticks land on GT
  multiples, not frame time.

### 6.4 Holy damage

- Smite deals `DamageType::Holy` via the existing `parts.Damage` path
  (`lo=8, hi=10, dtype="holy", stat="will"`, see §8.3 for the no-AC/no-block
  flag). Holy enters the existing per-type resist/threshold maps; goblins have
  zero holy resist/threshold, so it is plain damage here.
- **No undead/demon/shadow bonus** (S8). Message log labels the type "holy"
  (`DamageType::as_str`).

## 7. Effect ordering and invariants (complete list)

1. Within one ability use: legality → resource spend → wind-up (none for S5
   abilities; all are instant or self-buffs) → per-target resolution in
   targeting order: damage roll first (`combat` stream), then each `applies`
   status in declared order (`status` stream) — the existing
   `resolve.rs:439-486` loop, extended with the heal verb, unchanged shape.
2. On damage application: **ward absorbs before HP**; remainder subtracts HP;
   **`hp_floor` clamp applies after ward** (so a ward + Last Stand combination
   clamps to the floor, not to 0); death fires only if HP reaches 0.
3. Healing **clamps at max HP**; no overheal carryover (no temp-HP concept in
   S5 — Overflowing Grace is not built).
4. Statuses apply with the native potency roll
   `clamp(potency − resist_per_pt×(resist_stat−10) − resist_bonus, 5, 95)`
   (Blinded: resist_stat will). Durations are absolute-GT windows; Toughness
   shortening per S3 (Cleric statuses set `toughness_shortens` explicitly where
   intended; Warded/Regenerating are self-buffs — **not** Toughness-shortened).
5. Charges/cooldowns (`AbilityResources`), live status instances (including
   ward pools and HoT tick state) and progression **persist through save/load**
   (§10). Derived/AbilityEffective are recomputed on load, never persisted.
6. **Deterministic named RNG**: combat damage draws from the `combat` stream,
   status potency rolls from the `status` stream (`effects/types.rs:49,54`).
   No new streams for S5; heal amounts are integer-formula (no draws). Full
   ChaCha8 state round-trips through saves (`rng.rs:19-75`).
7. **No simulation state or invariant decisions in UI**: the shell renders a
   read-only `UiSnapshot` (charges/cooldown/ready flags, HP, status chips,
   ward pool readout as a chip with remaining value); legality/refusal stays in
   the sim (`ui/targeting.rs` preview is advisory only).
8. Wind-up: none of the S5 abilities telegraphs. The existing wind-up machinery
   is untouched.
9. Death/respawn: unchanged player blueprint policy; a Cleric killed while
   Warded/Regenerating behaves exactly like the Knight case (ward/DoT cannot
   resurrect — ward was consumed before HP; HoT does not tick post-death).

## 8. Targeting, range, area semantics

### 8.1 Target modes (existing `parts.Ability.target` shapes)

- Mend, Warding Light, Renewal, Consecrated Weapon, Blessing: `user`.
- Smite: `{line = {range = 5}}` — the existing line/range mode; range is
  Chebyshev with existing legality.
- Blinding Flash: `{area = {radius = 1}}` at a target point — the existing
  area mode; **radius 1 fixed**, no cone system.

### 8.2 Relation policy (new, small)

- Add an optional ability data field, e.g. `parts.TargetPolicy { relation =
  "self" | "friendly" | "hostile", self_ok = bool }`, read by `resolve.rs`'s
  legality check (`:172-180`) and evaluated through the existing
  `legal_targets_filtered` (`targeting.rs`). Default when absent = current
  hostile behavior (no existing content changes).
- S5 assignments: all Cleric abilities are `self` except Smite (hostile, range
  5) and Blinding Flash (hostile, area at point). The friendly value exists in
  the schema for S6+ but ships unused.

### 8.3 Smite "ignores AC and block"

The ability `Damage` path today always rolls hit vs AC-derived defense and can
be blocked. S5 adds a small data flag on `parts.Damage` (e.g. `ignores_ac =
true`) that, when set, (a) skips the AC/accuracy term in the hit computation —
the magic-strike semantics of the prototype's `strike(magic=True)` — and (b)
skips the physical-only block step (block is already physical-only in the S2
chain, so (b) is free; state it in the test). Crit/threshold/resist still
apply. No other content sets the flag in S5.

## 9. Prerequisite: Last Stand `hp_floor` is not applied (verified)

**Verified true.** The sole production HP clamp is
`h.hp = (h.hp - ev.amount).max(0)` in the native `TakeDamage` handler
(`crates/tessera/src/sim/handlers.rs:631`, Death dispatch `:633-643`). No
`hp_floor` call site exists outside its definition
(`effects/status.rs:218-224, 446-451`), re-export and tests. The existing
`knight_vanguard.rs` "last_stand_clamps_hp" assertion passes **vacuously** — it
relies on seeded goblin misses, and cannot detect the missing clamp. The doc
contract at `status.rs:218-219` ("Damage application clamps HP to this floor
while the status is live") is unimplemented.

**Prerequisite card (small, native + regression test, before any ward work):**
- In the `TakeDamage` applicator, read the live floor via
  `effects::hp_floor(ctx, target)` and clamp `hp = max(hp − amount, floor)`;
  gate Death so it fires only when HP would actually reach 0 below the live
  floor (`hp == floor > 0` stays alive). Attack legality's `hp > 0` check
  (`combat.rs:612-616`) needs no change.
- Regression tests: (a) force a guaranteed lethal hit on a Last Stand Knight →
  assert `hp == 1` and alive, Death not dispatched; (b) after expiry a lethal
  hit kills and Death dispatches once; (c) core unit test pinning the clamp
  semantics next to the status tests; (d) keep the existing seeded scenario
  green (Knight bands unchanged — this fix only moves outcomes when a kill
  would have gone through the floor).
- Every later builder card (ward ordering included) must not regress this test.

## 10. Class/skill ranks, progression, save/load

### 10.1 Class and skill data (pure data rows, existing schemas)

- `classes.toml`: `[Class_Cleric]` — Divine family label, core stats
  Will/Toughness, `discount_per_rank` for its four skills, kit rows
  (§5 baseline), starting skill set = Restoration I, Aegis I, Radiance I,
  **Devotion I** (`starting_skills` grant via the S4 path).
- `skills.toml`: `Skill_Restoration` (I Mend, III Renewal), `Skill_Aegis`
  (I Warding Light), `Skill_Radiance` (I mace-trained; II Blinding Flash; III
  Consecrated Weapon), `Skill_Devotion` (I Blessing). Rank costs 1/2/3/5/8 per
  S4; grants tables map rank → ability ids (rank II/IV/V rows contain
  S6/deferred entries only if the schema requires complete tables — prefer
  omitting; unstubbed).
- `races.toml`: existing races apply unchanged (Dwarf/Human/Elf per Cleric.md
  prose; Human +1 attr/+2 skill points). No new race.
- `teachers.toml`: add a Cleric teacher (town tier ⇒ max rank III) listing the
  four skills, so higher Blessing and all six abilities are reachable via the
  existing teacher/tome path (`train_rank`/`read_tome` console + UI seams in
  `progression_flow.rs`). Tomes cap rank 2 per S4 — the documented path for
  rank III+ is the teacher.
- Radiance I "mace trained": the untrained Accuracy penalty is a tuning knob
  (`combat.untrained.penalty` = 15; K['untrained']=15). Radiance I is modeled
  as a class-driven exemption for blunt weapons in melee resolution — a small
  script rule (or class data row consumed by `rules/stats.luau`), not native.
  The prototype carries it as `cl_trained=1`/`train_off=6`.

### 10.2 Progression budget updates (tied to S4 rules)

- Starting skill points 6 (+2 human) suffice for the four rank-I grants via
  class discount (`starting_skills` grants do not spend points — S4 rule;
  spending only starts at rank II).
- Band builds are **level 3**: per the prototype, rank-III abilities
  (Renewal, Consecrated Weapon) are stripped for level ≤ 2 builds and present
  at L3; L5 = L3 + 4 attribute points (Cleric: Will+2, Tough+2); L6 adds +1
  Will. Document these build recipes as fixture data (§11), not engine logic.

### 10.3 Save/load and migration

- No new persistent part kinds are introduced: ward pool = persisted
  `StatusInstance.value`; HoT tick state = status instance duration/tags;
  charges/cooldowns = `AbilityResources`; class/skills = whitelisted
  `Class/Skills` parts. **`SAVE_FORMAT_VERSION` stays 5** — no migration.
  If a builder finds a genuinely new persistent part is required, that card
  bumps to 6 with `UnsupportedVersion` fail-closed rejection and documents it
  here before merging (S4 policy: one bump per slice landing whitelisted
  parts; RenderTile-style round-trip regression required).
- Determinism across save/load: resume exercises the same `combat`/`status`
  streams; a round-trip test re-runs N turns and asserts identical event
  traces (existing pattern in `progression_save_roundtrip`/replay tests).

## 11. Balance metrics, fixtures and bands

Harness: extend the existing seeded batch sim (`sim_phase1/2.rs` +
`data/mods/tessera-campaign/campaign/sim/{scenarios,builds,zones}`) with Cleric
builds and a Cleric expert policy script (heal below ~50% HP, ward before
engagement, Smite at lowest-HP foe in range — the prototype bot's policy).
New metric channels in the per-run JSON: total heal applied, ward damage
absorbed, holy damage dealt.

**Measured bands (goblin scenarios only, morale off, the Balance Summary
ability set without Blessing, level-3 builds, pinned seed/run counts
documented in the fixture so results reproduce):**

| Scenario | Band | Source |
|---|---|---|
| 3 goblins, doorway | Cleric **90%+** | Balance Summary row 67 (prototype 100%) |
| 3 goblins, open | Cleric **50–85%** | row 69 (prototype 77%) |
| 2 goblins, open | Cleric **90%+** | row 70 (prototype 100%) |

- **Knight bands unchanged**: the existing Knight rows (100% doorway, 82% open,
  100% 2-open) must keep passing — the hp_floor fix (§9) and any S5 native
  seam may not shift them; assert it in CI.
- **Implementation record (post-fixture tuning):** the measured rows are now
  asserted inside these bands (no pinned 100% open-3): at seed 12345 / 100 runs
  Knight is 100% / 73% / 100% and Cleric is 96% / 75% / 100% for
  doorway-3 / open-3 / open-2. The encounter-behaviour fix (occupancy-aware
  raider path; no raider-on-raider bump attacks), the raider stat tuning, the
  full-kit policy timing, and the exact reproduction command
  (`cargo run -p tessera --example balance_table --quiet`) are recorded in
  [../balance-goblin-encounter.md](../balance-goblin-encounter.md).
- **Unmeasured/deferred bands (explicit):** Graveyard/undead and cult
  (Warden/Zealot/Bonecaller/Acolyte/Captain) scenarios — blocked on S8 holy
  bonus; Blessing-inclusive builds — unmeasured by decision 5; ranks IV–V;
  builds above level 6; terrain/holy ground (Combat Sim Spec staging phase 3);
  morale-on results (not bands).

## 12. Playable requirements and desktop acceptance

### 12.1 Native in-world UI (no egui)

- Character creation: class selection gains Cleric (existing generic
  `create_character` + creation UI menu in `ui/dialog.rs`/menus tests pattern);
  shows the Cleric kit and starting skills.
- Ability bar: the seven abilities appear with charges/recharge/cooldown
  readouts and digit-key bindings, exactly the S4b slot pattern; disabled
  state when on cooldown/empty.
- Overlays: HP bar (exists), **ward overlay** (a ward chip with remaining
  absorb value, driven by the Warded `StatusChip` + value), status chips
  (Blinded/Regenerating/etc.), all world-rendered/natively composed — no egui
  anywhere in the game surface; egui remains dev console/inspector.
- Message log reports: heals ("Mend restores 18 HP (3 wasted)" — applied +
  discarded), ward absorbs ("Warded absorbs 6 (2 remains)"), holy hits ("Smite
  hits Goblin for 9 holy"). Implement as new Subevent variants + templates in
  `player_log.rs`/`player_projection.rs` (new MessageKind label if needed).

### 12.2 Human-observable acceptance path (desktop)

1. New game → choose Cleric (+race) → spawn with mace, Brigandine set, holy
   symbol, bandages, potion; four rank-I/Devotion skills on the sheet.
2. HP bar shows the Cleric max HP (48 at L3/T12); mace attack works with no
   untrained penalty (Radiance I).
3. Keys: Mend restores HP up to max (message logged); Warding Light adds the
   ward chip with remaining absorb; goblin hit first drains the chip, not HP;
   Smite at range 5 lands holy damage ignoring a goblin's block/AC; Blinding
   Flash blinds adjacent enemies (accuracy −30 chips); Consecrated Weapon adds
   +4 holy to melee blows (message shows the bonus); Renewal ticks 4%/turn for
   10 turns; Blessing raises accuracy for ~20 turns.
4. Teacher/console: `train_rank`/`read_tome` path raises skills per §10.1
   (documented exact commands in the builder card).
5. Save → load: charges/cooldowns, ward pool and HoT state survive; resume is
   bit-identical in trace.

### 12.3 Headless regression trace

Crate example mirroring `knight_kit.rs`/`ability_resources_trace`:

```
cargo run -p tessera --example cleric_kit_trace
```

Expected output (asserted, seeded, deterministic): create Cleric → for each of
the seven abilities print `ability_id, charges/cooldown state before, event
outcome (Healed amount / ward pool set+absorbed / damage dealt with dtype /
status applied+duration)` → save → load → re-assert resources and live
statuses unchanged → final line `cleric_kit_trace: ok`. The example is also
wired into CI (`--headless` test list) so a broken Cleric seam fails fast.

### 12.4 Test inventory for builder cards

- `cleric_kit.rs` (per-ability end-to-end, mirror `knight_kit.rs`).
- Heal clamp unit test (overheal discarded); ward ordering test (absorb → HP →
  floor; exhaustion; refresh); HoT tick determinism test (absolute GT
  boundaries); Smite ignores-AC/no-block test; targeting-policy test (self-only
  refusals); save round-trip with live ward + HoT + charges; band fixtures
  (§11) + Knight-bands-unchanged assertion; hp_floor regression (§9).

## 13. Decomposition hint (small sequential builder cards, ~300–500 changed lines each)

Each card branches from `origin/main` after its prerequisite is merged; none
stacks on the spec branch. Suggested order:

1. **Last Stand `hp_floor` fix** (§9) — native + regression tests. Prerequisite
   for ward work.
2. **Heal + ward primitives** — `Healed` event/applicator, `Derived.healing`
   computation in `rules/stats.luau`, ward absorb seam + `WardAbsorbed`
   subevent, `Status_Warded` row. Native ordering invariant + unit tests.
3. **Cleric content data** — class/skills/teacher rows, kit items, `Status_
   Regenerating` + HoT tick seam, `AbilityEffective` ward/rank plumbing.
4. **Ability data + targeting/Smite semantics** — seven ability rows,
   `TargetPolicy` field + legality wiring, `ignores_ac` flag, area targeting
   confirm for Flash.
5. **UI wiring** — creation selection, ability-bar entries, ward overlay,
   message-log templates/subevents (no egui).
6. **Balance fixtures + `cleric_kit_trace`** — builds/policy/scenarios/band
   asserts, headless example, CI wiring, docs touch-ups.

Save-load verification rides cards 3–5 (round-trip tests). No card opens S6/S8
content.

## 14. Open items

None blocking product decisions at spec time: every number above is pinned from
the Balance Summary/prototype pass-4 set (the two legacy discrepancies —
Combat Formulas "Mend 40%" constant and the 3-goblin-open target-cell wording
in Combat Sim Spec §8 — are noted and resolved in favor of Balance Summary).
If moto wants different starting-kit contents or a different teacher tier,
that is a data tweak inside card 3, not a spec change.
