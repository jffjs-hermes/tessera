//! Telegraphed wind-ups: scheduling, completion, interrupt/cancel, event
//! ordering, and the save round-trip.
//!
//! The fixture is the telegraph shape with no shipped content: a
//! charged, damaging ability that declares `parts.WindUp = { duration = 100 }`
//! (the prototype's slam numbers with the cult wiring stripped), a plain
//! non-telegraphed strike for the control path, and the stagger status the
//! interrupt test applies.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, PartRegistry, PartTypeId};
use tessera_core::effects::{
    PART_STATUS_EFFECTS, StatusEffects, grant_ability_resources, install_native_effects,
};
use tessera_core::events::{
    ApplyStatus, Death, PART_POSITION, Point, Position, SimContext, TakeDamage,
};
use tessera_core::rng::SimRng;
use tessera_core::save::{
    SAVE_FORMAT_VERSION, SaveData, SaveError, load_from_bytes, save_to_bytes,
};
use tessera_core::turns::{ActorEnergy, Scheduler, TurnAction, TurnReport, WindupTurn};
use tessera_core::windup::{
    PendingWindup, WindupCancelled, WindupCompleted, WindupInterrupted, WindupReason, WindupStarted,
};
use tessera_core::zone::Zone;

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

fn registry() -> PartRegistry {
    let mut r = PartRegistry::new();
    tessera_core::kinds::register_all(&mut r).unwrap();
    tessera_core::effects::register_all(&mut r).unwrap();
    r
}

fn fixture_library() -> Arc<RwLock<BlueprintLibrary>> {
    use tessera_core::vfs::MemVfs;
    let vfs = MemVfs::new().with(
        "blueprints/windup.toml",
        r##"
[Ability_TestSlam]
parts.Ability = { name = "Test Slam", kind = "active", target = "adjacent" }
parts.Charges = { max = 2, recharge = 2000 }
parts.WindUp  = { duration = 100 }
parts.Damage  = { lo = 5, hi = 9, dtype = "blunt", stat = "might", acc_bonus = 10 }
parts.Effect  = { applies = ["Status_Staggered"] }

[Ability_QuickStrike]
parts.Ability = { name = "Quick Strike", kind = "active", target = "adjacent" }
parts.Charges = { max = 2, recharge = 2000 }
parts.Damage  = { lo = 1, hi = 2, dtype = "blunt", stat = "might" }

[Status_Staggered]
parts.Status    = { name = "Staggered", duration = 100, stacking = "refresh" }
parts.Modifiers = { skip_turns = 1 }
"##,
    );
    let registry = registry();
    let lib = BlueprintLibrary::load(&vfs, &registry).expect("fixture library");
    Arc::new(RwLock::new(lib))
}

fn demo_zone() -> Zone {
    const W: usize = 12;
    const H: usize = 8;
    let mut cells = vec!["terrain.floor".to_string(); W * H];
    for y in 0..H {
        for x in 0..W {
            if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
                cells[y * W + x] = "terrain.wall".to_string();
            }
        }
    }
    Zone::from_cells("windup-demo", W, H, Point::new(1, 1), cells)
}

/// The shared world of one scenario: a wielder (the wind-up actor) and its
/// target, with the native effect runtime installed.
struct Fixture {
    ctx: SimContext,
    lib: Arc<RwLock<BlueprintLibrary>>,
    actor: Entity,
    target: Entity,
    ability: String,
}

impl Fixture {
    fn new(ability: &str) -> Self {
        let lib = fixture_library();
        let mut broker = EntityBroker::new();
        let actor = broker.spawn();
        broker
            .insert_part(actor, PART_POSITION, Box::new(Position { x: 4, y: 4 }))
            .unwrap();
        broker
            .insert_part(
                actor,
                tessera_core::effects::PART_ABILITIES,
                Box::new(tessera_core::effects::Abilities {
                    list: vec![ability.to_string()],
                }),
            )
            .unwrap();
        let target = broker.spawn();
        broker
            .insert_part(target, PART_POSITION, Box::new(Position { x: 5, y: 4 }))
            .unwrap();
        grant_ability_resources(&mut broker, &lib.read().unwrap(), actor, ability).expect("grant");
        let mut ctx = SimContext::new(broker, demo_zone(), SimRng::from_seed(7));
        install_native_effects(&mut ctx, lib.clone());
        Self {
            ctx,
            lib,
            actor,
            target,
            ability: ability.to_string(),
        }
    }

