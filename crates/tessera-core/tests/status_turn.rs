//! Status elapse wired into the production turn path.
//!
//! Durations are absolute game-time windows: the scheduler elapses every live
//! status store by the clock delta since the previous resolution, *before* the
//! turn-start hook and the skip/stun seams read it. These tests drive the real
//! `Scheduler::take_turn` (the same call the sim loop uses), never a test-only
//! tick helper, and pin:
//!
//! 1. the boundary case — a 100 GT window applied at clock 0 expires
//!    before a speed-100 actor's first turn reads it;
//! 2. a `stun` control status turning actions into waits without consuming a
//!    skip credit, and releasing the actor when it elapses;
//! 3. elapse-before-turn-start ordering on the observable event stream;
//! 4. deterministic expiry order (entity id, then status id) across runs;
//! 5. the named `status` stream never shifting the `combat` stream.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, PartRegistry, PartTypeId};
use tessera_core::effects::{PART_STATUS_EFFECTS, StatusEffects, install_native_effects};
use tessera_core::events::{
    ActorTurnStart, ApplyStatus, LATE, PART_POSITION, Point, Position, SimContext, StatusExpired,
};
use tessera_core::rng::SimRng;
use tessera_core::turns::{ActorEnergy, Scheduler, TurnAction};
use tessera_core::vfs::MemVfs;
use tessera_core::zone::Zone;

const CONTENT: &str = r##"
[Status_Staggered]
parts.Status    = { name = "Staggered", duration = 100, stacking = "refresh" }
parts.Modifiers = { skip_turns = 1 }

[Status_Chilled]
parts.Status    = { name = "Chilled", duration = 500, stacking = "refresh" }
parts.Modifiers = { speed_pct = 90 }

[Status_Frozen]
parts.Status    = { name = "Frozen", duration = 300, stacking = "refresh" }
parts.Modifiers = { stun = 1 }
"##;

fn library() -> Arc<RwLock<BlueprintLibrary>> {
    let vfs = MemVfs::new().with("blueprints/statuses.toml", CONTENT);
    let mut registry = PartRegistry::new();
    tessera_core::kinds::register_all(&mut registry).unwrap();
    tessera_core::effects::register_all(&mut registry).unwrap();
    let lib = BlueprintLibrary::load(&vfs, &registry).expect("fixture library");
    Arc::new(RwLock::new(lib))
}

fn zone() -> Zone {
    const W: usize = 12;
    const H: usize = 8;
    let cells = vec!["terrain.floor".to_string(); W * H];
    Zone::from_cells("status-turn", W, H, Point::new(1, 1), cells)
}

/// A context with the effect runtime over an arena, plus one scheduled actor.
fn setup(seed: u64) -> (Scheduler, SimContext, Entity) {
    let mut broker = EntityBroker::new();
    let actor = broker.spawn();
    broker
        .insert_part(
            actor,
            PART_POSITION,
            Box::new(Position { x: 4, y: 4 }) as Box<dyn tessera_core::ecs::Part>,
        )
        .unwrap();
    let mut ctx = SimContext::new(broker, zone(), SimRng::from_seed(seed));
    install_native_effects(&mut ctx, library());
    let mut scheduler = Scheduler::new();
    scheduler.add_actor(actor, ActorEnergy::new(100));
    (scheduler, ctx, actor)
}

fn apply(ctx: &mut SimContext, target: Entity, status: &str) {
    ctx.dispatch(ApplyStatus {
        target,
        status: status.to_string(),
        potency: 0,
        value: 0,
    })
    .expect("apply status");
}

fn store(ctx: &SimContext, entity: Entity) -> StatusEffects {
    ctx.broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default()
}

#[test]
fn status_window_elapses_on_the_production_turn_path() {
    let (mut scheduler, mut ctx, actor) = setup(11);
    apply(&mut ctx, actor, "Status_Chilled");
    assert_eq!(
        store(&ctx, actor).instances("Status_Chilled")[0].duration_remaining,
        500
    );

    // Each scheduled turn (one per 100 GT for a speed-100 actor) elapses the
    // store by the clock delta.
    for expected in [400, 300, 200, 100] {
        scheduler.advance_until_ready().unwrap();
        scheduler
            .take_turn(&mut ctx, actor, TurnAction::Wait)
            .expect("turn");
        assert_eq!(
            store(&ctx, actor).instances("Status_Chilled")[0].duration_remaining,
            expected,
            "window at tick {}",
            scheduler.ticks()
        );
    }

    // The fifth turn lands exactly on the window boundary: the status is
    // elapsed away before the turn's seams read it.
    scheduler.advance_until_ready().unwrap();
    scheduler
        .take_turn(&mut ctx, actor, TurnAction::Wait)
        .expect("turn");
    assert!(
        !store(&ctx, actor).has("Status_Chilled"),
        "the window expires at tick {}",
        scheduler.ticks()
    );
}

