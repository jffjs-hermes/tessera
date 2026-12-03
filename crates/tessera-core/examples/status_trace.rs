//! Headless, seeded status-model trace.
//!
//! Prints one deterministic transcript of the native status lifecycle over a
//! tiny in-memory fixture:
//!
//! 1. a resisted application rolling on the named `status` stream;
//! 2. stack counting with refresh (Chilled at one, two and five stacks) and
//!    the modifier recompute each stack implies;
//! 3. the stack-threshold follow-up (Chilled -> Frozen, "cannot act");
//! 4. absolute game-time expiry driven by the scheduler's turn seam;
//! 5. save → load restoration of the live instances (duration, stacks, value).
//!
//! The RNG is seeded, so the trace is identical on every run. No content
//! packages, windowing or gameplay input is involved.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, RwLock};

use hecs::Entity;
use tessera_core::blueprints::BlueprintLibrary;
use tessera_core::ecs::{EntityBroker, Part, PartRegistry, PartTypeId};
use tessera_core::effects::{
    PART_STATUS_EFFECTS, StatusEffects, application_chance, install_native_effects,
};
use tessera_core::events::{
    ApplyStatus, LATE, PART_POSITION, Point, Position, SimContext, StatusApplied, StatusExpired,
    stream_label_hash,
};
use tessera_core::recompute::apply_status_modifiers;
use tessera_core::rng::SimRng;
use tessera_core::save::{
    SAVE_FORMAT_VERSION, SaveData, build_save_hooks, load_from_bytes, restore_broker,
    save_to_bytes, snapshot_entities,
};
use tessera_core::stats::{Attributes, PART_ATTRIBUTES};
use tessera_core::turns::{ActorEnergy, Scheduler, TurnAction};
use tessera_core::vfs::MemVfs;
use tessera_core::zone::Zone;

const CONTENT: &str = r##"
[Status_Chilled]
parts.Status    = { name = "Chilled", duration = 500, stacking = "refresh",
                    max_stacks = 5, stacks_to = "Status_Frozen", stacks_to_at = 5,
                    resist_stat = "toughness", tags = ["harmful"] }
parts.Modifiers = { speed_pct = 90 }

[Status_Frozen]
parts.Status    = { name = "Frozen", duration = 300, stacking = "refresh",
                    resist_stat = "toughness", toughness_shortens = true,
                    tags = ["harmful", "control"] }
parts.Modifiers = { stun = 1 }

[Status_Blinded]
parts.Status    = { name = "Blinded", duration = 300, stacking = "refresh",
                    resist_stat = "will", tags = ["harmful"] }
parts.Modifiers = { accuracy = -30 }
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
    Zone::from_cells("status-trace", W, H, Point::new(1, 1), cells)
}

fn store_of(ctx: &SimContext, entity: Entity) -> StatusEffects {
    ctx.broker
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default()
}

fn describe(store: &StatusEffects) -> String {
    let parts: Vec<String> = store
        .statuses()
        .map(|id| {
            let inst = &store.instances(id)[0];
            format!("{} x{} {}GT left", id, inst.stacks, inst.duration_remaining)
        })
        .collect();
    if parts.is_empty() {
        "(none)".to_string()
    } else {
        parts.join(", ")
    }
}