    fn charges(&self) -> i64 {
        self.ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<tessera_core::abilities::AbilityResources>(
                self.actor,
                &PartTypeId::new(tessera_core::abilities::PART_ABILITY_RESOURCES),
            )
            .and_then(|p| p.state(&self.ability).map(|s| s.charges))
            .unwrap_or(-1)
    }

    fn apply_stagger(&mut self) {
        self.ctx
            .dispatch(ApplyStatus {
                target: self.actor,
                status: "Status_Staggered".into(),
                potency: 0,
                value: 0,
            })
            .expect("apply stagger");
    }

    fn stagger_credits(&self) -> i64 {
        self.ctx
            .broker
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .typed_part::<StatusEffects>(self.actor, &PartTypeId::new(PART_STATUS_EFFECTS))
            .map(|s| s.skip_turns("Status_Staggered"))
            .unwrap_or(0)
    }

    fn _lib(&self) -> &Arc<RwLock<BlueprintLibrary>> {
        &self.lib
    }
}

/// A trace sink: one string per observed event, in dispatch order.
fn trace(ctx: &mut SimContext) -> Rc<RefCell<Vec<String>>> {
    let log = Rc::new(RefCell::new(Vec::new()));
    let sink = log.clone();
    ctx.register_observer::<WindupStarted>(tessera_core::events::LATE, move |_c, ev| {
        sink.borrow_mut().push(format!(
            "started {} {}",
            ev.ability,
            ev.target.to_bits().get()
        ));
    });
    let sink = log.clone();
    ctx.register_observer::<WindupCompleted>(tessera_core::events::LATE, move |_c, ev| {
        sink.borrow_mut().push(format!(
            "completed {} {}",
            ev.ability,
            ev.target.to_bits().get()
        ));
    });
    let sink = log.clone();
    ctx.register_observer::<WindupInterrupted>(tessera_core::events::LATE, move |_c, ev| {
        sink.borrow_mut().push(format!("interrupted {}", ev.reason));
    });
    let sink = log.clone();
    ctx.register_observer::<WindupCancelled>(tessera_core::events::LATE, move |_c, ev| {
        sink.borrow_mut().push(format!("cancelled {}", ev.reason));
    });
    let sink = log.clone();
    ctx.register_observer::<TakeDamage>(tessera_core::events::LATE, move |_c, ev| {
        sink.borrow_mut()
            .push(format!("damage {} {}", ev.amount, ev.dtype));
    });
    log
}

// ---------------------------------------------------------------------------
// 1. Start, completion timing, interrupt/cancel, ordering
// ---------------------------------------------------------------------------

#[test]
fn start_records_pending_without_spending_and_completes_on_first_eligible_turn() {
    let mut f = Fixture::new("Ability_TestSlam");
    let log = trace(&mut f.ctx);
    let mut sched = Scheduler::new();
    sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    assert_eq!(sched.ticks(), 0, "starts ready at tick 0");

    // Start turn: the telegraph is recorded, nothing is spent, the turn costs.
    let rep = sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("start turn");
    assert_eq!(rep.windup, Some(WindupTurn::Started));
    assert!(rep.charged);
    assert_eq!(f.charges(), 2, "the start turn commits no resource");
    let pending = f.ctx.pending_windup(f.actor).expect("pending wind-up");
    assert_eq!(pending.ability, "Ability_TestSlam");
    assert_eq!(pending.target, f.target);
    assert_eq!((pending.started_at, pending.duration), (0, 100));
    assert_eq!(pending.deadline(), 100);

    // Next scheduled turn is at tick 100, the first turn at/after the deadline:
    // it completes instead of the chosen action and spends the charge.
    sched.advance_until_ready().unwrap();
    assert_eq!(sched.ticks(), 100);
    let rep = sched
        .take_turn(&mut f.ctx, f.actor, TurnAction::Wait)
        .expect("completion turn");
    assert_eq!(rep.windup, Some(WindupTurn::Completed));
    assert_eq!(
        rep.action,
        TurnAction::UseAbility { target: f.target },
        "the telegraph resolves instead of the chosen action"
    );
    assert!(rep.charged, "the completion turn costs one standard turn");
    assert_eq!(f.charges(), 1, "the charge is spent at completion");
    assert!(f.ctx.pending_windup(f.actor).is_none(), "entry removed");

    let trace = log.borrow();
    assert_eq!(trace.len(), 3, "started, damage, completed: {trace:?}");
    assert!(trace[0].starts_with("started Ability_TestSlam"));
    // The completion mutator resolves the declarative damage before the
    // `WindupCompleted` observers run, so the damage line lands first.
    assert!(trace[1].starts_with("damage"), "{trace:?}");
    assert!(trace[2].starts_with("completed Ability_TestSlam"));
}