#[test]
fn stun_turns_actions_into_waits_and_releases_at_expiry() {
    let (mut scheduler, mut ctx, actor) = setup(3);
    apply(&mut ctx, actor, "Status_Frozen");

    // Frozen lasts 300 GT: the first two scheduled turns are waits even
    // though the caller asked for an attack, and no skip credit is involved.
    for _ in 0..2 {
        scheduler.advance_until_ready().unwrap();
        let report = scheduler
            .take_turn(&mut ctx, actor, TurnAction::Attack(actor))
            .expect("stunned turn");
        assert_eq!(report.action, TurnAction::Wait, "stun replaces the action");
        assert!(report.charged, "a wait still costs a turn");
    }
    assert!(store(&ctx, actor).stun_active());

    // The next turn starts on the 300 GT boundary, after the window closed:
    // the actor acts.
    scheduler.advance_until_ready().unwrap();
    let report = scheduler
        .take_turn(&mut ctx, actor, TurnAction::Attack(actor))
        .expect("released turn");
    assert_eq!(
        report.action,
        TurnAction::Attack(actor),
        "the stun released the actor once the window elapsed"
    );
}

#[test]
fn elapse_fires_before_the_turn_start_hook() {
    let (mut scheduler, mut ctx, actor) = setup(7);
    // Stagger lifetime 100 GT applied at clock 0: it expires exactly on the
    // first turn (tick 100), before the hook and the skip seam run.
    apply(&mut ctx, actor, "Status_Staggered");

    let trace = Rc::new(RefCell::new(Vec::new()));
    let sink = trace.clone();
    ctx.register_observer::<StatusExpired>(LATE, move |_, ev| {
        sink.borrow_mut().push(format!("expired:{}", ev.status));
    });
    let sink = trace.clone();
    ctx.register_observer::<ActorTurnStart>(LATE, move |_, _| {
        sink.borrow_mut().push("turn_start".to_string());
    });

    scheduler.advance_until_ready().unwrap();
    scheduler
        .take_turn(&mut ctx, actor, TurnAction::Wait)
        .expect("turn");

    assert_eq!(
        trace.borrow().clone(),
        vec![
            "expired:Status_Staggered".to_string(),
            "turn_start".to_string()
        ],
        "elapse runs before the turn-start hook"
    );
}

#[test]
fn expiries_are_deterministic_in_entity_then_status_order() {
    let run = || {
        let (mut scheduler, mut ctx, first) = setup(5);
        // Two more scheduled actors; deterministic entity ids in spawn order.
        let second = {
            let mut broker = ctx.broker.write().unwrap_or_else(|p| p.into_inner());
            let e = broker.spawn();
            broker
                .insert_part(
                    e,
                    PART_POSITION,
                    Box::new(Position { x: 5, y: 4 }) as Box<dyn tessera_core::ecs::Part>,
                )
                .unwrap();
            e
        };
        scheduler.add_actor(second, ActorEnergy::new(100));

        apply(&mut ctx, second, "Status_Staggered");
        apply(&mut ctx, second, "Status_Chilled");
        apply(&mut ctx, first, "Status_Staggered");

        let trace = Rc::new(RefCell::new(Vec::new()));
        let sink = trace.clone();
        ctx.register_observer::<StatusExpired>(LATE, move |_, ev| {
            sink.borrow_mut()
                .push((ev.target.to_bits().get(), ev.status.clone()));
        });

        // Two turns (tick 100 then 200): only the first entity's stagger
        // expires at 100; the second entity's stagger expires at 100 too.
        for _ in 0..2 {
            scheduler.advance_until_ready().unwrap();
            let actor = scheduler.ready()[0];
            scheduler
                .take_turn(&mut ctx, actor, TurnAction::Wait)
                .expect("turn");
        }
        let expired = trace.borrow().clone();
        assert!(
            expired
                .iter()
                .all(|(_, status)| status == "Status_Staggered"),
            "only the 100 GT windows expire in the first two turns: {expired:?}"
        );
        assert_eq!(expired.len(), 2, "both staggered actors expire once");
        expired
    };

    let a = run();
    let b = run();
    assert_eq!(a, b, "expiry order is reproducible");
    let mut sorted = a.clone();
    sorted.sort();
    assert_eq!(a, sorted, "expiries arrive in entity-id order");
}

#[test]
fn status_elapse_consumes_no_rng() {
    // Two identically seeded contexts: one runs a few turns (elapsing status
    // windows), the other stands still. Their combat streams must agree.
    let run_turns = |elapse: bool, seed: u64| {
        let (mut scheduler, mut ctx, actor) = setup(seed);
        apply(&mut ctx, actor, "Status_Chilled");
        if elapse {
            for _ in 0..3 {
                scheduler.advance_until_ready().unwrap();
                scheduler
                    .take_turn(&mut ctx, actor, TurnAction::Wait)
                    .expect("turn");
            }
        }
        (0..4)
            .map(|_| ctx.stream("combat").next_u32())
            .collect::<Vec<u32>>()
    };
    assert_eq!(
        run_turns(true, 99),
        run_turns(false, 99),
        "status elapse must not draw from the combat stream"
    );
}
