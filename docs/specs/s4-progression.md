# S4 spec: skills and progression — XP, levels, point costs, teachers, tomes, and character creation

**Status:** draft for review — every number below cites its source (design doc, prototype
line, or prior spec decision); nothing is invented. Where the design marks a value
placeholder or the sources disagree, the delta is recorded, not hidden.

**Scope boundary:** S4 delivers the progression *flow* on top of the S3 rank read:
XP and levels through the slice cap, skill-point budgets and rank purchase with
class discounts, teacher-stub rank caps, the tome flow, race/class presets, and
console-level character creation — all bounded to the slice's 15-skill catalog.
It does NOT author new skills or class content (Knight's four skills already ship
from S3; Cleric/Wizard/Rogue content is S5–S7), does not build the S4b graphical
UI (the human surface here is the M7 dev console and a headless harness), and does
not touch the combat or ability resolution paths except at the existing
`parts.Skills` dirty points.

## Verified source gate

Runtime-verified, not trusted from status:

- `origin/main` is `1d82b7b2c19602c9165a6b9e2a81f85f0ca0e155` ("docs: reconcile S3
  status and integration evidence (#77)") — the S3 completion marker. S3 is complete
  on `main`: the rank read (`parts.Skills`, `granted_rank`, per-rank scaling cache),
  the Knight's four skill blueprints with rank tables, save format version 4, and
  the phase-2 harness are all present at this commit.
- Board ↔ docs reconciliation: `docs/roadmap.md` S4 and `docs/architecture.md` §6/§8
  agree with the board. The roadmap S4 acceptance is the contract this spec maps:
  *"create a Knight, reach level 5, learn ranks II/III through a teacher stub, and
  verify deterministic budget totals; extend build fixtures for later classes."*
- Every repo file cited below is read at this commit; paths are preserved exactly.

## Cited sources

| Source | What it fixes for S4 |
|---|---|
| `docs/roadmap.md` S4 | authorized scope, subsystem boundary, acceptance, decomposition hint |
| `docs/architecture.md` §6/§8 | native/script ownership; milestones list |
| `docs/specs/s0-schema.md` §3/§4 | blueprint/kind-part model, tuning tables, naming |
| `docs/specs/s1-stats.md` §2/§4 | `Attributes`/`Level` parts, bounds, recompute, save pattern |
| `docs/specs/s2-combat.md` §3/§7 | event pipeline style, harness/build/run shape |
| `docs/specs/s3-abilities.md` §2.5/§6 | `parts.Skills` rank read, `rank_cost` is S4 data, skill/ability seams |
| `docs/s3-integration-verification.md` | shipped evidence the seams above are live |
| `Projects/Tessera/Specs/Slice Implementation Roadmap.md` S4 row | the vault-side scope statement |
| `Projects/Tessera/Design/Attributes and Levels.md` | XP curve, per-level grants, rank costs, discounts, study bonus, teacher caps, pacing decisions |
| `Projects/Tessera/Design/Character Progression.md` | two currencies, learning sources, class-as-discount, soft caps |
| `Projects/Tessera/Design/Classes and Skills.md` | the 15-skill slice list, 4 classes / 3 races, class skill + starting skills |
| `Projects/Tessera/Design/Classes/Knight.md` | Knight spread, class skill, starting kit |
| `Projects/Tessera/Design/Ability Scaling.md` | rank scaling model (S3-shipped), no level gates |
| `Projects/Tessera/Design/Quests and Village NPCs.md` §Teachers | teacher tiers (village II / town+guild III / master IV / rank V legendary), tomes teach I–II |
| `Projects/Tessera/Specs/Combat Formulas.md` | integer conventions, GT units, derived formulas |
| `Projects/Tessera/Specs/prototype_formula_sim.py` | `hp(T,L)`, `mod(x)`, `P` dict (combat keys only) |
| `Projects/Tessera/Specs/prototype_class_sim.py` | shared `hp_formula`/`K` dict, `to_level5`/`set_level` level model, level-3 builds |

Design decisions marked *decided* in those docs are treated as fixed. Explicit
placeholders and open questions are carried into §17 rather than silently chosen.

---

## 1. Decisions at a glance (the twelve S4 open questions)

| # | Question | Decision | One-line reason |
|---|---|---|---|
| Q1 | Where XP/points/level state lives | **One new native per-entity part `Progression`** (`{ xp, skill_points, attr_points, study_tenths }`); ranks stay in `parts.Skills` (S3), level in `parts.Level` (S1) | S1 already split `Level` from `Attributes` exactly so S4 could extend bookkeeping without restating five fields (s1 §2.1); ranks already have a read/scaling seam |
| Q2 | Who computes costs, discounts, unlock policy | **Luau `rules/progression.luau` over `Tuning_Progression`**; native validates every write fail-closed (points ≥ 0, rank ladder + bounds, level cap) | The roadmap boundary verbatim: "Luau progression rules over `Tuning_Progression` … Native owns points non-negativity and rank-cap invariants; scripts own discounts, unlock policy, and costs" |
| Q3 | What triggers level-up | **Native threshold check on the XP write**: crossing the next level's cost dispatches `LevelUp`; the grant schedule (points, attribute points, study bonus) is applied by the script handler from the tuning table | Timing and the level cap are invariants; the amounts are policy numbers (tuning), matching "core persistence and event bus for XP/LevelUp/SkillLearned" |
| Q4 | Where XP comes from in the slice | **A script `Death` observer awards kill XP** (placeholder formula, §17) plus a console `xp` grant for deterministic tests; quest/discovery XP is deferred to S9/S10 | Roadmap S4 has no quest systems; the design's XP sources are kills/quests/discoveries — the slice can only ship the first honestly |
| Q5 | Teacher model | **`Teacher_*` blueprints with `parts.Teacher = { tier, skills }`**; the tier→max-rank table lives in `Tuning_Progression` (village 2, town 3, master 4, legendary 5 — the decided pacing control); the slice ships one master-tier stub | The decided tier table (`Attributes and Levels.md` §Pacing, `Quests and Village NPCs.md` §Teachers); the slice has no town, so the rank-II/III acceptance runs against a master-tier stub |
| Q6 | Tome model | **`Tome_*` item blueprints with `parts.Tome = { teaches, rank, points }`**, applied by a console `read` command through the inventory; tomes teach rank ≤ II (decided) | "Tomes teach rank I-II" is decided; points-per-tome (design: +1..+2) is per-tome data with the shipped example flagged placeholder |
| Q7 | Character creation | **Console `create <class> [race] [attribute]`**: spawns the class preset creature blueprint, applies race attribute adjustments and skill-point bonus, sets the rank-I starting kit at level 1, initializes `Progression` | Class = starting kit + free skills + class skill (decided); the reference level-3 `Knight` build data must not move (S2/S3 fixtures depend on it) |
| Q8 | The shipped `rank_cost` disagrees with design | **S4's first builder card updates the four `Skill_*` blueprints to the decided cost curve 1/2/3/5/8** (19 per skill) | The shipped tables (1/2/3/4/5) are S0/S3 placeholders, explicitly "S4 data — present but unexercised" (s3 §6.2); the design's curve is decided 2026-10-18 |
| Q9 | Save schema | **`SAVE_FORMAT_VERSION` 4 → 5; `Progression` joins the whitelist; a v4 save loads as `UnsupportedVersion`** | The pre-release rejection pattern every slice milestone has used (s1, s2, s3); ranks/abilities/statuses are already persistent |
| Q10 | Determinism and replay | **No RNG anywhere in progression math**; build decisions are data on the build fixture and echoed in run output; a future roll-based teacher unlock must fork a named `progression` stream (reserved, unused) | Determinism rules (docs/determinism.md); "replay output must include build decisions" is a roadmap S4 requirement |
| Q11 | Human surface | **M7 console commands (`create`, `train`, `read`, `xp`, `spend`, extended `stats`) plus a headless progression harness**; inspector summary line gains the progression segment | S4b owns the real UI (owner decision); the console is the sanctioned input surface (s2 Q5 pattern), and the acceptance must be human-runnable now |
| Q12 | The 15-skill boundary | **The catalog ceiling is the 15-skill vertical-slice list**; S4 authors zero new skills (Knight's four exist); all budget math is computed from data and tested against the decided totals (19 undiscounted / 15 discounted per skill) | "Keep the slice's 15 skills bounded" (roadmap); class content lands with S5–S7 into the same math |

---

## 2. Progression state: parts and persistence

### 2.1 `parts.Progression` (new native part, s1 §2.1 style)

```rust
// crates/tessera-core/src/progression.rs (new module)
pub const PART_PROGRESSION: &str = "Progression";
pub const PART_TEACHER: &str = "Teacher";
pub const PART_RACE: &str = "Race";
pub const PART_CLASS: &str = "Class";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progression {
    pub xp: i64,            // clamped >= 0 at deserialize and at every write
    pub skill_points: i64,  // >= 0
    pub attr_points: i64,   // >= 0
    pub study_tenths: i64,  // fixed-point accumulator, >= 0; one level's worth is (Int-10) tenths, so it stays small (drained each level while >= 10)
}
```

- Registered via the existing kind/parts registry like every slice part; bounds are
  load-time invariants (negative values are serde load errors), the same failure
  style as `Attributes`/`Level` (s1 §2.1) and `Skills` ranks (s3 §2.5).
- **Defaults on `Actor`:** the abstract root gains a `parts.Progression = { xp = 0,
  skill_points = 0, attr_points = 0, study_tenths = 0 }` default so every entity
  carrying the part validates; only the player and created characters carry live
  values. Entities without `Progression` (goblins) simply never take the XP paths —
  the award policy skips them (an entity with no part is not a level-up candidate;
  this mirrors the S3 "no `Skills` part grants at rank 1" legacy rule).
- `Level` stays the level store: level-ups write `parts.Level.level` (clamped
  `[1, 20]` natively, s1 §2.1), and the write dispatches `RecomputeDerived`
  through the existing part-write seam (s1 §6), so HP/accuracy/dodge move with no
  new recompute machinery.

### 2.2 Reuse of the S3 rank read — nothing about `parts.Skills` changes

`parts.Skills` (s3 §2.5) stays the single learned-rank store: `rank ∈ [0, 5]`
(`MAX_RANK`), persistent, whitelisted, and the grant seam derives `granted_rank`
from `Skill.grants`. S4 only adds *writers* for it (purchase, tome, creation
preset) — readers are untouched, and a rank write flows through the existing
`RecomputeAbilities` dirty point so `AbilityEffective` scales with no new wiring
(s3 §2.4).

### 2.3 Whitelisting and version

- `Progression` gains a save hook in `save.rs::build_save_hooks` (flat four-field
  table, `typed_restore` round-trip) — the same shape as the `Skills` hook.
- `SAVE_FORMAT_VERSION` 4 → 5 (`save.rs` header docs gain the one-line changelog:
  4 → 5: `Progression` joins the whitelist as persistent build state).
- A v4 save restores as `UnsupportedVersion { found: 4, supported: 5 }`
  (pre-release, no shipped saves — the s2 §4.6 / s3 §6.2 decision pattern).
- **The RenderTile lesson does not apply here** but is checked anyway: the round
  trip must assert `Progression` AND the drawn/rendered state survive; the new
  round-trip test asserts XP, points, ranks, and `renderables()` (the M7
  regression's exact shape).

---

## 3. `Tuning_Progression` — the number source

A new tuning table (s0 §4 shape; typed, integer-only, script-readable via
`engine.tuning("Tuning_Progression")`, sweepable via the override layer without
touching content). `data/mods/tessera-campaign/blueprints/tuning-progression.toml`:

```toml
[Tuning_Progression]
parts.Tuning = { start_skill_points = 6, human_skill_point_bonus = 2,
                 points_per_level_early = 2, points_per_level_late = 3, late_level_start = 11,
                 xp_per_level_base = 100, level_cap = 20,
                 study_stat = 0, study_stat_floor = 10, study_tenths_per_point = 1,
                 attr_points_per_level = 1, attr_bonus_every = 4,
                 attr_soft_cap = 20, attr_soft_cap_cost = 2,
                 kill_xp_per_enemy_level = 50, grind_level_gap = 2, grind_xp_pct = 25,
                 min_rank_cost = 1, first_rank_refund = 1, tome_max_rank = 2,
                 teacher_tier_village = 2, teacher_tier_town = 3,
                 teacher_tier_master = 4, teacher_tier_legendary = 5 }
```

| Key | Value | Source / use |
|---|---|---|
| `start_skill_points` | 6 | **Decided** (pacing review 2026-10-18): "6 starting points (Human 8)" — `Attributes and Levels.md` §Skill points |
| `human_skill_point_bonus` | 2 | Decided race trait: "+2 starting skill points" — `Classes and Skills.md` race table |
| `points_per_level_early` / `late` / `late_level_start` | 2 / 3 / 11 | **Decided** (pacing review): "levels 2-10 at 2 points each (18), levels 11-20 at 3 each (30): 48" |
| `xp_per_level_base` | 100 | The decided XP curve `total(L) = 50*L*(L-1)`: level L→L+1 costs `100*L` (100·L = 50·(L+1)·L − 50·L·(L−1)); L2: 100, cumulative L5: 1000, L20: 19000 — `Attributes and Levels.md` §Levels |
| `level_cap` | 20 | Slice cap; the native `Level` part already clamps `[1, 20]` (s1 §2.1) — the tuning key makes the XP flow enforce the same bound fail-closed |
| `study_stat` / `floor` / `tenths_per_point` | intellect (enum 0) / 10 / 1 | **Decided** Intellect study bonus: "(Intellect − 10) / 10 extra skill points per level 2..20, accumulated in fixed-point tenths, none below Intellect 10" |
| `attr_points_per_level` / `attr_bonus_every` | 1 / 4 | **Decided**: "+1 attribute point (+1 extra on levels 4, 8, 12, 16, 20)" |
| `attr_soft_cap` / `attr_soft_cap_cost` | 20 / 2 | Decided soft cap: "attributes above 20 cost 2 points per step"; hard cap 30 is the native `Attributes` bound (s1 §2.1) |
| `kill_xp_per_enemy_level` / `grind_*` | 50 / 2 / 25 | **Placeholder** (flagged, §17): design says kill XP is "scaled by enemy level versus yours; kills much below your level give little" with anti-grind noted but no numbers anywhere |
| `min_rank_cost` | 1 | The class discount floor: "-1 point per rank … minimum 1" — `Attributes and Levels.md` |
| `first_rank_refund` | 1 | Decided breadth rule: "+1 on the first rank of each new skill learned" |
| `tome_max_rank` | 2 | **Decided**: "Tomes teach rank I-II" — `Quests and Village NPCs.md` §Teachers |
| `teacher_tier_*` | 2 / 3 / 4 / 5 | **Decided pacing control**: village II, towns/guilds III, masters IV, rank V legendary/quest — `Attributes and Levels.md` §Pacing, `Quests and Village NPCs.md` §Teachers |

Not in the table, on purpose:

- **Rank costs are skill data, not tuning.** `Skill.rank_cost` per s0 §3 is the
  per-rank price on each `Skill_*` blueprint; the decided curve is 1/2/3/5/8
  (cumulative 19). Q8 routes the shipped-data fix to builder card 1.
- **Class discounts are class data.** `parts.Class.discount_per_rank` (§7); the
  tuning key only bounds the floor (`min_rank_cost`).
- **No floats, ever:** the study bonus is the only fractional quantity and it is
  stored as integer tenths (Combat Formulas conventions; docs/determinism.md rule 5).

---

## 4. XP and levels

### 4.1 The `XP` event (mutator) and the native write applier

| Step | What | Owner | Notes |
|---|---|---|---|
| 1 | `XP { target, amount, source }` dispatched | caller (script `Death` observer, console `xp`) | `source` is a closed enum: `kill`, `console`, `quest` (reserved — nothing dispatches it before S10; tomes grant skill points, not XP, so there is no tome XP source) |
| 2 | native EARLY legality | native | target carries `Progression` and `Level` and is alive; `amount >= 0` and `source` known, else fail-closed cancel with no events |
| 3 | mutator chain NORMAL | script (`rules/progression.luau`) | the kill-XP anti-grind policy may reduce `amount` (§4.3); nothing in the slice raises it |
| 4 | native commit | native | `xp += amount` (bound-checked); then **while** `xp >= next_level_cost(level)` and `level < level_cap`: `level += 1`, fire step 5 (a single large grant — e.g. the console's `xp <id> 1000` at level 1 — crosses four thresholds and fires one `LevelUp` per level gained, each carrying its own old/new) |
| 5 | `LevelUp { target, old_level, new_level }` observer LATE | native fires | once per level gained; the script grant-schedule handler runs per crossing |
| 6 | grant schedule | script handler on `LevelUp` | applies the §4.2 schedule through the whitelisted `set_part` pending-action path; writes dispatch `RecomputeDerived` via the existing seams |

`next_level_cost(level) = xp_per_level_base * level` — the exact inverse of the
decided cumulative curve (§3 table row). Level-ups stop at `level_cap`; surplus XP
accumulates (`xp` is unbounded above, the *level* is capped).

### 4.2 The level-up grant schedule (script-computed, from tuning)

At `LevelUp` from level `L` to `L+1` (both ≤ `level_cap`):

```
skill_points += points_per_level_early     if L+1 <= 10   (i.e. L+1 < late_level_start)
             += points_per_level_late      if L+1 >= late_level_start
attr_points += attr_points_per_level
            + (1 if (L+1) % attr_bonus_every == 0 else 0)
study_tenths += (intellect - study_stat_floor) * study_tenths_per_point   if intellect > floor
while study_tenths >= 10: skill_points += 1; study_tenths -= 10
```

- The intellect read is the entity's live `Attributes.intellect` — so spending
  attribute points on Intellect raises future study accrual (the design's intent:
  "extra skill points over time").
- Nothing here heals or damages: HP moves only through the `RecomputeDerived`
  max-HP recompute (the s1 §4.2 `hp` formula; current HP is clamped up to the new
  max — a level-up never reduces current HP, and the S1 clamp invariant covers it).
- The s1 §10 note "future S4 level-up heal policy composes on top" stays *not
  built*: no level-up heal exists in the design docs; recorded as out of scope.

### 4.3 Kill XP (placeholder policy, §17)

`rules/progression.luau` installs a LATE `Death` observer: when a `Death` target
was killed by an actor carrying `Progression` (the attribution is the `Death`
payload's source, already carried since M3), the killer gains:

```
amount = kill_xp_per_enemy_level * enemy_level
if player_level - enemy_level >= grind_level_gap: amount = amount * grind_xp_pct // 100
```

- The formula is a **placeholder** — the design's anti-grind note has no numbers;
  §17 carries it as an owner-tuning question. The structure (per-enemy-level,
  gap-diminished) is what the design sentence fixes.
- Kills by non-player actors award nothing (the observer checks the killer's
  `Progression` presence — the same part-presence gate as §2.1).

---

## 5. Skill points, costs, and rank purchase

### 5.1 The cost function (script)

```
cost(entity, skill, rank) = max(min_rank_cost, rank_cost[skill][rank] - discount)
rank_cost[skill][rank]    = the skill blueprint's declared cost to REACH that rank
discount                  = parts.Class.discount_per_rank  if skill ∈ parts.Class.skills
                          = 0                               otherwise
```

- `rank_cost` is the *per-rank* price of the entry with `{ rank = R }` (kinds.rs
  semantics: "reaching `rank` costs `cost` points"), so I→II costs the rank-2
  entry, not a cumulative sum. The shipped blueprints already declare per-rank
  entries; only their values change (Q8).
- The script reads `rank_cost` through a new `engine.skill(skill_id)` host binding
  (the `engine.ability(ability_id)` pattern, s3 §2.4), so the cost curve stays
  content data and survives hot reload.
- Worked: Knight's own skills rank II costs `2 − 1 = 1`, rank III `3 − 1 = 2`,
  rank IV `5 − 1 = 4`, rank V `8 − 1 = 7` → full ladder 1+1+2+4+7 = **15**
  (exactly the design's discounted total); an off-class skill pays 1/2/3/5/8 = 19.

### 5.2 The purchase path (console `train`)

```
train <skill_id> <teacher_id>
```

| Step | Check | Owner | Failure behavior |
|---|---|---|---|
| 1 | skill blueprint exists and carries `parts.Skill` | native console parse | usage error naming the id (s0 §8 content-identity style) |
| 2 | teacher blueprint exists, carries `parts.Teacher`, and `skills` lists the skill | script unlock policy | refusal message naming the teacher |
| 3 | `next_rank = skills.rank(skill) + 1`; `next_rank <= teacher_tier_<tier>` (the teacher's tier cap from tuning) | script unlock policy | refusal naming the cap ("the master teaches up to rank IV") |
| 4 | `next_rank <= MAX_RANK` and (next_rank == 1 or the previous rank is owned) — the rank ladder | **native invariant** | fail-closed (cannot be talked past by a script) |
| 5 | `cost = max(min_rank_cost, rank_cost − discount)`; `first_rank_refund` if `next_rank == 1` and the skill was unlearned (net cost `cost − first_rank_refund`) | script | — |
| 6 | native apply: `skill_points −= net_cost` with the **points ≥ 0 invariant**; `Skills.ranks[skill] = next_rank`; deduct then dispatch | native | refusal when the balance would go negative — the invariant is enforced on the commit, not promised by the script |
| 7 | dispatch `SkillLearned { target, skill, rank, source: teacher\|tome\|creation }` | native | — |

### 5.3 The `SkillLearned` commit seam (reuses the S3 grant machinery)

On a successful rank write, the native applier, in this order:

1. **Grant-seam diff:** every `Skill.grants` entry with `rank <= new_rank` whose
   ability is not already owned gets its resource pool stamped via the existing
   `grant_ability_resources` (world.rs spawn seam, now callable on the live
   entity) and joins `parts.Abilities.list` in declared order. Learning Blade
   III therefore stamps `Ability_SweepingCut`'s pool full, at
   `granted_rank = 3` — the S3 scaling steps count from the granting rank with
   zero new code.
2. **`RecomputeAbilities` dispatch** (the existing `Skills` dirty point) so
   `AbilityEffective` picks up the new rank steps (s3 §2.4).
3. **`SkillLearned` dispatch** for observers/logging.

Nothing here touches the combat or scheduler paths; the hot loops keep reading
their caches.

### 5.4 The teacher stub

```toml
# data/mods/tessera-campaign/blueprints/teachers.toml
[Teacher]
parts.Teacher = { name = "Teacher", tier = "village", skills = [] }

[Teacher_MasterBlade]
inherits = "Teacher"
parts.Render = { tile = "npc.teacher" }
parts.Teacher = { name = "Blade Master", tier = "master", skills = ["Skill_Blade"] }
```

- `tier` is validated against the closed set `{ village, town, master, legendary }`
  (unknown tier = load error — closed-vocabulary style, s0 §8); `skills` entries
  must be existing `Skill_*` ids (content identity).
- **The slice ships exactly this one stub** (a master-tier Blade teacher, cap IV,
  one skill) because the slice has no town (`Quests and Village NPCs.md`:
  "In the slice there is no town: the cave's or the ruins' rare teacher is a
  master (up to IV) for one specific skill"). Rank II *and* III for the
  acceptance both come from this stub, inside its cap.
- **No gold, no adjacency, no reputation in S4.** Gold is not an engine state yet;
  the decided teacher contract is "gold plus an unlock condition" — both land
  with S10 (shops/reputation/village roles). Recorded in §17, not silently dropped.
- The stub teacher is spawned by the devtools (`spawn Teacher_MasterBlade`), not
  by the demo zones — placement is S10 work.

---

## 6. Tomes

```toml
# data/mods/tessera-campaign/blueprints/campaign-items.toml (append)
[Tome_Basics]
inherits = "Item"
parts.Item = { name = "Tome of Basics", slot = "misc", weight = 1, price = 25 }
parts.Tome = { teaches = "", rank = 0, points = 2 }
```

- `parts.Tome = { teaches: Skill_* id or "", rank, points }`: a tome with a
  `teaches` skill teaches that skill's rank (≤ `tome_max_rank`, load error
  otherwise — the decided "tomes teach rank I-II"); a tome with `points > 0`
  grants skill points. Both fields are optional in effect (an empty `teaches` is
  a pure point tome).
- **Flow (console `read <tome_item_id>`):** the item must be in the player's
  `Inventory` (the S2 part); the script computes the effects (rank grant through
  the §5.2 checks with `source: tome` and no teacher — the tome *is* the
  teacher, capped by `tome_max_rank`; points grant), the native applier commits
  (points ≥ 0 is never at risk on a grant; the rank ladder invariant applies).
- **Consumption: the tome is consumed on read** (removed from the inventory) —
  flagged placeholder in §17 (the design docs never state it).
- The slice ships one example (`Tome_Basics`, points 2 — design says tomes are
  "+1 to +2 each"; the schema exercises both fields, the second content item is
  an owner call). Acquisition in real play is exploration/loot (S8/S9); the
  harness path is `give Tome_Basics` then `read Tome_Basics`.

---

## 7. Classes, races, and character creation

### 7.1 Data: `parts.Class` on the existing class presets, new `Race_*` blueprints

```toml
# appended to data/mods/tessera-campaign/blueprints/classes.toml
[Knight]
# ... existing build data unchanged (the S2/S3 reference build) ...
parts.Class = { name = "Knight", class_skill = "Skill_Chivalry",
                skills = ["Skill_Blade", "Skill_ShieldCraft", "Skill_Bulwark"],
                discount_per_rank = 1 }

# data/mods/tessera-campaign/blueprints/races.toml (new file)
[Race]
parts.Race = { name = "Race", attribute_adjustments = {}, skill_points_bonus = 0, traits = [] }

[Race_Human]
inherits = "Race"
parts.Race = { name = "Human", attribute_adjustments = {}, skill_points_bonus = 2, traits = [] }

[Race_Elf]
inherits = "Race"
parts.Race = { name = "Elf", attribute_adjustments = { agility = 2, toughness = -1 },
               skill_points_bonus = 0, traits = ["keen_sight", "forest_born"] }

[Race_Dwarf]
inherits = "Race"
parts.Race = { name = "Dwarf", attribute_adjustments = { toughness = 2, agility = -1 },
               skill_points_bonus = 0, traits = ["fire_resist", "poison_resist"] }
```

- All numbers verbatim from `Classes and Skills.md` / `Attributes and Levels.md`
  (decided 2026-10-18). `attribute_adjustments` keys are validated against the
  native `AttributeName` enum (s1 §2.1); `traits` are **data-only** in S4 (the
  sensory/resist effects are S8/S9 content — the list exists so the data is
  honest, and a load pass validates ids against a closed trait vocabulary).
- The class preset's `skills` are the starting skills (rank I at creation); the
  `class_skill` is the built-in extra (Knight: Chivalry, decided option B).
- Cleric/Wizard/Rogue class blueprints are **not authored here** (S5–S7); the
  schema and creation path accept any blueprint carrying `parts.Class`.

### 7.2 The `create` command

```
create <class_id> [race_id] [attribute]
```

Semantics (all steps native composition from data; no script calls, so a created
character is byte-identical across runs):

1. Resolve `class_id` to a blueprint carrying `parts.Class` (unknown or missing
   part = usage error). Race defaults to Human when omitted.
2. Despawn the current player entity (the M6/M7 replacement semantics — the
   respawn/scheduler owner bookkeeping already handles a changed player id).
3. Spawn the class blueprint at the zone start tile (the existing
   `zone.spawns.start` placement path, falling back to the nearest free walkable
   tile — the M6 rule).
4. Apply the race preset: add each `attribute_adjustments` entry to the spawned
   `Attributes` (result re-clamped to `[1, 30]`; a clamp at creation is a
   reported build decision, not a silent fix — the class spreads plus race
   adjustments all stay inside bounds by construction).
5. **Human's "+1 to one attribute of choice":** the third argument names it
   (`create Knight Human might`). Omitted third argument → the choice point is
   **required** for Human and the command is rejected with usage help; §17
   records the ergonomics question. Non-Human races reject a third argument.
6. Apply the creation preset to the spawned entity:
   - `Level = { level = 1 }`, `Health` recomputed to full at the new max (the
     authored level-3 HP on the class blueprint is the *reference build's* value,
     not a creation product — a created level-1 Knight has `hp(13, 1) = 36`).
   - `Skills = { ranks = { <class_skill> = 1, <each skills entry> = 1 } }` — the
     free rank-I starting kit (decided: "Starting skills: Blade, Shield Craft,
     Bulwark (rank I each) plus the class skill Chivalry (rank I)").
   - `parts.Abilities` re-stamped from the rank-I grant tables through the §5.3
     seam (the same code path purchase uses, so a created Knight has exactly the
     rank-I kit: Swordsmanship, Riposte, Shield Training, Shield Bash, Armor
     Training, Stand Fast, Challenge — 7 abilities, asserted in a test).
   - `Progression = { xp = 0, skill_points = start + race bonus, attr_points = 0,
     study_tenths = 0 }` → a Human Knight starts with **8** points, others **6**.
   - `attr_points = 0` at creation: the 55-point class spread is the *class* data
     (decided); the per-level points accrue from level 2.
7. Dispatch `SkillLearned` per granted rank-I skill (`source: creation`) so the
   event log shows the starting kit; no `XP`/`LevelUp` (level 1 is not a
   crossing).
8. Echo a creation summary line (class, race, attributes, starting points,
   starting kit) — the transcript record of the build decision.

**The `Knight` blueprint's level-3 reference data is untouched** (Q7): the sim
builds (`knight_human_lv3`, `knight_vanguard_lv3`) keep spawning their fixture
unchanged; creation is a *runtime* composition over the blueprint, and the two
states coexist (a fixture Knight and a created Knight in the same library).

### 7.3 Spending attribute points (console `spend`)

```
spend <attribute>
```

- Player-owned decision (the design's per-level attribute investment). Native:
  validate `attr_points >= step_cost` where `step_cost = attr_soft_cap_cost` when
  the *current* value is already ≥ `attr_soft_cap`, else 1; then write the
  attribute (re-clamped, the write dispatches `RecomputeDerived` through the
  existing part-write seam) and decrement `attr_points`.
- Refunds/respec do not exist (§17, design-open).

---

## 8. Console and inspector surface (the human-runnable path)

All commands live in the M7 dev console (`crates/tessera/src/devtools/console.rs`,
the s2 §4.5 / s3 §9.3 command pattern), with usage errors printed to the
transcript, and are covered by the devtools-visibility test file.

| Command | Effect | Observable output |
|---|---|---|
| `create <class> [race] [attribute]` | §7.2 | summary line: class, race, final attribute spread, starting points, the 7-ability rank-I kit |
| `train <skill> <teacher>` | §5.2 | success line with rank, cost, remaining points; or the refusal reason (cap / not taught / unaffordable) |
| `read <tome>` | §6 | granted points / taught rank; the tome leaves the inventory |
| `xp <id> <n>` | the §4 native XP path with `source: console` | new XP total and, on a crossing, the level-up grant summary |
| `spend <attribute>` | §7.3 | new attribute value, points left |
| `stats <id>` (extended) | the s1 read-only pattern | adds a progression segment: `level, xp/next (a/b), skill points, attr points, ranks: Blade II, Shield Craft III …` |
| `progression` | new: the full budget table | per-skill rows: owned rank, next-rank cost with discount, teacher/tome caps — the transparency the design's "player sees the numbers" pillar wants |

- The inspector's summary line gains the same one-line progression segment
  (read-only; no write path — the s1 §7 read-only-by-construction rule).
- **No egui beyond the existing dev console.** The S4b native-overlay rule is
  untouched: nothing here renders game UI.
- Console `help` gains the six commands (README's controls note stays accurate —
  console commands are documented in `help`, and no keybinds change).

---

## 9. Events (complete list, exact payloads)

| Event | Kind | Payload | Fired by | Notes |
|---|---|---|---|---|
| `XP` | mutator chain | `{ target, amount, source }` | script `Death` observer, console `xp`, (tome/quest reserved) | EARLY native legality (alive, has `Progression`, `amount >= 0`, known source); NORMAL script policy may reduce; native commit + threshold check |
| `LevelUp` | observer LATE | `{ target, old_level, new_level }` | native, on crossing | one per crossing; the script grant-schedule handler runs here; `Level` write dispatches `RecomputeDerived` |
| `SkillLearned` | observer LATE | `{ target, skill, rank, source }` | native, after the rank commit | `source ∈ { teacher, tome, creation }`; fires after the grant-seam diff and `RecomputeAbilities` so observers see the settled ability state |

Ordering follows the M3 bus rules exactly (mutators before observers,
`(priority, seq)`; observers cannot cancel). The three events are new `Event`
impls in the existing `events.rs` table — no new dispatch machinery.

---

## 10. The native/script boundary (explicit)

| Owned by | Elements |
|---|---|
| **Native** (`tessera-core`, console plumbing in the devtools) | `Progression`/`Teacher`/`Race`/`Class` parts + load validation; the `XP`/`LevelUp`/`SkillLearned` events; the XP commit + level-threshold check + level cap; points non-negativity; the rank ladder + `MAX_RANK` bounds; the grant-seam diff and `RecomputeAbilities` dispatch on rank writes; save hooks + version; tuning access; the `create`/`spend` compositions (pure data composition); the console command grammar |
| **Script** (`rules/progression.luau`, campaign or base rules dir) | kill-XP award policy + anti-grind (§4.3); any `XP` amount adjustment; purchase cost computation (rank_cost read + class discount + first-rank refund); teacher/unlock policy (offers skill, tier cap); the level-up grant schedule; the study-bonus accumulation; the tome effect application |

- **No script calls in native hot loops** (architecture §6): progression runs on
  the event bus and console paths only; the attack pipeline, scheduler, and
  status elapse loops are untouched and keep reading caches (`Derived`,
  `AbilityEffective`).
- The script's part writes go through the whitelisted pending-action path
  (the M4 mechanism), so every write lands in the native validators — a script
  cannot write a negative balance any more than the console can.
- Script failures fail closed: a broken progression script leaves the parts
  unchanged and logs the error (the s1 fail-closed spawn rule's runtime twin);
  the level *cap* and points *bounds* still hold because they are enforced on
  the commit path, not in the script.

---

## 11. Save schema and migration

- Version 4 → 5 (§2.3). Whitelist after S4: `Position, Health, ActorEnergy,
  Attributes, Level, Bonuses, Equipment, Inventory, StatusEffects,
  AbilityResources, Skills, Progression` (the S3 list plus `Progression`).
- A v4 save: `UnsupportedVersion { found: 4, supported: 5 }` — no migration,
  pre-release (the s1/s2/s3 pattern, unchanged).
- Round-trip determinism: a save taken between two purchases restores to the
  exact same next-purchase result (the save-aware regression covers
  save → load → train the same rank → identical state; the S3 save-mid-wind-up
  precedent, now for progression).

---

## 12. Determinism and replay

- **No RNG in progression math.** Cost, thresholds, grants, study accrual: pure
  integer functions. The only nondeterminism a progression run could see is
  *which* kills happen, which is the combat sim's own seeded business (the named
  `combat` stream, s2 §5).
- **Build decisions in replay output** (roadmap requirement): the sim build TOML
  gains an optional `[build.progression]` section:

  ```toml
  # data/mods/tessera-campaign/sim/builds/knight_dwarf_lv5.toml (card 3)
  [build]
  id = "knight_dwarf_lv5"
  blueprint = "Knight"
  policy = "sim/policies/knight_expert.luau"
  [build.progression]
  race = "Race_Dwarf"
  ranks = { Skill_Blade = 3, Skill_ShieldCraft = 3, Skill_Bulwark = 1, Skill_Chivalry = 2 }
  spent = [ ["Skill_Blade", 2], ["Skill_Blade", 3], ["Skill_ShieldCraft", 2], ["Skill_ShieldCraft", 3] ]
  ```

  The runner applies the preset through the same §7.2 composition (spawn → race
  adjustments → kit → points) **before** turn 0, and the JSON report echoes
  `build.progression` verbatim beside the seed — a run is a pure function of
  (seed, scenario, build, content) with the build now carrying the progression
  state (sim_run.rs's determinism contract, unchanged and now stronger).
- **Reserved named stream:** a future teacher unlock that rolls (the design's
  "test" condition) must `fork("progression")` — recorded here so the stream name
  is fixed before anything uses it. Nothing in S4 rolls.

---

## 13. The 15-skill boundary

- The vertical-slice catalog is the 15-skill table in `Classes and Skills.md`
  (Blade, Twin Blades, Shield Craft, Bulwark, Evasion, Pyromancy, Cryomancy,
  Restoration, Spellcraft, Radiance, Aegis, Shadowcraft, Trickery, Survival,
  Lore). **S4 authors zero of them**: the four Knight skills exist from S3, and
  S5–S7 author the rest into the same data shape.
- The boundary is enforced three ways:
  1. the schema (`parts.Skill`/`parts.Class`) is generic — no Knight-only
     fields — so later classes are pure data;
  2. the budget test computes totals *from data* and pins the decided totals
     (§14), so an 11th skill appearing changes a test, not a hidden constant;
  3. the catalog count test pins `Skill_*` blueprint count == 4 for this
     milestone's content set (the guard-style fail-loud check).
- Off-class learning is a *purchased-rank* question, not a schema one: any
  character may learn any skill at the undiscounted price (the design's
  "class as a discount, not a wall"); the harness proves it once (a Knight
  buying a non-Knight skill at full price — schema-wise trivial since no other
  skills exist yet, so the test uses a synthetic `Skill_TestOff` in the test's
  own content fixture, never shipped data).

---

## 14. Worked example: the level-5 Knight acceptance (deterministic budget totals)

The roadmap acceptance, with every number derived above (all integer, all cited):

| Step | State |
|---|---|
| `create Knight Human might` | Level 1, Might 15 (14+1), Agility 9, Toughness 13, Will 8, Intellect 11; HP 36 (`hp(13,1)`); rank I × 4 skills (Blade, Shield Craft, Bulwark, Chivalry); 7 abilities; **8 skill points** (6 + Human 2) |
| XP to level 5 | cumulative `100·(1+2+3+4)` = **1000** (§3 curve) |
| Level-up grants, levels 2–5 | skill points `2×4` = **8**; attr points `1×4 + 1` (the level-4 extra) = **5**; study: `(11−10) tenths × 4 levels` = 4 tenths → **0 whole points** |
| Budget at level 5 | **16 skill points** (8 + 8), 0 XP surplus at exactly 1000 |
| `train Skill_Blade Teacher_MasterBlade` ×2 (ranks II, III) | costs `1 + 2` = 3 (discounted); rank III grants `Ability_SweepingCut`, pool stamped, `AbilityEffective` steps from rank 3 |
| Same for Shield Craft, Bulwark, Chivalry to rank III | `3` per skill × 4 skills = **12 spent** |
| Totals (the deterministic assertion) | **16 available, 12 spent, 4 remaining**; ranks II/III inside the master-tier cap IV; HP at L5 = `hp(13,5)` = **64**; accuracy/dodge gained `+4` via the existing `level_bonus` term |
| Attribute spending (owner choice, recorded) | 5 attr points banked; e.g. `spend toughness ×2, spend might ×3` → T 15, M 18 → HP `hp(15,5)` = 72 — each spend a replay-recorded build decision |

The prototype cross-check (§15) reconciles the same character against
`prototype_class_sim.py`'s `to_level5`/`set_level` model.

---

## 15. Prototype cross-check (both `.py` files, read in full)

| Concept | `prototype_formula_sim.py` | `prototype_class_sim.py` | S4 adopts |
|---|---|---|---|
| HP formula | `hp(T,L) = 10+2*T+(L-1)*(3+T//3)` | `hp_formula(T,L)` — identical expression | already native (s1 §4.2); S4 only triggers it via `RecomputeDerived` on level/attribute writes |
| `P`/`K` dicts | `P = dict(base=50, ac_factor=2, ac_cap=30, speed_slope=2)` — combat only | `K` — combat/status keys only (`status_per_pt=2`, `heal_will_pct=3`) | **no progression keys exist in either prototype**; `Tuning_Progression` is sourced from the design docs alone (§3), and this absence is itself recorded |
| Level-5 model | — | `to_level5`: "level 3 build + 4 attribute points + level 5 HP/accuracy/dodge; no extra abilities (conservative)"; `LV5 = {knight: M+2, T+2, …}`; `p.L=5; maxhp=hp_formula(T,5)`; knight `block = 15+(M-10)` | partially: the design schedule gives **3** attr points from L3→L5 (L4: 1+1 extra, L5: 1), not the prototype's 4 — **delta recorded, design governs**; the prototype's "no extra abilities at 5" conservatism matches the teacher-cap reality (rank III+ content exists but the *ability set* only grows with ranks) |
| Low-level model | — | `set_level(plvl≤2)`: rank III abilities disabled "teacher cap II" | the prototype explicitly encodes teacher gating — S4 makes it real (`Teacher.tier` caps); the prototype's tier-2 cap matches the village tier, the acceptance's rank III needs the master tier (§5.4) |
| Level-3 budget note | — | `# classes (level 3 builds, 14 skill points)` | **stale comment**: the pre-review budget; the revised pacing gives level 3 `6 + 2×2 = 10` points. Cross-check: the reference Knight's ranks (II/III/I/II) cost `2+4+1+2 = 9` discounted (Blade II 1+1, ShieldCraft III 1+1+2, Bulwark I 1, Chivalry II 1+1) — **affordable under the revised budget with 1 point left** ✓ (the shipped build data stays valid; the comment's number is superseded) |
| `T` dict | — | combat/ability tuning only (`kn_*`, `gob_*`, `cl_*`, `wz_*`, `rg_*`) | no progression keys; S4's tuning is new (§3), constants all from `Attributes and Levels.md` |
| Rank costs | — | absent | both prototypes are silent; the design's 1/2/3/5/8 (decided) is the sole source — Q8 |

**Recorded, not adopted:** the prototype's `to_level5` attribute-point count
(§ above), its inline `block` recompute (S2's derived `block` already covers it),
and `set_level`'s hard-coded ability disabling (S4's caps are data-driven teacher
tier checks, not per-build hacks).

---

## 16. Acceptance: tests, harness, and the runnable path

### 16.1 Unit and integration tests

| Artifact | What it proves |
|---|---|
| `crates/tessera-core/tests/progression_parts.rs` | `Progression` bounds fail-closed; `Teacher` tier/skill-id validation; `Race` attribute-key enum validation; `Class` part round-trip; tuning table parses with all §3 keys |
| `crates/tessera/tests/progression_flow.rs` | XP event legality (dead target, negative amount, unknown source cancel); threshold crossing fires exactly one `LevelUp` at each of L2..L5 with the exact §14 grant schedule (points 8, attr 5, study tenths 4); cap at 20; kill-XP observer awards `50 * level` and the grind diminution at gap ≥ 2; the Intellect-spend → study-accrual feedback |
| `crates/tessera/tests/progression_purchase.rs` | cost function: discounted Knight ladder (1/1/2/4/7), undiscounted off-class (1/2/3/5/8); refusal paths (cap, not taught, unaffordable, ladder gap) each leave state untouched; the §5.3 seam: learning Blade III stamps `Ability_SweepingCut` full at `granted_rank = 3` and `AbilityEffective` carries the rank steps; first-rank refund on a new skill |
| `crates/tessera/tests/progression_creation.rs` | `create Knight Human might` produces exactly the §14 creation row (attributes, HP 36, 8 points, the 7 rank-I abilities, `SkillLearned × 4`); Dwarf/Elf adjustments; the reference `Knight` blueprint data byte-unchanged (fixture/non-fixture coexistence) |
| `crates/tessera/tests/progression_save_roundtrip.rs` | save/load ⇒ identical `Progression`/`Skills`/`Level` + `renderables()` intact (the M7 lesson); caches rebuilt equal; v4 rejected; save → load → same train → identical result |
| `crates/tessera/tests/progression_budget.rs` | **the deterministic budget totals**: the §14 table asserted end-to-end through the public flow (create → xp 1000 → four trains) — 16/12/4; the 15-skill catalog totals (19 / 15 discounted) computed from data; `Skill_*` count == 4 |
| `crates/tessera/tests/tome_flow.rs` | `read` consumes the tome; points grant; teach-rank path respects `tome_max_rank` (a rank-3 teaching tome is a load error) |

### 16.2 The human-runnable path (this milestone's demo surface — console, NOT S4b)

Setup: build and run the desktop demo (`cargo run -p tessera`), open the dev
console, then:

```
help                        # lists the six new commands
create Knight Human might   # → summary: L1, M15/A9/T13/W8/I11, HP 36, 8 points, 7-ability kit
xp <player-id> 1000         # → XP 1000, four LevelUp crossings: 16 points, 5 attr points, HP 64
stats <player-id>           # → the progression segment: level 5, xp 1000/next 500 (capped display), ranks I×4
spawn Teacher_MasterBlade   # → the stub teacher entity
train Skill_Blade Teacher_MasterBlade    ×2   # → ranks II, III, 3 points spent, Sweeping Cut granted
train Skill_ShieldCraft Teacher_MasterBlade ×2
train Skill_Bulwark Teacher_MasterBlade ×2
train Skill_Chivalry Teacher_MasterBlade ×2
progression                 # → the budget table: 16 available, 12 spent, 4 remaining
give Tome_Basics            # → the tome joins the inventory
read Tome_Basics            # → +2 points (consumed)
save progression-check / load progression-check   # → state identical after the round trip
```

Expected observable outcomes: each command's transcript line matches §8's table;
after the full sequence the totals equal the §14 deterministic row exactly; a
`stats` read after `load` matches the pre-save read byte for byte.

Headless twin: `cargo test -p tessera --test progression_budget` runs the same
sequence through the public API with the §14 assertions — the human path and the
test share one code path (the console is a thin caller).

Sim extension (card 3): `knight_dwarf_lv5.toml` (§12) runs the existing doorway
scenario at level 5 with the purchased ranks; the report echoes the progression
section; **no new band is asserted** — the level-5 row is recorded for owner
review (the bands are S2/S3 approvals; a level-5 band needs a design decision,
§17).

---

## 17. Open questions, placeholders, and out of scope

**Placeholders (named knobs, swept later, never silent constants):**

1. **Kill-XP numbers** (`kill_xp_per_enemy_level`, `grind_*`): the design's
   anti-grind sentence has no numbers anywhere; §4.3's structure is the design
   sentence made concrete. Owner tuning after the harness runs.
2. **Tome consumption + points range**: read-consumes and `points = 2` are
   flagged (design: "+1 to +2 each", no consumption rule).
3. **`Tome_Basics` content** (name/price) is stub content for the flow.

**Open questions for Jeff (recorded, not blockers):**

4. **Human attribute-choice ergonomics** (§7.2): the spec requires the explicit
   third argument; a default (Might) or an interactive pick is an owner call.
5. **Teacher gold + unlock conditions**: decided design, but S4's stub is
   point-cost-only — gold payment, reputation/favor gates, and teacher placement
   are S10 deliverables. The stub exists so the rank-II/III flow is testable
   before S10.
6. **Quest/discovery XP** (≥ half of XP in the design's target): S9/S10.
7. **Respec/unlearning**: design-open; out of scope.
8. **Level-5 sim band**: none asserted; the level-5 build row is recorded for
   review.
9. **Study-bonus guardrails** (the design's Intellect watch item): sim evidence
   arrives with S5–S7 builds; the fallback levers stay available in tuning.
10. **Race trait effects** (keen sight, forest-born, resistances): data-only in
    S4; effects land with the content that uses them (S8/S9).
11. **Rank IV/V minimum levels**: decided against (teacher caps only) — kept
    decided, listed so nobody re-opens it silently.

**Out of scope:** S4b UI (HUD/character-creation screen — this spec's console
surface is deliberately throwaway-tolerant), Custom class (post-slice), active
ability slots (decided out of the slice; the `kind` flag on abilities already
supports a later loadout cap), Cleric/Wizard/Rogue content (S5–S7), gold/currency
state, reputation, teacher placement, loot/tome acquisition in play (S8/S9),
milestone labels in `crates/` (the repository guard applies; this file is
documentation under `docs/specs/`).

---

## 18. Builder decomposition (roadmap hint: "progression parts/rules, build/teacher console path, then save/replay and headless progression tests")

Each card ~300–500 changed lines, own tests, one PR, branched from `origin/main`
(never stacked), runnable acceptance mapped to §16. Dependencies: card 2 and 3
each verify card 1's increments **on `origin/main` by content** (grep the
marker, not the PR state) before starting; the chain is sequential by design.

1. **Progression parts/rules** (~450): `progression.rs` (4 parts + validation),
   `Tuning_Progression` + campaign table, the three events, the native XP
   commit/threshold/cap appliers, the rank-ladder invariant, the §5.3 grant-seam
   diff, `rules/progression.luau` (costs, discounts, schedule, kill-XP, study),
   save v5 + `Progression` hook, `rules/stats.luau` untouched; unit + flow +
   purchase tests; **applies the Q8 `rank_cost` data fix** (1/2/3/5/8 on the four
   `Skill_*` blueprints) since this card is the first that exercises the tables.
   *Demo step: `xp` + `stats` extension visible in the running console.*
2. **Build/teacher/tome console path** (~450): `Race_*`/`Teacher_*` blueprints +
   `parts.Class` on Knight, `create`/`train`/`read`/`spend`/`progression`
   commands, the §7.2 composition, the teacher-stub flow, tome schema + flow,
   inspector segment; creation + purchase-refusal + tome tests.
   *Demo step: the §16.2 console sequence runs to the budget table.*
3. **Save/replay + headless progression tests** (~350): round-trip + v4-rejection
   + save/load/train determinism, the `[build.progression]` fixture shape + the
   `knight_dwarf_lv5` build + report echo, `progression_budget` (the §14
   end-to-end totals), the 15-skill boundary checks, README/docs touches the
   final cleanup card reconciles.
   *Demo step: the full §16.2 sequence including save/load, plus the seeded
   level-5 build row.*

---

## 19. Governance

This spec PR is authored as `jffjs-bots` on branch `wt/s4-progression`, review
requested from Jeff; merge and any override of the §1 decisions is Jeff's call,
folded back into this file before builder cards start. Bots never merge. The PR
is docs-only (this file); no `crates/` change ships from it, and the repository
comment guard's rules are respected in any future implementation code.
