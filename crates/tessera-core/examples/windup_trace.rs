//! Headless, seeded telegraphed-wind-up demo.
//!
//! Runs the native scheduler over a tiny fixture (a wind-up slam, a stagger
//! status, and a second winder) and prints the event trace for three
//! scenarios:
//!
//! 1. a telegraphed action that starts and completes on the first eligible
//!    turn at/after its deadline;
//! 2. a stagger that interrupts the telegraph (the consumed turn is the
//!    interrupt; nothing is spent and nothing resolves);
//! 3. a death that cancels a pending telegraph.
//!
//! No windowing, no content packages: the fixture blueprint is in-memory and
//! the RNG is seeded, so the trace is identical on every run.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, PartRegistry, PartTypeId};
use tessera_core::effects::{grant_ability_resources, install_native_effects};
use tessera_core::events::{
    ApplyStatus, Death, LATE, PART_POSITION, Point, Position, SimContext, TakeDamage,
};
use tessera_core::rng::SimRng;
use tessera_core::turns::{ActorEnergy, Scheduler, TurnAction};
use tessera_core::windup::{WindupCancelled, WindupCompleted, WindupInterrupted, WindupStarted};
use tessera_core::zone::Zone;

fn library() -> Arc<RwLock<BlueprintLibrary>> {
    use tessera_core::vfs::MemVfs;
    let vfs = MemVfs::new().with(
        "blueprints/windup-demo.toml",
        r##"
[Ability_TestSlam]
parts.Ability = { name = "Test Slam", kind = "active", target = "adjacent" }
parts.Charges = { max = 2, recharge = 2000 }
parts.WindUp  = { duration = 100 }
parts.Damage  = { lo = 5, hi = 9, dtype = "blunt", stat = "might", acc_bonus = 10 }

[Status_Staggered]
parts.Status    = { name = "Staggered", duration = 100, stacking = "refresh" }
parts.Modifiers = { skip_turns = 1 }
"##,
    );
    let mut registry = PartRegistry::new();
    tessera_core::kinds::register_all(&mut registry).unwrap();
    tessera_core::effects::register_all(&mut registry).unwrap();
    let lib = BlueprintLibrary::load(&vfs, &registry).expect("fixture library");
    Arc::new(RwLock::new(lib))
}

fn zone() -> Zone {
    const W: usize = 10;
    const H: usize = 6;
    let cells = vec!["terrain.floor".to_string(); W * H];
    Zone::from_cells("windup-demo", W, H, Point::new(1, 1), cells)
}

struct World {
    ctx: SimContext,
    actor: Entity,
    target: Entity,
    trace: Rc<RefCell<Vec<String>>>,
}

fn world() -> World {
    let lib = library();
    let mut broker = EntityBroker::new();
    let actor = broker.spawn();
    broker
        .insert_part(actor, PART_POSITION, Box::new(Position { x: 4, y: 2 }))
        .unwrap();
    broker
        .insert_part(
            actor,
            tessera_core::effects::PART_ABILITIES,
            Box::new(tessera_core::effects::Abilities {
                list: vec!["Ability_TestSlam".into()],
            }),
        )
        .unwrap();
    let target = broker.spawn();
    broker
        .insert_part(target, PART_POSITION, Box::new(Position { x: 5, y: 2 }))
        .unwrap();
    grant_ability_resources(&mut broker, &lib.read().unwrap(), actor, "Ability_TestSlam")
        .expect("grant");

    let mut ctx = SimContext::new(broker, zone(), SimRng::from_seed(7));
    install_native_effects(&mut ctx, lib);

    let trace = Rc::new(RefCell::new(Vec::new()));
    let sink = trace.clone();
    ctx.register_observer::<WindupStarted>(LATE, move |c, ev| {
        sink.borrow_mut().push(format!(
            "tick={:<4} WindupStarted   {} -> {}",
            c.clock(),
            ev.ability,
            ev.target.to_bits().get()
        ));
    });
    let sink = trace.clone();
    ctx.register_observer::<WindupCompleted>(LATE, move |c, ev| {
        sink.borrow_mut().push(format!(
            "tick={:<4} WindupCompleted {}",
            c.clock(),
            ev.ability
        ));
    });
    let sink = trace.clone();
    ctx.register_observer::<WindupInterrupted>(LATE, move |c, ev| {
        sink.borrow_mut().push(format!(
            "tick={:<4} WindupInterrupted reason={}",
            c.clock(),
            ev.reason
        ));
    });
    let sink = trace.clone();
    ctx.register_observer::<WindupCancelled>(LATE, move |c, ev| {
        sink.borrow_mut().push(format!(
            "tick={:<4} WindupCancelled reason={}",
            c.clock(),
            ev.reason
        ));
    });
    let sink = trace.clone();
    ctx.register_observer::<TakeDamage>(LATE, move |c, ev| {
        sink.borrow_mut().push(format!(
            "tick={:<4} TakeDamage      {} {}",
            c.clock(),
            ev.amount,
            ev.dtype
        ));
    });

    World {
        ctx,
        actor,
        target,
        trace,
    }
}

