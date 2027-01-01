# S5 spec: Cleric (heals, wards, holy damage, Devotion)

Status: research spec for S5 (Cleric), **pending Jeff's approval**. Not implemented.
Grounded in the roadmap S5 entry (`docs/roadmap.md`), the shipped S3 framework
(`docs/specs/s3-abilities.md` §§2–3, §6), S1 healing notes (`docs/specs/s1-stats.md`
§§4.7, 5.3 and the `heal_will_pct` key), S2 damage chain (`docs/specs/s2-combat.md`
§3), the campaign content under `data/mods/tessera-campaign/blueprints/`, and the
design sources in the Obsidian vault: `Projects/Tessera/Design/Classes/Cleric.md`,
`Specs/Combat Formulas.md` (healing and wards), `Specs/Balance Summary.md` (Cleric
builds and bands).

**Scope boundary.** S5 ships the Cleric's heals, wards, holy damage, and the
Devotion/Radiance skills that the Balance Summary's Cleric build uses, as content on
the S3 framework. Three items are **deferred by decision** (below): Withering (to S8),
Sanctuary and Consecrate (to S6, which owns terrain tags). Undead-specific riders have
no undead targets until S8, so S5 tests them with stand-in tags; see §6.

## 1. Decisions at a glance

| # | Question | Decision | Reason |
|---|---|---|---|
| D1 | Process | Spec first, then implementation in reviewable increments (§7). No code before approval. | Matches s0–s4 and the milestone-flow rule. |
| D2 | Withering | **Deferred to S8.** S5 does not ship `Withered`. | s3 §3.4 assigns Withered (Shadow Bolt) to S8. Shipping it here would split the status across milestones. |
| D3 | Sanctuary / Consecrate (holy ground) | **Deferred to S6.** S5 ships no terrain-tag content. | Roadmap S6 owns terrain tags and temporary cell properties. |
| D4 | Restoration family | Keep Restoration in the **Divine** family for S5 (mechanically a label only). | Design note flags it as an open label question; no mechanical effect. Revisit with Jeff. |
| D5 | Heal and ward formulas | `heal = max_hp * pct / 100 * (100 + heal_will_pct * (Will - 10)) / 100`, minimum 1. Ward = `base * (100 + heal_will_pct * (Will - 10)) / 100`. Native integer arithmetic, `heal_will_pct = 3` in `Tuning_Combat`. | Combat Formulas §Healing and wards; s1 §5.3 named this key for S5. |
| D6 | Holy damage | New damage type `holy`. No special defense stat; per-type modifiers come from creature tags, which do not exist until S8. | s2 damage chain; Cleric design "holy damage". |

## 2. Content (campaign mod)

Cleric starting kit (design): Restoration I, Aegis I, Radiance I, Devotion I; mace; medium armor.
The ability set below is the Balance Summary's Cleric build plus its Devotion rider,
so the sim can reproduce the approved prototype pass.

| Skill (rank) | Ability | Kind / target | Resource | Effect (S3 shape) | Status |
|---|---|---|---|---|---|
| Restoration I | Mend | active, user or adjacent ally | `Charges { max=3, recharge=<placeholder> }` | heal `pct = 35` of max HP, Will-scaled (D5) | **placeholder** pool (Balance Summary: 3 charges, ~1 per 25 turns) |
| Restoration III | Renewal | active, user | `Charges { cooldown=<placeholder ~3500 GT> }` | heal-over-time `Status_Regenerating` for ~10 turns | needs the tick seam (§3.3) |
| Aegis I | Warding Light | active, user or adjacent | `Charges { max=2, recharge=<placeholder ~2000> }` | `Status_Warded` absorbs `8 × Will factor` for ~8 turns | needs the absorb step (§3.2) |
| Radiance I | Smite | active, line range 5 | `Charges { max=4, recharge=<placeholder ~700> }` | holy damage 8–10 + Will bonus (`dtype = holy`); removes the blunt untrained penalty for the mace (§3.4) | Will bonus form is **placeholder** |
| Radiance II | Blinding Flash | active, area radius 1 | `Charges { cooldown=<placeholder ~2000> }` | `Status_Blinded` on each enemy in radius | shipped mechanism (Blinded, S3) |
| Radiance III | Consecrated Weapon | active, user | `Charges { cooldown=<placeholder ~1500> }` | `Status_ConsecratedWeapon` for 10 turns: +4 holy damage on melee blows (via `BeforeHit.damage_flat`, S3 Q12) | new status, no tick seam needed |
| Devotion I | Blessing | active, user | `Charges { cooldown=<placeholder ~3000> }` | `Status_Blessed` for ~20 turns: +accuracy, and resistance to fear/curse hooks (recorded, not wired) | **optional**, see §6 |

Ranks beyond these (Cleanse, Greater Mend, Overflowing Grace, Barrier of Faith, Blessed
Ground, Bastion of Light, Turn Undead, Sunburst, Vigil, Discern, Miracle) are **out of
S5** (§5).

Tuning: every number marked placeholder stays a `Tuning_Cleric` or ability-part value
so sweeps can override it (s0 §4). Nothing is hard-coded in native code.

## 3. Engine gaps the slice needs

