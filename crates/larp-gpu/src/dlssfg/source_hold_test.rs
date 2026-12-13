use std::sync::{Arc, Weak};

use super::retire_collect;

#[test]
fn private_fence_holds_base_overlay_hudless_lease_and_mvfg_history_until_completed() {
    let mut retiring: Vec<(u64, Box<dyn std::any::Any + Send>)> = Vec::new();

    // Frame 1 sources: base texture, two overlay planes, hudless GPU lease, and MVFG history pair.
    let base = Arc::new(());
    let over_a = Arc::new(());
    let over_b = Arc::new(());
    let hudless_lease = Arc::new(());
    let history_depth = Arc::new(());
    let history_vectors = Arc::new(());

    let witnesses: [Weak<()>; 6] = [
        Arc::downgrade(&base),
        Arc::downgrade(&over_a),
        Arc::downgrade(&over_b),
        Arc::downgrade(&hudless_lease),
        Arc::downgrade(&history_depth),
        Arc::downgrade(&history_vectors),
    ];

    retiring.push((
        1,
        Box::new((
            base,
            vec![over_a, over_b],
            Some(hudless_lease),
            Some([history_depth, history_vectors]),
        )),
    ));

    // Frame 2 replaces MVFG history on fence value 2 while frame 1 is still in flight.
    let next_depth = Arc::new(());
    let next_vectors = Arc::new(());
    let next_witnesses = [Arc::downgrade(&next_depth), Arc::downgrade(&next_vectors)];
    retiring.push((2, Box::new(Some([next_depth, next_vectors]))));

    // Before fence 1 completes: every resource stays alive.
    retire_collect(&mut retiring, 0);
    assert!(witnesses.iter().all(|w| w.strong_count() == 1));
    assert!(next_witnesses.iter().all(|w| w.strong_count() == 1));

    // Fence 1 completes: frame 1's sources, hudless lease, and old MVFG history are released,
    // while frame 2's replacement history stays pinned until fence 2 completes.
    retire_collect(&mut retiring, 1);
    assert!(witnesses.iter().all(|w| w.strong_count() == 0));
    assert!(next_witnesses.iter().all(|w| w.strong_count() == 1));
    assert_eq!(retiring.len(), 1);

    // Fence 2 completes: frame 2's history is released cleanly.
    retire_collect(&mut retiring, 2);
    assert!(next_witnesses.iter().all(|w| w.strong_count() == 0));
    assert!(retiring.is_empty());
}