fn drain(label: &str, w: &mut World) {
    println!("== {label} ==");
    for line in w.trace.borrow().iter() {
        println!("  {line}");
    }
    w.trace.borrow_mut().clear();
    println!();
}

fn main() {
    // 1. Start and completion: speed 100, duration 100 -> start at tick 0,
    //    completion on the first scheduled turn at/after tick 100.
    let mut w = world();
    let mut sched = Scheduler::new();
    sched.add_actor(w.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    let start = sched
        .take_turn(
            &mut w.ctx,
            w.actor,
            TurnAction::UseAbility { target: w.target },
        )
        .expect("start turn");
    sched.advance_until_ready().unwrap();
    let complete = sched
        .take_turn(&mut w.ctx, w.actor, TurnAction::Wait)
        .expect("completion turn");
    println!(
        "scenario 1: start={:?} completion={:?}",
        start.windup, complete.windup
    );
    drain("telegraph start -> completion", &mut w);
    let charges = w
        .ctx
        .broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<tessera_core::abilities::AbilityResources>(
            w.actor,
            &PartTypeId::new(tessera_core::abilities::PART_ABILITY_RESOURCES),
        )
        .and_then(|p| p.state("Ability_TestSlam").map(|s| s.charges))
        .unwrap_or(-1);
    println!("scenario 1: charges after completion = {charges} (started 2)\n");

    // 2. Stagger interrupt: the winder's next turn is consumed by the stagger,
    //    which ends the telegraph without resolving it. The winder runs at
    //    speed 150 so its next turn lands inside the 100 GT stagger window.
    let mut w = world();
    let mut sched = Scheduler::new();
    sched.add_actor(w.actor, ActorEnergy::at_threshold(150));
    sched.advance_until_ready().unwrap();
    sched
        .take_turn(
            &mut w.ctx,
            w.actor,
            TurnAction::UseAbility { target: w.target },
        )
        .expect("start turn");
    w.ctx
        .dispatch(ApplyStatus {
            target: w.actor,
            status: "Status_Staggered".into(),
            potency: 0,
            value: 0,
        })
        .expect("stagger");
    sched.advance_until_ready().unwrap();
    let interrupted = sched
        .take_turn(&mut w.ctx, w.actor, TurnAction::Wait)
        .expect("staggered turn");
    println!("scenario 2: windup={:?}", interrupted.windup);
    drain("telegraph start -> stagger interrupt", &mut w);

    // 3. Death cancel: a pending telegraph ends with `reason=death` and no
    //    resource commit.
    let mut w = world();
    let mut sched = Scheduler::new();
    sched.add_actor(w.actor, ActorEnergy::at_threshold(100));
    sched.advance_until_ready().unwrap();
    sched
        .take_turn(
            &mut w.ctx,
            w.actor,
            TurnAction::UseAbility { target: w.target },
        )
        .expect("start turn");
    w.ctx.dispatch(Death { target: w.actor }).expect("death");
    drain("telegraph start -> death cancel", &mut w);
}