fn main() {
    const SEED: u64 = 42;
    let mut broker = EntityBroker::new();
    let target = broker.spawn();
    broker
        .insert_part(
            target,
            PART_POSITION,
            Box::new(Position { x: 5, y: 4 }) as Box<dyn Part>,
        )
        .unwrap();
    broker
        .insert_part(
            target,
            PART_ATTRIBUTES,
            Box::new(Attributes {
                might: 10,
                agility: 20,
                toughness: 14,
                will: 14,
                intellect: 10,
            }) as Box<dyn Part>,
        )
        .unwrap();

    let mut ctx = SimContext::new(broker, zone(), SimRng::from_seed(SEED));
    install_native_effects(&mut ctx, library());

    let trace = Rc::new(RefCell::new(Vec::new()));
    let sink = trace.clone();
    ctx.register_observer::<StatusApplied>(LATE, move |_, ev| {
        sink.borrow_mut()
            .push(format!("  applied {} stacks={}", ev.status, ev.stacks));
    });
    let sink = trace.clone();
    ctx.register_observer::<StatusExpired>(LATE, move |_, ev| {
        sink.borrow_mut()
            .push(format!("  expired {} (window closed)", ev.status));
    });

    println!("== seeded status trace (seed {SEED}) ==");

    // 1. A potency-carrying application rolls on the named `status` stream.
    // The first draw of a fresh context matches a fresh fork of the seed.
    let mut parent = SimRng::from_seed(SEED);
    let mut expected_status_stream = parent.fork(stream_label_hash("status"));
    let roll = i64::from(expected_status_stream.below(100)) + 1;
    println!(
        "1. Blinded application: potency 70, Will 14 -> chance {}, {roll} rolled on the named \"status\" stream",
        application_chance(70, 14, 2)
    );
    ctx.dispatch(ApplyStatus {
        target,
        status: "Status_Blinded".into(),
        potency: 70,
        value: 0,
    })
    .expect("apply blinded");
    for line in trace.borrow_mut().drain(..) {
        println!("{line}");
    }
    println!(
        "   live: {} | accuracy 75 -> {}",
        describe(&store_of(&ctx, target)),
        apply_status_modifiers(75, &store_of(&ctx, target), "accuracy")
    );

    // 2. Stack counting: each application refreshes the window and adds one
    // stack; the percent modifier is additive percent space (90 -> 80 at two
    // stacks, never compounding).
    println!("2. Chilled stacking (base speed 120):");
    for stacks in 1..=5 {
        ctx.dispatch(ApplyStatus {
            target,
            status: "Status_Chilled".into(),
            potency: 0,
            value: 0,
        })
        .expect("apply chilled");
        let store = store_of(&ctx, target);
        println!(
            "   stack {stacks}: speed -> {} | frozen? {} | live: {}",
            apply_status_modifiers(120, &store, "speed"),
            store.stun_active(),
            describe(&store)
        );
    }
    for line in trace.borrow_mut().drain(..) {
        println!("{line}");
    }

    // 3. Absolute game-time expiry through the scheduler's turn seam: the
    // chilled window was refreshed to 500 GT on the last stack, frozen to 276
    // (Toughness 14 shortens it), blinded to 300.
    println!("3. Scheduler turns elapse the windows (actor speed 100):");
    let mut scheduler = Scheduler::new();
    scheduler.add_actor(target, ActorEnergy::new(100));
    for turn in 1..=3 {
        scheduler.advance_until_ready().unwrap();
        let report = scheduler
            .take_turn(&mut ctx, target, TurnAction::Wait)
            .expect("turn");
        for line in trace.borrow_mut().drain(..) {
            println!("{line}");
        }
        println!(
            "   tick {:>3} turn {turn} action {:?} | live: {}",
            report.tick,
            report.action,
            describe(&store_of(&ctx, target))
        );
    }

    // 4. Save -> load: the live instance snapshot survives the codec exactly.
    println!("4. Save/load restoration:");
    let mut registry = PartRegistry::new();
    tessera_core::kinds::register_all(&mut registry).unwrap();
    tessera_core::effects::register_all(&mut registry).unwrap();
    let hooks = build_save_hooks(&registry).0;
    let before = store_of(&ctx, target);
    let broker = ctx.broker.read().unwrap_or_else(|p| p.into_inner());
    let snapshot = snapshot_entities(&broker, &hooks).expect("snapshot");
    drop(broker);
    let data = SaveData {
        version: SAVE_FORMAT_VERSION,
        zone_id: ctx.map.id.clone(),
        next_entity_bits: snapshot.next_entity_bits,
        entities: snapshot.entities,
        player: None,
        clock: scheduler.ticks(),
        actors: vec![],
        rng: SimRng::from_seed(SEED),
        streams: ctx.streams().clone(),
        player_turns: 0,
        facing: (0, 0),
        pending_windups: Vec::new(),
    };
    let bytes = save_to_bytes(&data).expect("encode");
    let decoded = load_from_bytes(&bytes).expect("decode");
    let restored = restore_broker(&decoded, &hooks).expect("restore");
    let after = restored
        .typed_part::<StatusEffects>(target, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .unwrap_or_default();
    println!("   before: {}", describe(&before));
    println!("   after:  {}", describe(&after));
    println!(
        "   identical instances: {} | save bytes: {} | status stream restored: {}",
        before == after,
        bytes.len(),
        decoded.streams.contains_key("status")
    );
}
