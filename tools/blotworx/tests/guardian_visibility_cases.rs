use super::*;

#[derive(Default)]
struct VisTrace(Vec<bool>);

impl Effects for VisTrace {
    fn recompute(&mut self) -> Result<bool> {
        Ok(false)
    }
    fn present(&mut self, visible: bool) -> Result<()> {
        self.0.push(visible);
        Ok(())
    }
}

#[test]
fn guardian_visibility_presents_only_when_both_enabled_and_visible() {
    let mut state = State::default();
    let mut fx = VisTrace::default();
    state.set_enabled(false, &mut fx).unwrap();
    assert_eq!(fx.0, vec![false]);
    state.set_visible(false, &mut fx).unwrap();
    assert_eq!(fx.0, vec![false]);
    state.set_visible(true, &mut fx).unwrap();
    assert_eq!(fx.0, vec![false]);
    state.set_enabled(true, &mut fx).unwrap();
    assert_eq!(fx.0, vec![false, true]);
    state.set_visible(false, &mut fx).unwrap();
    assert_eq!(fx.0, vec![false, true, false]);
}
