# S3 integration verification

S3 is shipped on `main` after builder PRs #70–#76. This record ties the user-visible ability/status contract to the executable tests and deterministic demos; it is intentionally separate from the implementation specification.

## Coverage map

| Contract | Shipped evidence |
|---|---|
| Knight abilities and rank grants | `cargo test -p tessera --test knight_kit`; `cargo run -q -p tessera --example knight_kit_trace`. The fixture covers Blade/Shield Craft and Bulwark/Chivalry rank tables, grants, effective per-rank values, reactive abilities, target modes, resource gates, and the complete trace: Swordsmanship, Riposte, Point Thrust, Sweeping Cut, Shield Training, Shield Bash, Raise Shield, Counterweight, Unbreakable, Armor Training, Stand Fast, Heavy Plating, Damage Threshold, Hold the Door, Tempered Steel, Juggernaut, Challenge, Charge, Steadfast, Rallying Presence, Last Stand, and Perfect Counter. |
| Status lifecycle | `cargo test -p tessera-core --test status_turn`; `cargo test -p tessera-core --test status_save`; `cargo run -q -p tessera-core --example status_trace`. These cover application and named `status` rolls, resistance, stacking/refresh, modifiers, expiry order, control effects, and restoration of stacks/value/duration. |
| Adjacent, line, and area target modes | `cargo test -p tessera-core --test targeting`; `cargo run -q -p tessera-core --example targeting_trace`; `cargo test -p tessera --test knight_kit`. Native legality clips area footprints, stops line rays at blockers, orders cells/entities deterministically, and rejects invalid aims. |
| Wind-up completion and cancellation | `cargo test -p tessera-core --test windup`; `cargo run -q -p tessera-core --example windup_trace`. The production scheduler covers pending ability state, completion at the recorded time, and cancellation on stun, invalidation, or blocked conditions without applying the effect. |
| Save migration and persistence | `cargo test -p tessera-core --test save_file`; `cargo test -p tessera-core --test status_save`; `cargo test -p tessera --test stats_save_roundtrip`. These exercise the real codec, persistent status/resource state, pending-action hooks, cache rebuild, and rejection of unsupported old formats. |
| Phase-2 sim bands | `cargo test -p tessera --test sim_phase2 -- --nocapture`. Seeded doorway/open runs are asserted inside their approved bands [90, 100]/[55, 85] after the occupancy-aware raider path and raider tuning (measured 100%/73% for the Knight), and the report includes `stagger_lock_pct`. Exact reproduction: `cargo run -p tessera --example balance_table --quiet` (see [balance-goblin-encounter.md](balance-goblin-encounter.md)). |
| No stun lock | `cargo test -p tessera --test knight_vanguard -- --nocapture`. The proof shows a staggered actor receives one skipped turn per bash, refresh does not stack skip credit, and a 100 GT stagger against a 1000+ GT recharge cannot lock turns. |

## Native/script boundary

Native owns schema validation, target legality, timing, status lifecycle, deterministic ordering, save/world hooks, and invariant-safe resource/effect resolution. Scripts own ability rules, per-rank scaling, targeting/effect policy, and tuning. Native hot-loop reads use cached projections and make no script calls.

The integration checks are headless and UI-independent. Human targeting and status presentation remain part of the S4b game-UI shell, as recorded in the roadmap.
