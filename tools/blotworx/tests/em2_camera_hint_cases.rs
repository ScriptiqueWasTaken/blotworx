use super::*;

#[derive(Default)]
struct MockHintReceiver {
    released: Vec<f32>,
    snaps: Vec<(usize, f32)>,
}

impl Receiver for MockHintReceiver {
    fn check(&mut self, _call: Call) -> Result<()> {
        Ok(())
    }
    fn release_yaw(&mut self, duration: f32) -> Result<()> {
        self.released.push(duration);
        Ok(())
    }
    fn snap(&mut self, axis: usize, value: f32) -> Result<()> {
        self.snaps.push((axis, value));
        Ok(())
    }
}

#[test]
fn set_and_force_hints_update_yaw_dirty_and_snaps() {
    let mut hints = Hints::default();
    let mut rx = MockHintReceiver::default();
    hints.set([0.0, 1.25, 0.0, 0.0, 0.0], &mut rx).unwrap();
    assert!(hints.yaw_dirty);
    assert_eq!(hints.hints[1].value, 1.25);
    assert_eq!(rx.released, vec![f32::MAX]);
    hints.force([1.0, HIGH, -f32::MAX, 0.0, 0.0], [9.0, 2.0, 3.0, 4.0, 5.0], &mut rx).unwrap();
    assert_eq!(rx.snaps, vec![(0, 1.0), (1, 2.0), (3, 0.0), (4, 0.0)]);
}
