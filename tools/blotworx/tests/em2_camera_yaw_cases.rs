use super::*;

#[test]
fn yaw_release_tunes_spring_with_verified_precision() {
    let settings = BTreeMap::new();
    let mut state = State::new(&settings).unwrap();
    assert!(state.release(0.25, None).is_err());
    state.release(0.25, Some(Precision::Single)).unwrap();
    assert_eq!(state.spring.stiffness, 0.25);
    assert_eq!(state.spring.velocity, 0.0);
}