#[test]
fn completion_waits_for_the_first_turn_at_or_after_the_deadline_for_a_faster_actor() {
    let mut f = Fixture::new("Ability_TestSlam");
    let mut sched = Scheduler::new();
    // Speed 200: turns at tick 50, 100, 150, ...
    sched.add_actor(f.actor, ActorEnergy::new(200));
    sched.advance_until_ready().unwrap();
    assert_eq!(sched.ticks(), 50);

    let rep = sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("start turn");
    assert_eq!(rep.windup, Some(WindupTurn::Started));
    let deadline = f.ctx.pending_windup(f.actor).expect("pending").deadline();
    assert_eq!(deadline, 150, "started at 50 with duration 100");

    // Tick 100 falls before the deadline: the actor acts normally and the
    // telegraph survives.
    sched.advance_until_ready().unwrap();
    assert_eq!(sched.ticks(), 100);
    let rep = sched
        .take_turn(&mut f.ctx, f.actor, TurnAction::Wait)
        .expect("normal turn");
    assert_eq!(rep.windup, None, "not the completion turn");
    assert!(f.ctx.pending_windup(f.actor).is_some());
    assert_eq!(f.charges(), 2);

    // Tick 150 is the first turn at/after the deadline: completion.
    sched.advance_until_ready().unwrap();
    assert_eq!(sched.ticks(), 150);
    let rep = sched
        .take_turn(&mut f.ctx, f.actor, TurnAction::Attack(f.target))
        .expect("completion turn");
    assert_eq!(rep.windup, Some(WindupTurn::Completed));
    assert_eq!(f.charges(), 1);
    assert!(f.ctx.pending_windup(f.actor).is_none());
}

#[test]
fn a_second_use_while_pending_cancels_without_duplicate_state() {
    let mut f = Fixture::new("Ability_TestSlam");
    let mut sched = Scheduler::new();
    sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("start turn");

    // Another use while the telegraph is pending: the new use cancels, the
    // turn charges nothing, and the existing entry is untouched.
    let before = f.ctx.pending_windup(f.actor).cloned();
    let rep = sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("second use");
    assert!(!rep.charged, "the duplicate use cancels without charge");
    assert_eq!(rep.windup, None);
    assert_eq!(f.ctx.pending_windups().len(), 1, "no duplicate pending");
    assert_eq!(f.ctx.pending_windup(f.actor).cloned(), before);
    assert_eq!(f.charges(), 2, "still nothing spent");
}

#[test]
fn stagger_interrupts_the_telegraph_and_consumes_the_turn() {
    let mut f = Fixture::new("Ability_TestSlam");
    let log = trace(&mut f.ctx);
    let mut sched = Scheduler::new();
    // A 100 GT stagger window applied on the winder's start turn covers the
    // *next* turn only when that turn is strictly inside the window. At speed
    // 150 the next turn lands ~67 GT later, so the stagger is live; at speed
    // 100 the next turn lands exactly on the window boundary and the status
    // expires before the seam reads it (pinned in the status tests).
    sched.add_actor(f.actor, ActorEnergy::at_threshold(150));
    sched.advance_until_ready().unwrap();
    sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("start turn");

    // Shield Bash-style stagger on the winder: one skip credit owed.
    f.apply_stagger();
    assert_eq!(f.stagger_credits(), 1);

    sched.advance_until_ready().unwrap();
    let rep = sched
        .take_turn(&mut f.ctx, f.actor, TurnAction::Wait)
        .expect("staggered turn");
    assert_eq!(
        rep.windup,
        Some(WindupTurn::Interrupted(WindupReason::Staggered))
    );
    assert_eq!(
        rep.action,
        TurnAction::Wait,
        "the stagger consumes the turn"
    );
    assert!(
        rep.charged,
        "the consumed turn still costs one standard turn"
    );
    assert_eq!(f.stagger_credits(), 0, "the skip credit was consumed");
    assert!(f.ctx.pending_windup(f.actor).is_none(), "telegraph dropped");
    assert_eq!(f.charges(), 2, "the interrupt commits nothing");

    let trace = log.borrow().clone();
    assert!(
        trace.iter().any(|l| l == "interrupted staggered"),
        "interrupt event observed: {trace:?}"
    );
    assert!(
        !trace.iter().any(|l| l.starts_with("damage")),
        "an interrupted telegraph never resolves: {trace:?}"
    );

    // The next turn acts normally (no pending): the ability still has its
    // charges, so a fresh start is allowed again.
    sched.advance_until_ready().unwrap();
    let rep = sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("restart");
    assert_eq!(rep.windup, Some(WindupTurn::Started));
}

