//! Applied statuses are persistent state: a save must carry every live
//! instance's duration window, stack counter, payload value, tags and
//! modifiers, and a load must restore them byte-for-byte.
//!
//! The tests drive the real codec (`snapshot_entities` → `save_to_bytes` →
//! `load_from_bytes` → `restore_broker`) with the engine's whitelist hooks, and
//! pin the version contract: the format is v4, so a v3 header (written before
//! status persistence and the mid-telegraph snapshot landed) is rejected as
//! `UnsupportedVersion` rather than silently loaded without its statuses.

use std::collections::BTreeMap;

use tessera_core::ecs::{EntityBroker, Part, PartRegistry, PartTypeId};
use tessera_core::effects::{
    Modifiers, PART_STATUS_EFFECTS, StatusEffects, register_all as register_effect_parts,
};
use tessera_core::events::{PART_POSITION, Position};
use tessera_core::kinds::Stacking;
use tessera_core::rng::SimRng;
use tessera_core::save::{
    SAVE_FORMAT_VERSION, SaveData, SaveError, build_save_hooks, load_from_bytes, restore_broker,
    save_to_bytes, snapshot_entities,
};

fn modifiers(text: &str) -> Modifiers {
    let anchored = format!("payload = {text}");
    let value: toml::Value = toml::from_str(&anchored).expect("modifier toml");
    value
        .get("payload")
        .expect("payload key")
        .clone()
        .try_into()
        .expect("modifiers")
}

fn registry() -> PartRegistry {
    let mut registry = PartRegistry::new();
    tessera_core::kinds::register_all(&mut registry).unwrap();
    register_effect_parts(&mut registry).unwrap();
    registry
}

/// Snapshot a broker through the engine whitelist into a full `SaveData`.
fn save_of(broker: &EntityBroker) -> SaveData {
    let (hooks, _scripts) = build_save_hooks(&registry());
    let snapshot = snapshot_entities(broker, &hooks).expect("snapshot");
    SaveData {
        version: SAVE_FORMAT_VERSION,
        zone_id: "status-save".into(),
        next_entity_bits: snapshot.next_entity_bits,
        entities: snapshot.entities,
        player: None,
        clock: 700,
        actors: vec![],
        rng: SimRng::from_seed(21),
        streams: BTreeMap::new(),
        player_turns: 3,
        facing: (1, 0),
        pending_windups: Vec::new(),
    }
}

/// The fixture world: one entity with a three-stack Chilled carrying a payload
/// value and a partly elapsed window, one entity with a Blinded modifier.
fn fixture() -> (EntityBroker, hecs::Entity, hecs::Entity) {
    let mut broker = EntityBroker::new();
    let chilled = broker.spawn();
    broker
        .insert_part(
            chilled,
            PART_POSITION,
            Box::new(Position { x: 3, y: 4 }) as Box<dyn Part>,
        )
        .unwrap();
    let mut store = StatusEffects::new();
    for _ in 0..3 {
        store.apply_counting(
            "Status_Chilled",
            500,
            Stacking::Refresh,
            &["harmful".to_string()],
            modifiers("{ speed_pct = 90 }"),
            5,
            77,
            0,
        );
    }
    // Partly elapsed: the saved window is the remaining duration, not the
    // authored one.
    store.elapse(120);
    broker
        .insert_part(
            chilled,
            PART_STATUS_EFFECTS,
            Box::new(store) as Box<dyn Part>,
        )
        .unwrap();

    let blinded = broker.spawn();
    let mut blind_store = StatusEffects::new();
    blind_store.apply_counting(
        "Status_Blinded",
        300,
        Stacking::Refresh,
        &[],
        modifiers("{ accuracy = -30 }"),
        0,
        0,
        0,
    );
    broker
        .insert_part(
            blinded,
            PART_STATUS_EFFECTS,
            Box::new(blind_store) as Box<dyn Part>,
        )
        .unwrap();
    (broker, chilled, blinded)
}

fn store_of(broker: &EntityBroker, entity: hecs::Entity) -> StatusEffects {
    broker
        .typed_part::<StatusEffects>(entity, &PartTypeId::new(PART_STATUS_EFFECTS))
        .cloned()
        .expect("status store")
}

#[test]
fn status_instances_round_trip_with_stacks_value_and_remaining_duration() {
    let (broker, chilled, blinded) = fixture();
    let before_chilled = store_of(&broker, chilled);
    let before_blinded = store_of(&broker, blinded);
    assert_eq!(before_chilled.stacks("Status_Chilled"), 3);
    assert_eq!(before_chilled.value("Status_Chilled"), 77);
    assert_eq!(
        before_chilled.instances("Status_Chilled")[0].duration_remaining,
        380
    );

    let data = save_of(&broker);
    // The store is a whitelisted part: it is in the snapshot by name.
    assert!(
        data.entities
            .iter()
            .flat_map(|e| e.parts.iter())
            .any(|(name, _)| name == PART_STATUS_EFFECTS),
        "StatusEffects must be whitelisted into the save"
    );

    let bytes = save_to_bytes(&data).expect("encode");
    let loaded = load_from_bytes(&bytes).expect("decode");
    let (hooks, _scripts) = build_save_hooks(&registry());
    let restored = restore_broker(&loaded, &hooks).expect("restore");

    assert_eq!(store_of(&restored, chilled), before_chilled);
    assert_eq!(store_of(&restored, blinded), before_blinded);
    // The counters, not just the presence, survive.
    let after = store_of(&restored, chilled);
    assert_eq!(after.stacks("Status_Chilled"), 3);
    assert_eq!(after.value("Status_Chilled"), 77);
    assert_eq!(after.instances("Status_Chilled")[0].duration_remaining, 380);
    assert_eq!(
        after.instances("Status_Chilled")[0].tags,
        vec!["harmful".to_string()]
    );
    let restored_mods = &after.instances("Status_Chilled")[0].modifiers;
    assert_eq!(
        restored_mods.get("speed"),
        Some(tessera_core::effects::AddPct { add: 0, pct: 90 })
    );
}

#[test]
fn a_v3_save_is_rejected_as_unsupported() {
    let (broker, _c, _b) = fixture();
    let mut bytes = save_to_bytes(&save_of(&broker)).expect("encode");
    // Patch the plaintext header version back to the previous format.
    bytes[4..8].copy_from_slice(&3u32.to_le_bytes());
    match load_from_bytes(&bytes) {
        Err(SaveError::UnsupportedVersion { found, supported }) => {
            assert_eq!(found, 3);
            assert_eq!(supported, SAVE_FORMAT_VERSION);
        }
        other => panic!("v3 must be rejected as UnsupportedVersion, got {other:?}"),
    }
}

#[test]
fn malformed_status_instance_fails_closed_on_restore() {
    let (broker, _c, _b) = fixture();
    let hooks = build_save_hooks(&registry()).0;
    let bad: toml::Value = toml::from_str(
        r#"
applied = { Status_Chilled = [ { seq = 0, duration_remaining = 100, stacks = 2, bogus = 1 } ] }
next_seq = 1
"#,
    )
    .expect("toml");
    let err = match hooks.restore(&PartTypeId::new(PART_STATUS_EFFECTS), &bad) {
        Ok(_) => panic!("an unknown instance field must fail closed"),
        Err(err) => err,
    };
    assert!(matches!(err, SaveError::PartRestore { name, .. } if name == PART_STATUS_EFFECTS));
    assert!(save_of(&broker).entities.len() >= 2);
}
