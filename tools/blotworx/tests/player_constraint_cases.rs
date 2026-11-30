use super::*;

#[test]
fn player_constraints_register_and_dispatch_slot_changes() {
    let mut state = State::new(vec![Slot { active: false, handle: 42 }]);
    state.register(10, &[(Kind::Player, 0), (Kind::Buddy, 0)]).unwrap();
    let mut log = Vec::new();
    state
        .set_active(0, true, Some(10), |owner, kind, prev, next| {
            log.push((owner, kind, prev, next));
            Ok(())
        })
        .unwrap();
    assert_eq!(log, vec![(10, Kind::Player, 0, 42), (10, Kind::Buddy, 0, 42)]);
    assert_eq!(state.dispatches, 2);
}
