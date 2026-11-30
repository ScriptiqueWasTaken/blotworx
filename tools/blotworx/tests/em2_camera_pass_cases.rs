use super::*;

#[test]
fn camera_pass_look_ahead_and_reset_modes() {
    let mut state = State::default();
    state.modes = 1 | 8 | 32;
    state.look_ahead(true, [0.5, 1.5]).unwrap();
    assert!(state.look_ahead_active);
    assert_eq!(state.look_ahead_soft, [0.5, 1.5]);
    state.deactivate_reset_mode(1).unwrap();
    state.deactivate_reset_mode(32).unwrap();
    assert_eq!(state.modes, 8);
    assert!(state.deactivate_reset_mode(8).is_err());
}
