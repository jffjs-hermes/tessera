# S3 spec: abilities, statuses, targeting, wind-ups, and the Knight skills

Status: research spec for S3 — Abilities and statuses (Knight skills) (author:
researcher bot; pending Jeff's approval). Grounded in [architecture.md](../architecture.md)
§6 (native/script boundary), the roadmap S3 entry ([roadmap.md](../roadmap.md) § "Slice
roadmap: S0–S11") and its engine-gap table, the shipped S0/S1/S2 specs and code
([s0-schema.md](s0-schema.md) §§3/5/6 (kinds, ability/status conventions, modifier
mechanism), [s1-stats.md](s1-stats.md) §§4/5 (recompute pipeline, dirtying set, save
contract), [s2-combat.md](s2-combat.md) §§3/5/6 (the attack pipeline, the named RNG
streams, the Knight/Goblin content and the PR #63 owner decision)), and the current
`crates/tessera-core` (`events.rs` — `UseAbility`/`ApplyStatus`/`StatusApplied`/
`StatusExpired` and the deferred-recompute flush, `effects.rs` — `Charges`/`Damage`/
`Effect`/`Modifiers`/`Abilities`/`StatusEffects` and the S0 declarative resolution,
`turns.rs` — the energy scheduler and the shipped skip-turn seam, `combat.rs` — the
fixed-order strike chain and the `Combat`/`Weapon` parts, `kinds.rs` — the six kind
payloads, `recompute.rs` — status-modifier finalization and the invariant clamps,
`save.rs` — the whitelist and `SAVE_FORMAT_VERSION = 3`), `crates/tessera/src/sim.rs`
(default handlers, the console/bump paths) and `crates/tessera/src/scripting.rs` (the
whitelisted `set_part` surface). Design sources, read directly from the vault:
`Projects/Tessera/Specs/Slice Implementation Roadmap.md` (S3 row), `Design/Ability
Scaling.md` (the decided per-rank model), `Design/Classes/Knight.md` (all four skills,
ranks I–V), `Design/Combat and Abilities.md` (charges/cooldowns, statuses, terrain),
`Specs/Combat Formulas.md` (status application/duration formulas, GT conventions,
wind-up length), `Specs/Combat Sim Spec.md` (phase 2, bands, bot tiers),
`Design/Glossary.md` (the shared status vocabulary), `Design/Items and Gear.md` (armor
thresholds the Knight passives touch), and **both prototypes read in full**:
`Specs/prototype_formula_sim.py` and `Specs/prototype_class_sim.py` v3 (the `T` dict's
Knight ability keys, `Ab`/`regen`/`ready`/`spend` resource semantics, `apply_status`,
`setst`, `knight_act`, `on_attacked`, the enemy `windup` flag flow). **No Knight ability
number or sim band in this spec is invented**: every constant cites the prototype line,
design doc, or prior spec decision it comes from, and the two prototypes are
cross-checked in §8; numbers the design marks placeholder and never states are pinned
explicitly as placeholders (§6.1), never presented as decided.

**Scope boundary:** S3 delivers the ability framework (passive/active/reactive
blueprints, per-ability charges and cooldowns with GT recharge, per-rank scaling),
the status model (the full shared vocabulary mapped, with Staggered/Blinded/Chilled/
Frozen shipped as content and the mechanisms the rest need shipped generically),
adjacent/line/area targeting with world cell-property hooks, telegraphed wind-ups with
interrupt/cancel/completion events, the Knight's four skills as content, and the sim
phase 2 (ability/status metrics, Knight bands, wind-up cancellation tests). S4 owns
progression *flow* (XP, teachers, rank purchase) — S3 only needs the rank *read* and
fixed-rank build data. S5/S6/S7/S8 own Cleric/Wizard/Rogue/cult content; where this spec
names a hook they will consume (status `value`, resist bonuses, terrain tags) it fixes
the seam, not their semantics.

---

## 1. Decisions at a glance (the twelve S3 open questions)

| # | Question | Decision | One-line reason |
|---|---|---|---|
| Q1 | Where per-ability charges/cooldowns live | **One new native per-entity part `AbilityResources`** (`BTreeMap<ability id → {charges, max, recharge, acc_epoch, cd_until, granted_rank, once_counters}>`), replacing the S2 entity-level `Charges` stamp; `parts.Charges` stays the ability blueprint's declaration | The part map is single-keyed per name, so the shipped "one pool per entity" stub cannot hold N pools; lazy GT accrual (the prototype's `regen`) needs per-pool epoch state anyway |
| Q2 | Charges vs flat cooldown vs both | **XOR in data for the slice**: `parts.Charges = { max, recharge, cooldown }` parses all three, but `max > 0` together with `cooldown > 0` is a load error | The prototype gives every ability exactly one limit (`Ab(maxch, recharge)` or `Ab(cd)`), and the design's "both" question ([[Combat and Abilities]] §Open) is a tuning decision that needs sim evidence before a second mechanic ships |
| Q3 | Where per-rank scaling is applied | **Script-computed native cache `AbilityEffective`**, written by a new ability rules script (`rules/abilities.luau`) at declared dirtying points (spawn/grant/rank change/content reload); the native resolver reads the cache, or the raw blueprint parts when the ability carries no `parts.Scaling` | The task boundary gives `tessera-script` per-rank scaling; a cache keeps the `UseAbility` native read path script-free exactly like `Derived`/`Combat` (s1 §5.4, s2 §3.3) |
| Q4 | How stacking statuses count | **`StatusInstance.stacks` counter + `max_stacks` on the blueprint**; a reapplication under `stacking = "refresh"` on a count-capable status refreshes the duration and increments stacks (capped); a stacking status's `pct` contribution is `100 + stacks × (pct − 100)` applied as **one** step in the S0 fixed order | Reproduces the prototype's `sp*(100-10*ch)//100` exactly (additive percent space, not compounding: two Chilled stacks → ×80, not ×81) while keeping s0 §6's total application order untouched for every non-stacked status |
| Q5 | Status RNG stream | **One persistent named stream `"status"`** via the S2 `SimContext::stream` registry; every application-chance d100 draws from it; Knight staggers draw nothing (direct application) | The s2 §5 named-stream rule; adding a status roll elsewhere cannot shift combat draws |
| Q6 | Where the status chance/duration formulas run | **Native, inside `ApplyStatus` resolution**, reading the status blueprint's fields (`potency`-carrying source, `resist_stat`, `toughness_shortens`) over cached stats | Same pattern as s2 Q1: fixed integer arithmetic in native hot paths, every input cached or blueprint-declared; the formulas are s0 §6's mechanism made concrete, not new policy |
| Q7 | Targeting modes and ordering | **`AbilityTarget` gains `line { range }` and `area { radius }`**; `UseAbility` gains an optional `at: Point`; native owns legality (bounds, reach, blockers) and the deterministic order (cells row-major y-then-x, entities per cell by entity id ascending); scripts own target *selection* (bot/AI policy) | Roadmap S3 names all three modes; ordering is simulation state, so it is native-owned per architecture §6, while picking *what* to aim at is policy |
| Q8 | Wind-up model | **Pending wind-up state in the scheduler keyed by actor**: `UseAbility` on an ability with `parts.WindUp { duration }` starts it (charges the start turn, dispatches `WindupStarted`); it completes on the actor's **next scheduled turn at or after** `start + duration` (charging that turn, dispatching `WindupCompleted`, then resolving declaratively); Stagger/Frozen-consumed turns, flee and death cancel it with `WindupCancelled` and **no resource charge** (the prototype spends at resolution) | Reproduces the prototype's two-turn telegraph (`flags["windup"]` set → popped next turn) and the Glossary interrupt list exactly |
| Q9 | Save treatment | **`StatusEffects`, `AbilityResources`, `Skills` become whitelisted persistent parts; `StatusInstance` gains `stacks`/`value`; the scheduler snapshot carries pending wind-ups; `SAVE_FORMAT_VERSION` bumps 3 → 4** | The recorded one-bump-per-milestone policy (s1 §6); v3 saves are rejected as `UnsupportedVersion` (pre-release, no shipped saves — the s2 §4.6 decision pattern) |
| Q10 | Chokepoint/doorway knowledge (Hold the Door, Charge) | **Authored cell tags on zone cells** (`zone.blueprint` cells may carry a tag list) + a native `Zone::cell_tag` query and a whitelisted `engine.cell_tag(x, y, tag)` binding; deriving `chokepoint` from layout geometry is *not* S3 | S3 needs the query hook the roadmap names ("cell-property hooks in world"); deriving it from topology is S6-adjacent world work, and the sim zones can author the two cells they need today |
| Q11 | How Blinded penalizes | **A status modifier (`accuracy = -30`) flowing through the S0/S1 modifier pipeline**, not a chance-level hook | No new event vocabulary; the delta versus the prototype's chance-level subtraction is recorded (§3.4) and handled by the §9.3 band policy |
| Q12 | Conditional flat damage (Challenge) | **`BeforeHit` gains a `damage_flat: i64` field** (default 0, mutator-adjustable); Challenge registers a script `BeforeHit` handler adding +2 when the defender carries its mark | The damage chain's flat slot is native-read and unconditional (s2 §3.2); a *conditional* flat is ability policy, so the chain gains a carried field rather than a second mechanism |

Carried forward from S0/S1/S2 **without reopening**: every content kind is an
inherited/patchable blueprint with kind parts and the prefix lint (s0 §2–3); declarative
parts first, scripts for exceptions (s0 Q2); modifier mechanism `add` then `pct`, fixed
order, truncation toward zero (s0 §6); eager `Derived` recompute with the declared
dirtying set and the deferred-dispatch flush (s1 §5); native owns integer arithmetic,
clamps and invariants, scripts own formulas and tuning policy (architecture §6); the
named persistent RNG streams and their save round-trip (s2 §5); the attack pipeline's
event set, draw order and damage chain (s2 §3); the Knight AC 12 / Half-Helm owner
decision and the §9.3 band policy (s2 §§6/9); bots never merge.

## 2. Ability blueprints: kinds, resources, cooldowns, scaling

### 2.1 `parts.Ability` extensions (schema change, s0 §5 style)

```rust
pub enum AbilityTarget {          // extended; unknown variant = load error (fail-closed)
    User,                         // unchanged
    Adjacent,                     // unchanged: one entity on the 8 neighbors
    Line   { range: i32 },        // a Chebyshev-straight ray of cells from the user
    Area   { radius: i32 },       // every entity within Chebyshev `radius` of a cell
}
```

- `kind = active | passive | reactive` (existing enum, s0 §3). S3 gives the three kinds
  their full semantics: **active** resolves through `UseAbility` (§2.3); **passive**
  contributes through the rules scripts (§6.3) and, when it has native-facing behavior,
  stamps a permanent marker status at grant (§6.4); **reactive** registers a trigger on
  combat events (§2.6).
- The ability may aim at a cell: `UseAbility` gains `at: Option<Point>` (the aimed cell
  for `line`/`area`; `None` for `user`/entity-`adjacent` uses). An `at` outside the zone
  bounds fails the event's `validate` (the existing fail-closed style).

### 2.2 `parts.Charges` becomes the resource declaration (and `parts.WindUp` arrives)

```toml
parts.Charges = { max = 3, recharge = 1200, cooldown = 0 }   # charge pool
parts.Charges = { max = 0, recharge = 0,   cooldown = 1500 } # flat cooldown
parts.WindUp  = { duration = 100 }                            # optional telegraph, GT
```

- `Charges` gains `cooldown: i64` (default 0). Q2's XOR: `max > 0 && cooldown > 0` is a
  load error with the ability id in the message. `max = 0, recharge = 0, cooldown = 0`
  (a free ability) stays legal.
- `recharge`/`cooldown` are **game-time (GT) units** (Combat Formulas §Conventions:
  cooldowns count in GT, so haste does not shorten them) — the prototype's
  `kn_bash_rech = 1200` is 12 turns at speed 100.
- `parts.WindUp = { duration }` (new part, GT) marks a telegraphed ability (§5); an
  ability with a wind-up and `max > 0` spends **at completion**, an instant ability at
  start (§5.2).
- All S3 ability uses cost **1× threshold** (100 GT at speed 100) — the prototype's
  ability turns return a flat `100` while only basic attacks are `cost_gt`-scaled
  (`knight_act`); per-ability GT costs beyond the default are the roadmap's "abilities
  have their own cost (default 100)" satisfied by the default, recorded, not re-opened.

### 2.3 `AbilityResources`: the per-entity resource state (Q1)

```rust
pub const PART_ABILITY_RESOURCES: &str = "AbilityResources";
pub struct ResourceState {
    pub charges: i64,        // current pool (charge-pool abilities)
    pub max: i64,
    pub recharge: i64,       // GT per regained charge; 0 = never recharges (once-per-fight)
    pub acc_epoch: i64,      // GT the pool last gained a credit (prototype `a.last`)
    pub cd_until: i64,       // cooldown deadline (cooldown abilities)
    pub granted_rank: i64,   // the granting skill rank (the scaling base, §2.5)
    pub once: BTreeMap<String, i64>, // per-encounter counters (Unbreakable, Steadfast III)
}
// part payload: BTreeMap<String, ResourceState> keyed by ability id
```

- **Grant seam migration.** `grant_ability_resources` (spawn path, `world.rs`) stamps
  one `ResourceState` **per granted ability** into `AbilityResources` (charges = max,
  `acc_epoch` = spawn GT), instead of the S2 single `Charges` part. The entity-level
  `Charges` part is no longer stamped and leaves the save whitelist (§6.2); the part
  name remains registered for blueprint payloads (declarations are not saved).
- **Lazy GT accrual** (the prototype's `regen`, verbatim semantics, integer-only):
  on any resource check at GT `now`, `steps = (now − acc_epoch) / recharge` (when
  `recharge > 0` and `charges < max`); `charges = min(max, charges + steps)`;
  `acc_epoch += steps * recharge`; if the pool is full, `acc_epoch = now`. Cooldown
  readiness is `now ≥ cd_until`. Recharge runs **continuously in GT** — no in-combat
  pause (the design's open pause question, decided: the prototype's global `now` has no
  pause, and combat-pause is a tuning lever deferred with a recorded knob, §11).
- **`recharge = 0` means never recharges** — the "once per fight" shape (Unbreakable's
  nullify, Steadfast III's temp AC). The reset seam is the **encounter boundary**: the
  sim runner resets `once` counters (and full pools) at scenario start; the running
  build resets them when the sim reports no scheduled hostile (out-of-combat), which is
  S4/S11 integration when the game loop exists (recorded; the slice sim only needs the
  scenario-start reset).
- **UseAbility legality (native, fail-closed):** unknown ability → cancel; the actor
  carries no entry → cancel; a pending wind-up on the actor → cancel (§5.3); charge
  pool empty or cooldown live → cancel; then the resource path commits per §2.2.
- `TurnAction::UseAbility` currently picks the actor's **first granted ability**; S3
  extends the action to `UseAbility { ability: String, target: Entity, at: Option<Point> }`
  (the policy layer supplies the id; the first-granted fallback stays for the demo's
  `Bash` input).

### 2.4 Per-rank scaling (Q3) — the exact `parts.Scaling` shape

The decided model (Ability Scaling §Model, item 1, approved 2026-10-18): *"the skill
rank is the ability's rank"* — an ability gets **scaling steps per skill rank above the
rank that granted it**, defined in data. The s0 §5 shape is reproduced exactly:

```toml
parts.Scaling = { per_rank = { damage = 2, recharge_pct = -8 } }
```

- **Payload:** `per_rank` is a map of key → integer. A key suffixed `_pct` is a percent
  (−8 = 8% faster recharge), matching the `Modifiers` `_pct` deserialization convention
  (s0 §6). Unknown keys are a load error. Integer-only.
- **Per-rank keys** (the vocabulary S3 ships; each cites its designed example):

| Key | Meaning | Designed example (Ability Scaling) |
|---|---|---|
| `damage` | +delta to both `lo` and `hi` of the ability's `Damage` part | Firebolt `+2` per rank |
| `mult` | +delta percent points to the hit multiplier (§2.7) | (point-thrust-style tuning) |
| `acc_bonus` | +delta to the hit's accuracy bonus | (Knight tuning) |
| `recharge_pct` | percent applied to `recharge`/`cooldown` (negative = faster) | Firebolt `recharge 8% faster per rank` |
| `charges` | +delta to `max` charges (recomputed pools start at the new max) | (Unbreakable/Perfect-Counter-style rank-ups) |
| `ward` | +delta to the status `value` a granted status carries | Warding Light `+2 ward` |

- **Application:** effective delta = `per_rank × (current_rank − granted_rank)`.
  `current_rank` is read from the owner's `Skills` part (§2.5); `granted_rank` is
  stamped at grant (§2.3). At rank 0 delta nothing changes — a rank-I ability is exactly
  the authored numbers, so the S0 Shield Bash path is bit-identical.
- **The cache:** `parts.AbilityEffective` is a **native per-entity part**
  (`BTreeMap<ability id → EffectiveAbility>`), written only by the ability rules script
  through the whitelisted `set_part` path (the `Combat` write pattern, s2 §3.3:
  fail-closed field validation, never serialized, `NON_PERSISTENT_PARTS` gains it,
  rebuilt on load). `EffectiveAbility` carries the scaled `Charges` numbers and the
  scaled `Damage` fields. The native `UseAbility`/reactive resolvers read the cache when
  the entry exists and the raw blueprint parts when the ability has no `parts.Scaling`
  (so the no-script declarative path stays script-free, s0 §9).
- **`RecomputeAbilities { entity }`** (new event, the s1 §5.2 pattern): dirtying set =
  spawn carrying `Skills`/`Abilities`, grant seam, `Skills` write via script
  `set_part`, hot reload of an `Ability_*`/`Skill_*`/`Tuning_*` blueprint. The handler:
  invalidate (remove the entity's cache) → forward to the registered
  `rules/abilities.luau` (registered once by the engine beside `rules/stats.luau`) →
  native validates the written payload (unknown keys fail closed) → the cache is
  consistent before control returns (the s1 §5.2 step-4 guarantee). No RNG consumed.

### 2.5 `parts.Skills`: the rank read (S4 owns the flow, S3 the read)

```toml
parts.Skills = { ranks = { Skill_Blade = 2, Skill_ShieldCraft = 3,
                           Skill_Bulwark = 1, Skill_Chivalry = 2 } }
```

- New native dynamic part (`BTreeMap<String, i64>`, rank clamped `[0, 5]`, unknown skill
  ids are a **load error naming the id** — content identity, s0 §8). Persistent,
  whitelisted (Q9).
- The grant seam derives `granted_rank` from the granting skill's `parts.Skill.grants`
  table (the `RankGrants.rank` that lists the ability), so an ability blueprint never
  knows its skill (s0 §5's rule, made concrete).
- Entities without `Skills` (the demo goblin) grant abilities at `granted_rank = 1` with
  no scaling — legacy behavior preserved.

### 2.6 Reactive abilities (Riposte, Counterweight, Unbreakable, Perfect Counter)

- `parts.Reactive = { on = [...], once_per_fight = false }` (new part): the trigger
  vocabulary is a closed native enum — `missed`, `blocked`, `attack_incoming`. Unknown
  trigger names are a load error.
- **Trigger points (native reactive registry, installed with the effect runtime):**
  - `missed` / `blocked`: a LATE **observer** on the corresponding `Missed`/`Blocked`
    event where the event's defender carries the reactive ability and its resource is
    ready. Observers cannot cancel (M3 §1.2) — a consequence, not a veto.
  - `attack_incoming`: an **EARLY mutator** on `Attack` where the defender carries the
    ability; the handler may cancel the whole attack (Unbreakable's nullify, §6.4).
- **Resolution:** the reactive resolution runs the ability's declarative `Damage`/
  `Effect` parts against the triggering attacker through the full strike chain (§2.7)
  with the **owner as striker** — but it does **not** dispatch `Attack`, so reactive
  triggers never nest (the prototype's `on_attacked` calls `weapon_attack` directly,
  which never re-enters `on_attacked`; the M3 re-entrancy rule stays a backstop).
- Riposte's cooldown commits when the reactive resolution runs (the prototype's
  `spend` at trigger time).

### 2.7 Ability damage runs the full strike chain

The S0 declarative path rolled `lo..=hi` and dispatched `TakeDamage` with no hit roll
(`effects.rs::resolve_use_ability`). S3 upgrades it: an ability `Damage` resolves through
the s2 §3 chain — hit% = `clamp(base_hit + attacker.Derived.accuracy + acc_bonus −
defender.Derived.defense, hit_min, hit_max)`, then the s2 §3.1 draw order (hit d100 →
block d100 only when physical and the defender's block is positive → damage draw), crit,
and the chain's steps. Two changes to the shared chain, both named in s2:

- **The ability multiplier slot lands here** (s2 §3.2: "ability multiplier: ×mult/100
  here — S3"): `damage = (base + mod(stat) + flat + extra_flat) * mult / 100` **before**
  crit, exactly the prototype's `strike` order (`dm=(roll+mod+flat)*mult//100` then
  crit). The weapon pipeline passes `mult = 100`; `damage_amount` gains a `mult` input.
- **`extra_flat`:** the `BeforeHit` payload gains `damage_flat: i64` (default 0) — the
  native chain adds it after the authored flat (Q12). S2's existing `BeforeHit`
  observers are unaffected (the field defaults).

`parts.Damage` gains two fields:

```toml
parts.Damage = { weapon = true,  mult = 130, acc_bonus = 15 }        # wielded-weapon strike
parts.Damage = { lo = 3, hi = 6, dtype = "blunt", stat = "might",
                 mult = 100, acc_bonus = 3 }                        # fixed-range strike
```

- `weapon = true` (default false): `lo/hi/dtype/stat` come from the striker's wielded
  `Weapon` part at resolution (the prototype's `weapon_attack` shape — Point Thrust and
  Charge strike *with the longsword* at a multiplier). When `weapon` is true the fixed
  fields are still required in the payload (they are the fallback when the actor is
  unarmed) and `Weapon::UNARMED` (s2's compatibility profile) is what resolves.
- Draw-order lock (the s2 §3.1 replay contract, extended): one ability use draws, per
  target in targeting order (§4.2): hit d100, block d100 (conditional), damage draw.
  A multi-target area use interleaves per target — target 1's three draws, then target
  2's. Locked so replay and band results are stable.

## 3. Statuses

### 3.1 The status blueprint schema (extensions to `parts.Status`/`parts.Modifiers`)

```toml
[Status_Chilled]
inherits = "Status"
parts.Status = { name = "Chilled", duration = 500, stacking = "refresh",
                 max_stacks = 5, stacks_to = "Status_Frozen", stacks_to_at = 5,
                 resist_stat = "toughness", tags = ["harmful"] }
parts.Modifiers = { speed_pct = 90 }
```

| Field | Type / default | Source / use |
|---|---|---|
| `duration` | GT (existing) | base duration before the Toughness-shortening formula |
| `stacking` | refresh/stack/independent (existing) | s0 §6 policies, unchanged |
| `max_stacks` | i64, 0 = no counting | Chilled stacks (Combat Formulas: "Chilled stacks, −10% each, Frozen at a stack threshold, placeholder 5") |
| `stacks_to` / `stacks_to_at` | status id / i64 | when stacks reach the threshold, the referenced status is applied (Chilled → Frozen) |
| `resist_stat` | `none/toughness/will`, default `none` | the formula's resist stat (Combat Formulas §Status application: Toughness for bleed/poison/burning/chill/freeze/stagger-from-strikes, Will for fear/charm/blinding) |
| `toughness_shortens` | bool, default false | the duration formula applies (Combat Formulas: Toughness shortens Frozen and Burning) |
| `potency` (on the **applying** `Effect`/`ApplyStatus`, not the blueprint) | i64, 0 = no roll | the application chance formula's potency — per *source* (Dirty Trick 70, Flash 75, Sand 80 in the prototype) |
| `value` | on the *instance* (§3.2) | pool-style payloads (Warded's absorb amount, S5) |
| `Modifiers` | existing + new control keys | `skip_turns` (existing), `stun = 1` (all actions become Waits while live), `hp_floor = 1` (§6.4) |

### 3.2 The instance model and application resolution

- `StatusInstance` (the snapshot, s0 §8 hot-reload rule unchanged) gains:
  `stacks: i64` (default 1) and `value: i64` (default 0). Both serialize (Q9).
- **`ApplyStatus` resolution (native, deterministic):** resolve the blueprint → compute
  the effective duration → roll (§3.5) → snapshot into the store → fire
  `StatusApplied`. In order:
  1. **Roll** (only when the caller supplied `potency > 0`; Knight staggers supply 0 —
     the prototype's bash/charge `setst` directly):
     `chance = clamp(potency − status_resist_per_pt × (resist_stat value − 10) − resist_bonus, 5, 95)`
     where `status_resist_per_pt = 2` (`K["status_per_pt"]`, a new `Tuning_Combat` key)
     and the resist-stat value is read from the target's `Attributes`
     (Toughness/Will). `resist_bonus` is 0 in S3 (the term exists; Steadfast III's
     fear/stun resistance populates it when fear content exists, §11). Immunity is
     content-declared later (S8 creature tags) — not an S3 field.
  2. **Duration:** `duration_eff = base × (100 − 2 × max(0, Toughness − 10)) / 100`,
     floored, minimum `base / 4` — applied only when `toughness_shortens` is true.
  3. **Store application** under the stacking policy: `refresh` on a count-capable
     status (`max_stacks > 0`) refreshes the duration **and** increments stacks capped
     at `max_stacks`; otherwise the s0 §6 semantics verbatim. When `stacks_to_at` is
     reached, the referenced status is applied *after* the current one resolves
     (a nested `ApplyStatus`, different event data — no re-entrancy hazard).
  4. **`StatusApplied { target, status, stacks }`** fires with the resulting stack
     count (the payload gains `stacks: i64`, default 1 — additive).
- **`ApplyStatus` gains `potency: i64`** (default 0). The declarative `Effect` part
  gains `potency` (default 0) applied to each id in `applies`. A scripted exception may
  dispatch `ApplyStatus` with its own potency (the s0 §5 scripts-add rule).

### 3.3 The status modifier pipeline with stacks (Q4, worked)

`s1` §4.5's pipeline is unchanged in shape: formula base → live-status modifiers →
invariant clamps. The one new rule is **how a stacked instance contributes**:

- `recompute.rs::apply_status_modifiers` treats each instance's contribution as
  `add × stacks` for `add` steps, and as a **single** `pct` step of
  `100 + stacks × (pct − 100)` for `pct` steps (integer, truncation toward zero —
  the s0 convention). `stacks = 1` reproduces today's behavior bit-for-bit.
- Worked example (the prototype's `speed`): Agility 20 → base 120; one Chilled stack
  (`speed_pct = 90`) → `120 × 90 / 100` = **108** (the s1 §4.6 fixture); two stacks →
  `120 × 80 / 100` = **96** (the prototype's `sp*(100-10*2)//100` = 96 — *not*
  `108 × 90 / 100` = 97); five stacks reach `stacks_to_at` → Frozen applies (cannot
  act), the Chilled instance stays live underneath.
- `ac` status modifiers are consumed **inside the rules script's defense formula**
  (before the `min(ac × 2, ac_cap)` term — the prototype's temp-AC buffs live in
  `acb`, inside the cap) rather than by the generic post-formula pass; the script reads
  the status store directly (s1 §5.2 step 3 already hands it the snapshot). The generic
  pass still updates the cached `Derived.ac` for display; the script computes defense
  from base terms + the status store, never from `Derived.ac` (recorded so the
  double-count cannot happen silently).
- Control fields: `skip_turns` (shipped), **`stun`** — while any live instance carries
  `stun ≥ 1`, the actor's scheduled actions become `Wait`s *without consuming skip
  credits* (Frozen's "cannot act"); **`hp_floor`** — a live instance with `hp_floor ≥ 1`
  makes the native `TakeDamage` applicator clamp `hp` to that floor (Last Stand, §6.4).
  Both are native scheduler/combat seams over tag-driven checks — no expression
  language (s0 Q3 holds).

### 3.4 The complete status list (Glossary mapped; S3 ships the marked rows)

| Status | Effect (Glossary) | S3 ships | Owner / mechanism note |
|---|---|---|---|
| Staggered | lose the next action (short) | **yes** | `skip_turns = 1`, duration 100 GT, `stacking = refresh`, no roll (Knight applications are direct) |
| Blinded | miss chance | **yes** | `Modifiers accuracy = -30` (prototype `base -= 30`), duration 300 GT, `resist_stat = will`, rolled (potency per source) |
| Chilled | stacking slow; Frozen at stacks | **yes** | §3.1/§3.3 exactly; cancels-Burning interaction is S6 (no Burning source exists yet) |
| Frozen | cannot act | **yes** (mechanism + placeholder content) | `stun = 1`; `toughness_shortens = true`; duration placeholder 300 GT; blunt-shatter/fire-thaw interactions are S6 |
| Slowed | slower actions | no | S7/S6 terrain content; ships on the generic `speed_pct` mechanism |
| Burning | fire DoT; ignites flammables | no | S6 (needs ticked DoT + terrain); the DoT hook is a scripted periodic effect, seams reserved |
| Stunned | lose several actions | reserved | Glossary: "reserved for enemy abilities and later content"; the `stun` control key ships with Frozen |
| Distracted | unaware-like, short | no | S7 (Pocket Sand) |
| Bleeding | DoT | no | S7 (Twin Fang) |
| Warded | absorb pool | no (field ships) | S5; the instance `value` field and the `TakeDamage` absorb order (ward before HP) are fixed here so S5 adds content only |
| Fleeing / Regenerating / Hidden | morale / HoT / stealth | no | S8 / S5 / S7 |
| Festering | halves healing | no | S8; the `heal` halving hook is a script-side check of the status store |
| Withered | halves heals/wards | no | S8 (Shadow Bolt) |
| Raised (shield) | block doubled, cannot move | **yes** | duration 300 GT, `stacking = refresh`, tag `block_double` (the native block roll doubles against a live instance) + tag `no_move` (§6.4) |
| Fortified | temp AC (Stand Fast / Steadfast) | **yes** | `Modifiers ac = +6`, duration 500 GT (§3.3's in-formula `ac` rule) |
| Challenged | AI target preference + bonus damage taken | **yes** | duration placeholder 800 GT; `value` carries the challenger's entity id; read by the goblin AI policy script and Challenge's `BeforeHit` handler |
| Last Stand | cannot drop below 1 HP | **yes** | duration placeholder 500 GT, `Modifiers hp_floor = 1`, tag `hp_floor` |
| No Push (Hold the Door marker) | cannot be pushed/displaced | **yes** | permanent marker stamped at grant (`duration = -1` sentinel, never elapsed), tag `no_push` — shared with Stand Fast's live instance |
| Frost Armor / Dark Blessing / Fervor / Blessing / Bound / Walled | class & creature buffs | no | S6 (Frost Armor, Walled) and S8; all are ordinary statuses on this schema |
| Winding up | the telegraph state | framework only | §5 — the wind-up state is scheduler state with first-class events, not a `StatusEffects` entry (it must not be dispellable or derived-dirtying) |

`status_resist_per_pt = 2` joins `Tuning_Combat` (the last `K` key s1 §4.7 named as
S3's). The DoT statuses (Burning/Bleeding/Regenerating) share one mechanism when their
owner lands: a `tick = <GT>` field on the status plus a scripted or declarative periodic
effect; the seam (an `ActorTurnStart`-adjacent native hook reading `tick`) is reserved
here, not built (S6 records it).

### 3.5 Lifecycle, ordering, and the status RNG stream (Q5/Q6)

- **Dirtying (s1 §5.2, unchanged):** `StatusApplied`/`StatusExpired` LATE observers
  invalidate `Derived` and defer `RecomputeDerived`; the flush lands when the dispatch
  stack unwinds (shipped in `events.rs`). Blinded/Chilled therefore take effect on the
  next native cache read — no read path calls Luau.
- **Elapse moves to production (a shipped-seam gap this spec closes):**
  `elapse_statuses` exists and is tested but has **no production call site** (only
  `effects.rs` tests call it). S3 wires it: the scheduler calls a native
  `elapse_all(dt)` seam **once per turn resolution, before the `ActorTurnStart`
  hook**, where `dt = now − previous resolution GT` (the global clock's own delta; the
  fast-path jump is included because energy jump = clock jump). Actors are visited in
  entity-id order; expirations fire `StatusExpired` per instance in (status id,
  application order). This makes durations **absolute GT windows** — the prototype's
  `setst(name, now + X)` semantics — not per-turn counts.
- **Ordering within one turn:** elapse → `ActorTurnStart` → skip-turn seam → pending
  wind-up completion (§5.3) → action dispatch. A stagger whose 100 GT window expires
  exactly at the actor's turn is elapsed away *before* the seam reads it, and the
  window and the credit agree (both skip exactly the next action) — the worked case is
  pinned by a test, not by luck (§9).
- **RNG:** the application roll draws one d100 from the named `"status"` stream
  (`SimContext::stream("status")` — the s2 §5.2 registry; the first call forks once
  from the parent, later calls touch only the cached entry). Knight staggers draw
  nothing. Scripted effects that roll use the same stream via the script surface (s2
  §5.2's promised `engine.rng(label)` → native-stream unification is **implemented in
  S3 for `combat` and `status`**: a script fork with a registered label resolves to the
  persistent native stream; today's `HostRng::fork` is host-local, and the unification
  is the recorded S2 §5.2 contract this card lands).
- **Save (Q9):** `StatusEffects` joins `build_save_hooks` (the `Charges`/`Abilities`
  hook pattern: canonical TOML, restore fail-closed through the typed deserializer, so
  every `deny_unknown_fields`/bounds invariant holds on load). A save whose status
  blueprint ids are missing is a load error naming the id (s0 §8).

## 4. Targeting: adjacent, line, area, and world hooks

### 4.1 Modes and legality (native)

| Mode | Legal set | Blockers |
|---|---|---|
| `user` | the actor | — |
| `adjacent` | one live entity at Chebyshev distance ≤ 1 (existing) | — |
| `line { range }` | the Chebyshev-straight ray from the actor's cell toward `at`, up to `range` cells, **stopping at the first non-walkable or occupied cell (the target's own cell inclusive)**; targets = live entities on the traversed cells | walls and blockers truncate; `range` beyond the ray is legal (short rays are fine) |
| `area { radius }` | every live entity within Chebyshev `radius` of `at` (`at` defaults to the actor's own cell) | out-of-bounds `at` fails `validate` |

- Legality is **native** (target-query primitives in `tessera-core`'s world seam:
  bounds, walkability, occupancy via the existing `tile_entry` classification). A use
  whose legal target set is empty cancels before any draw.
- Deterministic **targeting order** (Q7): cells sorted row-major (`y` asc, then `x`
  asc); entities within a cell by entity id ascending. The native resolver iterates in
  that order; the combat-stream draw order follows it (§2.7).
- Scripts own **selection policy** (which cell/entity to aim at): bot and AI policies
  (Luau) supply `ability`/`target`/`at`; native never picks targets.

### 4.2 World cell-property hooks (Q10)

- **Zone cells may carry authored tags.** The zone blueprint's cell data gains an
  optional per-cell tag list (`tags = ["chokepoint", "door"]`); loaded into a
  per-cell `BTreeSet<String>` (sorted iteration, determinism rule 3). The two sim zones
  (§9.2) author `chokepoint` on their doorway cells.
- Native query: `Zone::cell_tag(point, tag) -> bool` and `SimContext::cell_tags(point)`.
  Bounds-safe (out of bounds = false).
- Script binding: `engine.cell_tag(x, y, tag) -> bool` (whitelisted, fail-closed on
  non-integer args). This is the hook the S6 terrain layer will replace with real
  cell-property storage and spreading; S3 fixes the read surface only.
- **Terrain mutation is out of scope** (S6 owns temporary cell properties, fire, Ice
  Wall); nothing in S3 writes tags at runtime.

## 5. Telegraphed wind-ups

### 5.1 Model (Q8)

- `parts.WindUp = { duration }` (GT) on an ability makes its use telegraphed. The
  engine extends the existing scheduler (no new subsystem): `Scheduler` gains
  `pending: BTreeMap<Entity, PendingWindup>` where `PendingWindup { ability: String,
  target: Entity, at: Option<Point>, started_at: u64, duration: u64 }`.
- **Start:** a `TurnAction::UseAbility` on a wind-up ability dispatches `UseAbility`
  (the existing event); the native handler records the pending wind-up, dispatches
  **`WindupStarted { actor, ability, target }`** (observer-visible, logged), and the
  turn charges 1× (the prototype's telegraph turn costs 100 GT). No resource commits.
- **Completion:** on the actor's **next scheduled turn at or after
  `started_at + duration`**, the pending wind-up completes *instead of* the actor's
  chosen action: dispatch **`WindupCompleted { actor, ability, target }`**, charge 1×
  (the prototype's resolution turn returns 100 and does nothing else), commit the
  resource (spend charge / set cooldown), and resolve the declarative `Damage`/`Effect`
  parts (the full §2.7 chain for wind-up strikes). A faster actor whose next turn falls
  before the deadline acts normally; the wind-up completes on the first turn at or
  after the deadline.
- **Interrupt/cancel:** when the actor's turn is consumed by the skip seam (Staggered)
  or a `stun` status, or the actor dies, the pending wind-up is **cancelled**:
  dispatch **`WindupCancelled { actor, ability, reason }`** (`reason = staggered |
  stunned | death | flee`), remove the pending entry, and commit **nothing** — the
  prototype pops `flags["windup"]` on the staggered turn and `spend`s only at
  resolution. No refund question exists because nothing was spent.
- **First-class events:** the three events are typed bus events with `Event::NAME`s
  (`WindupStarted`/`WindupCompleted`/`WindupCancelled`), so scripts, logging and the
  renderer observe the telegraph like any event (the headless log gains one line per
  event, §9).
- **Legality guards:** an actor with a pending wind-up cannot start a second one (the
  new `UseAbility` cancels); an actor whose `Move` leaves its cell **does not** cancel
  its own wind-up in S3 (no player wind-up content exists; the prototype's wind-up
  holders are static — recorded as a residual rule §11 if future content needs it).

### 5.2 Turn/timing behavior and persistence

- Cost accounting: start turn 1× + completion turn 1× (two standard turns for a
  speed-100 actor with `duration = 100` — the prototype's exact telegraph shape).
- Persistence: `SaveData` gains `pending_windups: Vec<(u64 actor, PendingWindup)>`
  (entity bits, ordered by entity id) next to `clock`/`actors`; `Scheduler::restore`
  reconstructs them. A save/load mid-wind-up resumes exactly (Q9; the save/version bump
  covers the format extension).
- Death handling: the `TakeDamage` applicator's `Death` dispatch is nested while the
  actor is still alive; the wind-up cancel observer runs on `Death` (LATE) before the
  scheduler removes the actor, so `WindupCancelled` dispatches legally.

### 5.3 Test content

The slice's Knight has no wind-up abilities, and the prototype's wind-up holders
(cult Slam, S8) are not S3 content. S3 ships a **test-fixture creature and ability** in
the campaign sim content (`Sim_Brutelist`, a goblin-kit variant; `Ability_TestSlam`:
blunt 5–9, `acc_bonus = 10`, stagger on hit, `WindUp duration = 100`, cooldown 2000 —
the prototype's `slam` numbers with the cult wiring stripped), used by the seeded
cancellation tests and by phase-2 scenario runs that include one winder. Real wind-up
enemy content is S8; the framework, events and tests land here so S8 adds content only.

## 6. Knight content (Blade, Shield Craft, Bulwark, Chivalry — ranks I–V)

### 6.1 The mapping table (prototype ↔ design ↔ blueprint)

The Knight design marks all ability numbers "placeholders for tuning"; the prototype's
`T` dict and `knight_act` are the authoritative calibration (the S2 §6.1 rule), and
where the prototype is silent the Knight design's number or a flagged placeholder
fills in. Deltas are recorded, not hidden:

| Value | Knight.md | prototype | S3 blueprint uses | Note |
|---|---|---|---|---|
| Shield Bash | 3 charges, blunt, knockback 1, stagger | `bash = Ab(3, 1200)`, `strike(3,6,M,"blunt",acc_extra=3)`, `setst staggered +100` | **3 ch / 1200 / 3–6 blunt / acc +3 / push 1 / stagger 100 GT, no roll** | sources agree (s0 §9 pinned the same numbers) |
| Riposte | cooldown ~10 turns, on missed/blocked | `riposte = Ab(cd=1000)`, `on_attacked` | **cd 1000 GT**, weapon strike, trigger `missed`+`blocked`, attacker adjacent (Chebyshev 1) and alive | agree |
| Raise Shield | cooldown ~15, 3 turns, block ×2, cannot move | `raise_ = Ab(cd=1500)`, `setst raised +300`, block ×2 | **cd 1500 / 300 GT / block ×2 / `no_move`** | agree |
| Counterweight | blocked attacker: minor blunt damage + stagger | flag → `setst staggered +100` only | **stagger 100 GT + 2 blunt flat (placeholder damage)** | prototype omits the damage (its header: "a subset of abilities"); Knight.md governs the omitted part, flagged placeholder |
| Point Thrust | 3 charges, pierce, ignores part of armor | `thrust = Ab(3,1200)`, `weapon_attack(mult=130, acc_extra=15)` | **3 ch / 1200 / weapon strike, mult 130, acc +15** | the prototype is the calibration and uses the weapon's slash dtype with no armor-ignore term; Knight.md's "pierce/armor partial ignore" is recorded as the design delta, resolved by the prototype per the S2 §6.1 rule |
| Sweeping Cut | 3 charges, hits all adjacent | **absent from the prototype** | **3 ch / recharge 1200 (placeholder) / weapon strike per adjacent enemy, area radius 1 at self** | design-only numbers; flagged placeholder |
| Perfect Counter | Riposte crits + staggers; Thrust +1 charge | absent | **riposte hits are forced crits and stagger on hit; thrust max 3→4** | flagged placeholder |
| Riposte IV | shorter cooldown | absent | **cd 1000 → 800 (placeholder)**; trigger unchanged ("fails to wound" = the missed/blocked set already) | flagged |
| Swordsmanship I | +accuracy and damage with blades | `acc_bonus=3, dmg_bonus=1` | **+3 acc / +1 dmg** | the S2 `Bonuses` stand-in becomes skill-owned |
| Shield Training I | +block chance | Knight block 19 = shield 15 + (Might−10)=4, no skill term | **+0 in the calibrated build** (the passive's `Bonuses.block` slot exists; placeholder +0) | the 19 is fully accounted; the slot is a tuning knob |
| Armor Training I / Heavy Plating II / Juggernaut V | penalty ~20% / ~40% / removed | absent (prototype has no armor-load term, s2 §4.3) | **×0.8 / ×0.6 / ×0 penalty multipliers (integers: `penalty * 80 // 100` etc.)**; Heavy Plating II +1 AC (placeholder) | design percentages; integer forms pinned |
| Stand Fast | cooldown ~20, 5 turns, +AC, immune to knockback and stagger | `standfast = Ab(cd=2000)`, `acb +6 for 500 GT` | **cd 2000 / 500 GT / +6 AC / tags `no_push` + stagger immunity (skip-seam immunity while live)** | agree |
| Damage Threshold III / Tempered Steel IV | flat physical reduction / part elemental resist | absent | **threshold +2 per physical type (placeholder) / +25 fire+cold+lightning resist when armor worn (placeholder)** | design-only; flagged |
| Challenge | cooldown ~12, mark one enemy, bonus damage | absent | **cd 1200 / mark 800 GT (placeholder) / +2 flat vs the marked (placeholder)** | AI target preference via the goblin policy (§6.6) |
| Charge | cooldown ~15, straight line ~7 cells, ~150% damage + stagger, armor-weight scaling | `charge = Ab(cd=1500)`, `kn_charge_range=7`, `mult=150, acc_extra=5`, stagger +100 | **cd 1500 / range 7 / weapon strike mult 150 / acc +5 / stagger 100 / line movement via §4's ray; blocked at the first blocker; vetoed from a `chokepoint` cell** | the armor-weight scaling is Knight.md §Open ("the formula is open") — recorded as an owner tuning question with the armor-load data already available; the flat 150%/7 ships |
| Steadfast III | resist fear and stun; once per rest, low HP temp AC | absent | **temp AC +6 for 500 GT once per encounter at hp < 30% (placeholder)**; fear/stun resistance populates the §3.2 `resist_bonus` term when fear content exists | flagged |
| Rallying Presence IV | Challenge all in view; Charge cd reduced | absent | **Challenge applies to all enemies within detection range 10 (the M6 detect radius, "in view" until M8 lands); Charge cd 1500 → 1200 (placeholder)** | flagged |
| Last Stand V | cannot drop below 1 HP, several turns, very long cd | absent | **500 GT duration (placeholder) / cd 6000 GT (placeholder) / `hp_floor = 1`** | flagged |
| Unbreakable V | Bash +charges, faster recharge; once per fight nullify one attack | absent | **bash max 3→4, recharge 1200→1000 (placeholders); one `attack_incoming` nullify per encounter** | flagged |
| Goblin Dirty Trick | (Creatures and Enemies; S2 §6.2 deferred it to S3) | `trick = Ab(cd=1200)`, 60% use gate, `apply_status blinded potency 70 stat W until +300` | **cd 1200 / blinded potency 70 vs Will / 300 GT / 60% policy gate** | Blinded's first source ships with the goblin |

### 6.2 The blueprints (campaign mod, `Ability_*`/`Status_*` naming per s0 §3.2)

All Knight abilities ship as declarative data on the s0 shape, extended per §2. One
representative verbatim; the other nineteen follow the table (full listing in the PR,
same grammar):

```toml
[Ability_ShieldBash]
inherits = "Ability"
parts.Ability = { name = "Shield Bash", kind = "active", target = "adjacent",
                  tags = ["melee", "stagger"] }
parts.Charges = { max = 3, recharge = 1200, cooldown = 0 }
parts.Damage  = { lo = 3, hi = 6, dtype = "blunt", stat = "might",
                  mult = 100, acc_bonus = 3, weapon = false }
parts.Effect  = { applies = ["Status_Staggered"], push = 1, potency = 0, script = "" }

[Status_Staggered]
inherits = "Status"
parts.Status    = { name = "Staggered", duration = 100, stacking = "refresh",
                    tags = ["harmful", "control"] }
parts.Modifiers = { skip_turns = 1 }
```

- Skills ship as `Skill_*` blueprints with the s0 §3 rank tables (`rank_cost` is S4
  data — present but unexercised; `grants` per rank per the Knight.md tables).
- The **sim Knight build** (level 3, the prototype's ability set) owns ranks:
  Blade II (Swordsmanship, Riposte, Point Thrust), Shield Craft III (Shield Training,
  Shield Bash, Raise Shield, Counterweight), Bulwark I (Armor Training, Stand Fast),
  Chivalry II (Challenge, Charge). Sweeping Cut (Blade III) and every rank-IV/V
  unlock ship as **blueprints exercised by unit tests** but are not on the level-3
  build — the prototype's `knight_act` is the calibrated policy, and S4 owns
  rank-up flow.
- The `Knight` blueprint's `Bonuses` accuracy/damage stand-ins (s2 §6.2) are replaced
  by skill-owned passives: `parts.Skills` + `rules/abilities.luau`-computed terms; the
  authored `Bonuses.accuracy = 3 / damage_flat = 1` rows are removed (their values now
  come from Swordsmanship I through the script, byte-identical results — the §3.5
  fixtures pin equality).
- Save (Q9): the entity-level `Charges` hook is removed from the whitelist;
  `StatusEffects`, `AbilityResources`, `Skills` join it. `SAVE_FORMAT_VERSION` 3 → 4;
  a v3 save loads as `UnsupportedVersion { found: 3, supported: 4 }` (pre-release,
  no shipped saves — the s2 §4.6 decision pattern).

### 6.3 Passive terms in the rules scripts

`rules/stats.luau` (the existing recompute handler) gains the passive terms the
Knight build reads, all from the entity's `Skills` ranks + live statuses:

- **Swordsmanship I:** +3 `accuracy`, +1 `damage_flat` with blades (the weapon's
  training family check arrives with S4; the slice build's only weapon is the
  longsword, so the family term is a pass-through recorded as such).
- **Shield Training I:** the `block` term's skill slot (+0 calibrated).
- **Armor Training I / Heavy Plating II / Juggernaut V:** the armor-load penalty
  (s2 §4.3) is scaled by the rank multiplier (×80/×60/×0 %) *before* the
  `speed_base * (100 − penalty) // 100` step; Heavy Plating II adds +1 AC.
- **Damage Threshold III / Tempered Steel IV:** `Combat.threshold` +2 for
  slash/pierce/blunt; `Combat.resist` +25 fire/cold/lightning **when armor is worn**
  (the s2 §3.4 armor-material rule: elementals ignore material resist without an
  explicit source — this passive is that source).
- **Hold the Door IV:** when the actor's cell carries the `chokepoint` tag (read via
  the script surface), `block` +10 (placeholder).
- **Steadfast/Fortified `ac`:** live-status `ac` modifiers are added inside the
  defense formula before the cap (§3.3).
- The armor-load fixture (s2 §3.5: Knight 33/28 → 10% ⇒ speed 88) is re-pinned with
  Armor Training I active: `10% × 80 // 100` = 8% ⇒ speed `98 * 92 // 100` = **90** —
  the prototype has no such term, so this is the engine's authored rule, and the
  §9.3 band policy covers the delta (the prototype class sim runs penalty-free).

### 6.4 Native behaviors the Knight passives need

- **Raise Shield `no_move`:** while a live status carries the tag, the native `Move`
  EARLY legality cancels the actor's own moves (a `no_move` tag check beside the
  walkability check).
- **`no_push` (Stand Fast live, Hold the Door marker):** `resolve_push_dest` returns
  `None` for a tagged target — the push effect cancels silently (the effect part
  still resolves; only the displacement is refused).
- **Stagger/knockback immunity (Stand Fast live):** `ApplyStatus` for a status tagged
  `control` cancels against a target with a live `stagger_immune`-tagged instance
  (Stand Fast's instance carries it).
- **Unbreakable nullify:** the `attack_incoming` reactive (§2.6) consumes the
  per-encounter counter and cancels the `Attack` before any draw.
- **Last Stand `hp_floor`:** the native `TakeDamage` applicator, after the mutator
  chain, clamps `hp` to the live floor (1) — `hp` never drops below it while the
  status is live; the damage still logs (the floor is an invariant, not a negation).
- **Charge movement:** the `parts.ChargeMove = { range = 7, block_tags = ["chokepoint"] }`
  part (new, declarative) drives a native movement resolver: walk the §4.1 line ray
  cell-by-cell via sequential `Move` dispatches (existing occupancy legality applies),
  stop at the last free cell before the target, then resolve the strike; the origin
  cell carrying any `block_tags` vetoes the whole use (Knight.md: Charge "cannot be
  used from a doorway").

### 6.5 The goblin's Dirty Trick

`Ability_DirtyTrick` (cd 1200, no damage, `Effect applies = [Status_Blinded],
potency = 70`) on `GoblinRaider`; the goblin AI policy gains the prototype's gate
(use when the player is not already blinded and the 60% gate passes — the policy is
Luau, the gate is policy). This is the Blinded source the S2 §6.2 note deferred, and
it closes the phase-1 expectation ("re-measure in S3 with statuses", s2 §9.3).

### 6.6 AI target preference (Challenge)

The goblin AI policy script gains one rule ahead of its target choice: if the goblin
carries a live `Status_Challenged` instance, it prefers the challenger (move toward /
attack that entity when otherwise tied). The AI stays policy (Luau); native never
encodes a target preference. The marked entity id comes from the instance `value`.

### 6.7 The no-stun-lock guardrail

Knight.md: "Bash (3 charges) must not stun-lock enemies." The numbers already prevent
it (100 GT stagger, 1200 GT recharge ⇒ a re-stagger is ≥ 12 turns apart), and S3 adds
two locks on top:

1. **Data rule:** Staggered is `stacking = "refresh"` — a reapplication while live
   resets the 100 GT window rather than stacking (under the shipped recharge numbers
   this is indistinguishable from the prototype's `max(until, …)`; recorded so a
   future faster-recharge buff cannot silently turn refresh into a lock).
2. **Sim metric + test:** the phase-2 output reports the **stagger-lock ratio** (the
   share of enemy actions skipped by Stagger), and the acceptance asserts it stays
   below **25%** across the doorway/open band runs (placeholder threshold, flagged —
   the design gives none; the prototype's goblins act ~11× per bash recharge).

## 7. The native/script boundary (explicit)

- **`tessera-core` owns:** target legality and the legal-target computation (§4.1);
  the deterministic targeting order; resource accounting (charges, cooldowns, lazy GT
  accrual, per-encounter counters) and their invariants; status application order,
  stacking resolution, duration elapse and expiry events; the status
  chance/duration formulas' fixed integer arithmetic (§3.2); wind-up scheduling,
  completion timing, interrupt/cancel state and its events; all new events
  (`RecomputeAbilities`, `WindupStarted/Completed/Cancelled`) and the extended
  payloads; world cell-tag storage and the cell-tag query; save hooks for
  `StatusEffects`/`AbilityResources`/`Skills`, the pending wind-up snapshot, and the
  version bump; every clamp and fail-closed validation.
- **`tessera-script` owns:** ability rules and exceptions (`rules/abilities.luau`,
  the s0 §5 scripts-add rule); **per-rank scaling** (computing `AbilityEffective` at
  the declared dirtying points); targeting/effect *policy* — which ability to use,
  which cell to aim at, when a reactive's policy gate passes (bot and AI Luau);
  passive rule terms in `rules/stats.luau` (accuracy/damage/block/resist/threshold/
  penalty multipliers, the in-formula `ac` read); the Challenge `BeforeHit` handler.
- **Native hot loops use cache and never call scripts:** the scheduler reads speed
  from `Derived` (unchanged); the attack pipeline and the ability resolver read
  `Derived`/`Combat`/`AbilityEffective` — no Luau call on any read or resolution path;
  the only per-turn script invocations are the registered rules handlers at their
  declared dirtying events, and policy scripts run at the turn hook exactly as the
  M6 AI path already does.

## 8. Prototype cross-check (both `.py` files, read in full)

| Concept | `prototype_formula_sim.py` | `prototype_class_sim.py` | S3 adopts |
|---|---|---|---|
| charge pool regen | — | `regen`: `steps=(now−last)//recharge`, `last += steps*recharge`, full → `last = now` | §2.3 verbatim, integer GT |
| cooldown | — | `Ab(cd)`, `cd_until = now + cd` | §2.3 |
| spend timing | — | `spend` at resolution for wind-up abilities, at trigger for reactives | §2.6/§5.1 |
| status roll | — | `apply_status`: `ch = clamp(potency − 2*(stat−10), 5, 95)`; d100 ≤ ch | §3.2 with `status_per_pt` keyed |
| stagger | — | `setst("staggered", now+100)` direct (no roll) | §3.2 (`potency = 0` path) |
| blinded | — | `accuracy −30`; dirty trick potency 70 vs Will | §3.4 (modifier-mechanism delta recorded, Q11) |
| chilled | — | `setst(chilled, +500, stacks=min(5, +1))`; `sp*(100−10*ch)//100`; floor `max(sp, 20)` | §3.1/§3.3 (additive percent space) |
| frozen | — | (referenced at stack threshold; placeholder 5) | `stacks_to_at = 5` |
| riposte/counterweight | — | `on_attacked`: miss-or-block, adjacent, hp>0; blocked → stagger | §2.6 + §6.1 |
| knight_act order | — | charge-no-adjacent → bash winders → charge casters → standfast <60% → raise ≥2 adj → bash lowest-HP → thrust → attack | §9.2's expert policy, transcribed exactly |
| ability costs | — | flat `100` returns for abilities; `cost_gt` for basic attacks | §2.2 |
| strike chain | `attack`: roll/mod/crit/res/thr/max(1) | `strike`: + mult, flat, sneak, exploit | §2.7 (S2's chain + the mult slot + `extra_flat`) |
| K dict | — | `status_per_pt=2` (new key here), `heal_will_pct=3` (S5) | `status_per_pt` joins `Tuning_Combat` |
| T dict Knight keys | — | `kn_bash_ch/rech`, `kn_thrust_ch/rech`, `kn_riposte_cd`, `kn_raise_cd`, `kn_charge_cd/range/casters`, `gob_trick_cd` | §6.1 table, all cited |
| sim shape | — | 1-D distance, doorway queues, `max_turns = 120` stalemate cap | phase 2 keeps the S2 harness's 2-D zones, doorway queues, and cap semantics |

Recorded, not adopted: the prototype's level-5/6 builds and `to_level5` (S4/S5
sim content), the cult `windup` holders (S8), `walled`/`fervor`/`bound`/`blessed`
statuses (S6/S8), and the 1-D `dist` model (the engine sim is 2-D grid since S2).

## 9. Acceptance: tests, sim phase 2, and the band check

### 9.1 Unit and integration tests

| Artifact | What it proves |
|---|---|
| `crates/tessera-core/tests/…` unit tests | `AbilityTarget` line/area serde fail-closed; `Charges` XOR load error; `Skills` rank bounds + unknown-skill error; `Scaling` key validation; `Status` new-field validation; `Modifiers` `stun`/`hp_floor` control keys; `ApplyOutcome` stack counting |
| `crates/tessera/tests/ability_resources.rs` | grant → per-ability pools; lazy GT accrual reproduces the prototype's `regen` (exact charge counts across a scripted GT timeline, including the full→`last = now` reset); cooldown readiness; XOR spend; out-of-charges cancels with no events and no draw |
| `crates/tessera/tests/ability_scaling.rs` | `AbilityEffective` written by `rules/abilities.luau`; the Firebolt example (+2 damage per rank, recharge 8% faster per rank) reproduces the Ability Scaling §Model numbers at ranks I/III/V; no `Scaling` part ⇒ the raw blueprint path, no script call |
| `crates/tessera/tests/status_model.rs` | application roll (potency vs Toughness/Will, clamps 5–95); duration shortening formula + 25% floor; refresh/stack/independent unchanged for `max_stacks = 0`; Chilled stacks → the §3.3 worked speeds (108 / 96); 5 stacks → Frozen applied; `stun` skips without consuming credits; `StatusApplied` carries stacks; elapse-before-skip-seam ordering (the §3.5 worked case) |
| `crates/tessera/tests/status_save_roundtrip.rs` | save/load ⇒ identical `StatusEffects`/`AbilityResources`/`Skills` incl. `stacks`/`value`/`once`; caches (`AbilityEffective`, `Derived`, `Combat`) absent from the snapshot and rebuilt equal; v3 save rejected as `UnsupportedVersion` |
| `crates/tessera/tests/targeting.rs` | line: stops at the first blocker; targets in cell order; area: radius, row-major order, entity-id ties; empty legal set cancels with no draw; draw-order lock across a multi-target area use |
| `crates/tessera/tests/windup.rs` | **the seeded wind-up cancellation set**: (a) a `Sim_Brutelist` wind-up completes on the second turn with the exact draw order and the spend at completion; (b) a Shield Bash stagger on the winder cancels it — `WindupCancelled(reason = staggered)`, nothing spent, the winder's next turn is the consumed skip; (c) death cancels (`reason = death`); (d) save/load mid-wind-up resumes and completes; (e) a second use while pending cancels |
| `crates/tessera/tests/knight_abilities.rs` | every §6.1 row resolved end-to-end at its calibrated numbers: bash (3–6 blunt, push, stagger, charges 3→2), riposte triggers on missed *and* blocked and spends its cooldown, counterweight staggers + 2 blunt, raise doubles block and refuses moves, charge walks the ray and vetoes from a chokepoint cell, hold-the-door block bonus on a tagged cell, stand-fast immunity vs bash, last-stand floor, unbreakable nullify, dirty-trick blinded roll |

### 9.2 Sim phase 2 (headless, seeded)

- Scenarios: the shipped `doorway_3_goblins` / `open` zones re-run with the full
  Knight kit (§6.2 ranks) **and** Dirty Trick goblins; plus one **winder variant**
  (one enemy replaced by `Sim_Brutelist`) exercising telegraphs inside the band runs.
- Expert policy: `knight_expert.luau` transcribed from `knight_act` in full —
  no-adjacent: charge if the nearest foe is within 7 and ready, else wait (the s2 §7.3
  waiting-Knight transcription, extended); adjacent: bash a wind-up-posing enemy
  first, then charge static casters at 2–7 (never from a chokepoint cell — read via
  `engine.cell_tag`), then standfast under 60% HP, then raise with ≥2 adjacent, then
  bash the lowest-HP adjacent, then thrust, then attack. The naive policy stays the
  S2 attack-only tier (the bracket is reported, not asserted).
- Metrics (the Combat Sim Spec §7 phase-2 subset): everything §7.4 shipped plus
  statuses applied/received by id, ability usage counts, charges/cooldowns left at
  end, and the stagger-lock ratio (§6.7).
- **Bands:** the approved rows (Combat Sim Spec §8) are unchanged — doorway Knight
  **≥ 90**, open Knight **[55, 85]** — now with both sides' abilities live. Wind-up
  cancellation is a **test** (§9.1), not a band.

**Band policy (the s2 §9.3 policy, carried):** the bands are approved design targets;
the prototypes are directional. If the ability-ful Knight lands above the open band
(the likely direction — the prototype's Knight gains abilities the phase-1 run
lacked, while the goblins only gain Dirty Trick), the recorded expectation is a
**band re-approval decision for Jeff recorded in the card**, never a silent widening;
the acceptance test pins the measured value with a comment until then. Tuning moves
via the knobs (`T["gob_*"]`, the placeholder values of §6.1), one at a time, with the
override list recorded in the output (s0 §4).

### 9.3 Running-build visibility (human UI acceptance)

- Console (the M7-sanctioned surface, the s2 Q5 pattern): `abilities` (granted
  abilities with charges/cooldowns and the current effective numbers from
  `AbilityEffective`), `use <Ability_id> [target-id] [x y]` (the targeting pipeline's
  player entry), `statuses <id>` (live statuses with stacks and remaining GT).
- Inspector: the entity row gains a status segment (ids + stacks) and the
  `AbilityResources` snapshot through the existing save-hook pane.
- Targeting *modes* are visible through the console `use` forms (adjacent/line/area);
  the S4b ability bar owns the real UI (roadmap S4b).

## 10. Builder decomposition (each ~300–500 changed lines, own tests/demo)

1. **Resources + wind-ups** (~500): `AbilityResources`/`ResourceState` + grant-seam
   migration, `Charges.cooldown` + XOR, the GT clock hand-off to effect resolution,
   `parts.WindUp`, the scheduler pending map + the three events + the skip/death
   cancel seams, `RecomputeAbilities` + `rules/abilities.luau` + `AbilityEffective`,
   save extension + version 4; unit + resource/wind-up tests.
2. **Statuses + targeting + world hooks** (~450): `Status` schema fields,
   `StatusInstance.stacks/value`, `ApplyStatus` potency + roll/duration formulas,
   stack-aware modifier pipeline, `stun`/`hp_floor`/tag-driven native seams
   (`no_move`/`no_push`/`block_double`/`control` immunity), the `"status"` stream +
   the script `engine.rng` unification, `elapse_all` production wiring, zone cell
   tags + queries + script binding, line/area targeting + `UseAbility.at`, save hooks;
   status/targeting tests.
3. **Knight content + phase 2** (~500): the 20 ability + 9 status + 4 skill
   blueprints, `ChargeMove`, the rules-script passive terms, the reactive registry,
   the goblin Dirty Trick + AI preference, the expert-policy extension, the
   phase-2 metrics + bands + the stagger-lock assertion, demo/console/inspector
   surfaces; knight/ability tests + the band acceptance.

Cards 1 and 2 are independent; 3 depends on both.

## 11. Recorded decisions, residual risks, out of scope

- **Placeholder values** (§6.1 flagged rows: Sweeping Cut recharge, Counterweight
  damage, Riposte-IV cooldown, Shield Training bonus, Heavy Plating AC, Damage
  Threshold/Tempered Steel amounts, Challenge mark duration + bonus, Steadfast
  trigger, Rallying/Last Stand/Unbreakable numbers, Frozen duration, the stagger-lock
  threshold) are **named tuning knobs in `Tuning_Combat`/blueprint fields**, swept in
  phase 2, never silent constants; each cites "design marks placeholder; prototype
  silent".
- **Charge armor-weight scaling** (Knight.md §Open) and **recharge pause in combat**
  ([[Combat and Abilities]] §Open) are recorded owner questions with the data already
  available (armor load; GT accrual); both are one-knob sweeps after the bands run.
- **Charge "cannot break through light obstacles"** and line-of-sight rules arrive
  with M8 (Knight.md §Open); S3's ray is Chebyshev-straight with occupancy blocks,
  matching the prototype's reach model.
- **The status-mechanism seams reserved, not built:** DoT ticks (S6), ward absorb
  order (S5), fear/stun `resist_bonus` (S5/S7 content), creature immunities (S8),
  terrain mutation (S6), permanent-status cleanup on death (statuses die with the
  entity; the store is not saved for dead actors).
- **Out of scope:** XP/learning flow (S4), Cleric/Wizard/Rogue content (S5–S7), cult
  wind-up enemies (S8), terrain effects and cell mutation (S6), ranged weapons and
  ammo (S7-adjacent, roadmap-owned), the S4b ability bar, and any bot merge.
- **Repository guard:** no milestone/card/spec labels or task identifiers appear in
  implementation code, comments or filenames (the s2 §11 guard); this file is
  documentation and follows the existing `docs/specs/` naming.

## 12. Governance

Bots never merge. This spec PR is authored as `jffjs-bots` on branch `wt/s3-abilities`,
review requested from Jeff; merge and any overrides of the twelve decisions in §1 are
Jeff's calls, folded back into this file before builders start.