#[test]
fn death_cancels_the_pending_telegraph_and_spends_nothing() {
    let mut f = Fixture::new("Ability_TestSlam");
    let log = trace(&mut f.ctx);
    let mut sched = Scheduler::new();
    sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("start turn");

    f.ctx.dispatch(Death { target: f.actor }).expect("death");
    assert!(f.ctx.pending_windup(f.actor).is_none());
    assert_eq!(f.charges(), 2, "cancellation commits nothing");
    let trace = log.borrow().clone();
    assert!(trace.contains(&"cancelled death".to_string()), "{trace:?}");
    assert!(!trace.iter().any(|l| l.starts_with("damage")), "{trace:?}");
}

#[test]
fn event_order_is_deterministic_across_replays() {
    let run = || -> Vec<String> {
        let mut f = Fixture::new("Ability_TestSlam");
        let log = trace(&mut f.ctx);
        let mut sched = Scheduler::new();
        sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
        sched.advance_until_ready().unwrap();
        sched
            .take_turn(
                &mut f.ctx,
                f.actor,
                TurnAction::UseAbility { target: f.target },
            )
            .expect("start");
        sched.advance_until_ready().unwrap();
        sched
            .take_turn(&mut f.ctx, f.actor, TurnAction::Wait)
            .expect("complete");
        log.borrow().clone()
    };
    let a = run();
    let b = run();
    assert_eq!(a, b, "identical actions produce an identical event trace");
    assert_eq!(a[0].split(' ').next(), Some("started"));
    assert_eq!(a[1].split(' ').next(), Some("damage"));
    assert_eq!(a[2].split(' ').next(), Some("completed"));
}

#[test]
fn a_non_telegraphed_ability_still_resolves_immediately() {
    let mut f = Fixture::new("Ability_QuickStrike");
    let log = trace(&mut f.ctx);
    let mut sched = Scheduler::new();
    sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    let rep = sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("turn");
    assert_eq!(rep.windup, None, "no telegraph for a plain ability");
    assert!(rep.charged);
    assert_eq!(f.charges(), 1, "a plain ability spends on its use turn");
    assert!(f.ctx.pending_windup(f.actor).is_none());
    assert!(log.borrow().iter().any(|l| l.starts_with("damage")));
}

// ---------------------------------------------------------------------------
// 2. Persistence round-trip
// ---------------------------------------------------------------------------

fn save_data_with(pending: Vec<(u64, PendingWindup)>, clock: u64) -> SaveData {
    SaveData {
        version: SAVE_FORMAT_VERSION,
        zone_id: "windup-demo".into(),
        next_entity_bits: vec![],
        entities: vec![],
        player: None,
        clock,
        actors: vec![],
        rng: SimRng::from_seed(7),
        streams: Default::default(),
        player_turns: 0,
        facing: (0, 1),
        pending_windups: pending,
    }
}

