use super::*;

struct MockReceiver {
    live: bool,
    constrained: bool,
    released: Vec<f32>,
}

impl Receiver for MockReceiver {
    fn target_live(&mut self, _target: u32) -> Result<bool> {
        Ok(self.live)
    }
    fn yaw_constrained(&mut self) -> Result<bool> {
        Ok(self.constrained)
    }
    fn release_yaw(&mut self, duration: f32) -> Result<()> {
        self.released.push(duration);
        Ok(())
    }
}

#[test]
fn clear_releases_yaw_when_live_and_unconstrained() {
    let mut focus = Focus { target: 7, active: true, ..Focus::default() };
    let mut rx = MockReceiver { live: true, constrained: false, released: Vec::new() };
    focus.clear(&mut rx).unwrap();
    assert_eq!(focus.target, 0);
    assert!(!focus.active);
    assert_eq!(rx.released, vec![f32::MAX]);
}

#[test]
fn set_speed_accepts_above_sentinel_and_rejects_nan() {
    let mut focus = Focus::default();
    focus.set_speed(2.5).unwrap();
    assert_eq!(focus.speed, 2.5);
    assert!(focus.set_speed(f32::NAN).is_err());
}