### 3.1 Healing path (the `Health` clamp rejects negative damage)
Today `TakeDamage` is the only path to `Health`; the applicator clamps `amount ≥ 0`
(m3, shipped). S5 adds a `Heal { target, amount, source }` event with a native
applicator that clamps `hp ≤ Derived.max_hp` (s1 §5.3 invariant). Scripts compute the
amount through the D5 formula; native applies it. `healing` in `DerivedStat` stays
reserved (s1 §4.7) unless a later decision makes it computed.

### 3.2 Warded absorb (ward before HP)
s3 §3.4 fixed the order for S5: the `TakeDamage` absorb step reads a live `Warded`
instance's `value` **before** HP. S5 adds the native step (it was reserved, not built).
Ward instance `value` is set from the D5 formula at application. Absorbed damage does
not reduce the ward below zero; the ward expires at zero `value` or duration.

### 3.3 Periodic tick (Renewal)
s3 §3.4 reserved a `tick = <GT>` field and an `ActorTurnStart`-adjacent hook but did
not build it. S5 builds it for one status, `Status_Regenerating`, which heals `value`
per tick through the §3.1 `Heal` path. The seam is generic (`tick`, `value`), so S6
burning and S8 bleeding reuse it.

### 3.4 Holy damage type and the mace untrained penalty
- `holy` is added to the damage-type enum (unknown types stay load errors).
- Removing the blunt untrained penalty for Smite is a **rider on the ability**, not a
  global rule change: Smite's `Damage` declares `removes_untrained = true`, and the
  untrained check skips that ability. The mace's normal melee blows keep the existing
  `untrained_penalty`.
- Holy-vs-undead/demon/shadow multipliers are **not built** in S5 (no creature tags).
  Smite's "bonus vs. undead" is deferred to S8, recorded in §6.

## 4. Sim and acceptance

- **Cleric build:** `sim/builds/cleric_human_lv3.toml` and a naive bot and expert bot
  (the Knight pattern), using the Balance Summary Cleric kit and ability set from §2.
- **Bands:** the Balance Summary's approved Cleric bands (doorway and open, 3 goblin
  raiders; graveyard L1; full hall and captain as listed). S5 checks the bands it can
  run without undead: 3 goblins doorway and open, 2 goblins open, and the Cleric
  column of the Warden + Bonecaller scenario if those creatures exist by then
  (otherwise recorded as not measured).
- **Metrics:** heal totals, ward absorbed total, holy damage total, Mend charges used
  across a run, and the dungeon-attrition check (Mend pool exhausted before a
  cave-length run; the design's "hundreds of turns" target is a placeholder).
- **Determinism:** heals and ward rolls draw only from named streams. Ward absorb
  draws nothing. Renewal ticks draw nothing. Seeded regression fixtures cover both
  (`docs/determinism.md`).
- **Human-verifiable demo:** a headless trace (`cleric_kit_trace` example, like
  `knight_kit_trace`) prints each ability use, its heal/ward/damage, and the resulting
  HP and status, plus an assertion that the draw cells show the Cleric's render tile.
- **Not verified in S5:** human playthrough and any desktop UI; the Cleric has no
  game UI beyond the existing S4b shell.

## 5. Out of scope (recorded so they are not lost)

- Withering (to S8), Sanctuary and Consecrate (to S6), Cleanse and its Burning/Chilled
  interactions (Cleanse needs status sources from S6).
- Greater Mend, Overflowing Grace (temp HP), Barrier of Faith, Blessed Ground,
  Bastion of Light, Turn Undead, Sunburst, Vigil, Discern, Miracle. Miracle and its
  permadeath interaction need a design call (Cleric design "Open").
- Undead and demon creature tags and per-type multipliers (S8).
- Cult content and the ruins scenarios (S8).

## 6. Assumptions and open items

- **A1 (Blessing):** included as an optional Devotion I rider; drop it if Jeff prefers
  the Cleric kit to match the Balance Summary's exact ability list.
- **A2 (Smite vs. undead):** ships as plain holy damage. The undead bonus waits for S8
  creature tags. Any S5 bands that assume the bonus are invalid until S8.
- **A3 (Mend "recharge"):** design says "slow recharge" and the prototype used 1 per
  ~25 turns. Stored as a placeholder; tuning decides.
- **O1 (Jeff decision):** whether to keep the Restoration-family label (D4).
- **O2 (Jeff decision):** whether S5's Cleric bands use the current goblin scenarios
  only, with undead bands added in S8 (recommended).

## 7. Increment plan (each a reviewable PR of roughly 300–500 changed lines)

1. **Heal and ward core:** `Heal` event and applicator (§3.1), `heal_will_pct` in
   `Tuning_Combat` (D5), `Warded` absorb step (§3.2), unit tests for clamp and absorb
   order. No Cleric content yet.
2. **Mend and Warding Light content:** blueprints, scripted heal and ward formulas in
   `rules/abilities.luau`, headless kit trace.
3. **Holy damage:** `holy` dtype, Smite with `removes_untrained`, Blinding Flash,
   Consecrated Weapon status (`damage_flat` rider), tests.
4. **Renewal and the tick seam:** `tick` field, `Status_Regenerating`, Renewal, tests,
   save round-trip for `Regenerating` instances.
5. **Cleric build, bots, bands:** `cleric_human_lv3` build, naive and expert policies,
   scenarios, band runs, seeded regression fixtures, final docs (roadmap S5 checkbox
   only after the bands pass on `origin/main`).

Each increment is gated on the previous one being on `main` (no stacked branches, per
the milestone flow). Increment 1 can start as soon as this spec is approved.