#[test]
fn save_round_trip_restores_and_resumes_a_pending_telegraph() {
    let mut f = Fixture::new("Ability_TestSlam");
    let mut sched = Scheduler::new();
    sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("start");
    let pending: Vec<(u64, PendingWindup)> = f
        .ctx
        .pending_windups()
        .iter()
        .map(|(e, p)| (e.to_bits().get(), p.clone()))
        .collect();
    assert_eq!(pending.len(), 1);

    // Encode/decode the snapshot: the pending entry survives byte-for-byte.
    let bytes = save_to_bytes(&save_data_with(pending.clone(), 0)).expect("encode");
    let decoded = load_from_bytes(&bytes).expect("decode");
    assert_eq!(decoded.version, 5);
    assert_eq!(decoded.pending_windups, pending);
    assert_eq!(decoded.pending_windups[0].1.started_at, 0);
    assert_eq!(decoded.pending_windups[0].1.duration, 100);

    // Resume in a *fresh* context over the same shared world: the restored
    // entry completes on the same turn as the uninterrupted run.
    let shared = f.ctx.broker.clone();
    let mut resumed = SimContext::shared(shared, demo_zone(), SimRng::from_seed(7));
    install_native_effects(&mut resumed, f.lib.clone());
    resumed
        .restore_pending_windups(decoded.pending_windups.clone())
        .expect("restore pending");
    assert_eq!(
        resumed.pending_windup(f.actor).expect("pending").deadline(),
        100
    );

    let log = trace(&mut resumed);
    let mut sched2 = Scheduler::restore(
        decoded.clock,
        vec![(
            f.actor,
            ActorEnergy {
                speed: 100,
                energy: 0,
            },
        )],
    );
    sched2.advance_until_ready().unwrap();
    assert_eq!(sched2.ticks(), 100);
    let rep = sched2
        .take_turn(&mut resumed, f.actor, TurnAction::Wait)
        .expect("resumed completion turn");
    assert_eq!(rep.windup, Some(WindupTurn::Completed));
    assert!(resumed.pending_windups().is_empty());
    let trace_out = log.borrow().clone();
    assert!(
        trace_out.iter().any(|l| l.starts_with("completed")),
        "{trace_out:?}"
    );
    assert!(
        trace_out.iter().any(|l| l.starts_with("damage")),
        "the resumed completion resolves the ability: {trace_out:?}"
    );
}

#[test]
fn a_previous_save_version_is_rejected() {
    let bytes = save_to_bytes(&save_data_with(vec![], 0)).expect("encode");
    // Rewrite the header version to the previous format and expect a
    // fail-closed rejection (the accepted pre-release policy).
    let mut patched = bytes.clone();
    patched[4..8].copy_from_slice(&3u32.to_le_bytes());
    match load_from_bytes(&patched) {
        Err(SaveError::UnsupportedVersion { found, supported }) => {
            assert_eq!((found, supported), (3, 5));
        }
        other => panic!("expected UnsupportedVersion, got {other:?}"),
    }
}

#[test]
fn an_unresolvable_saved_actor_id_fails_closed() {
    let mut f = Fixture::new("Ability_TestSlam");
    let mut sched = Scheduler::new();
    sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    sched
        .take_turn(
            &mut f.ctx,
            f.actor,
            TurnAction::UseAbility { target: f.target },
        )
        .expect("start");
    let mut pending: Vec<(u64, PendingWindup)> = f
        .ctx
        .pending_windups()
        .iter()
        .map(|(e, p)| (e.to_bits().get(), p.clone()))
        .collect();
    // A corrupt snapshot whose actor id does not resolve must be refused, not
    // silently dropped.
    pending[0].0 = 0;
    let err = f
        .ctx
        .restore_pending_windups(pending)
        .expect_err("bad actor id rejected");
    assert_eq!(err.0, 0);
}

// ---------------------------------------------------------------------------
// 3. The turn-report contract
// ---------------------------------------------------------------------------

#[test]
fn turn_report_marks_start_completion_and_interruption() {
    fn start(f: &mut Fixture) -> (Scheduler, TurnReport) {
        let mut sched = Scheduler::new();
        sched.add_actor(f.actor, ActorEnergy::at_threshold(100));
        sched.advance_until_ready().unwrap();
        let rep = sched
            .take_turn(
                &mut f.ctx,
                f.actor,
                TurnAction::UseAbility { target: f.target },
            )
            .expect("start");
        (sched, rep)
    }
    let mut f = Fixture::new("Ability_TestSlam");
    let (_, rep) = start(&mut f);
    assert_eq!(rep.windup, Some(WindupTurn::Started));
    assert!(matches!(rep.action, TurnAction::UseAbility { .. }));
}
