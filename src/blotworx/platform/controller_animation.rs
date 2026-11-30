//! Published motion inputs: native registrations `REL 0x2ebbe0..0x2ec028`,
//! setters `REL 0x30916c`, `0x308a48`, `0x307854`, `0x2212dc`, `0x098694`, `0x098704`.
use anyhow::{ensure, Context, Result};
pub struct Bindings {
    supported: Option<usize>,
    motion: Option<usize>,
    vertical: Option<usize>,
    ledge_jump_direction: Option<usize>,
    slide_facing: Option<usize>,
    slide_slope: Option<usize>,
}
impl Bindings {
    pub fn load(graph: &super::behavior::Document) -> Result<Self> {
        let strings = graph.single("hkbBehaviorGraphStringData")?;
        let names = strings["variableNames"]
            .as_array()
            .context("Missing controller animation variables")?;
        let data = graph.single("hkbBehaviorGraphData")?;
        let infos = data["variableInfos"]
            .as_array()
            .context("Missing controller animation types")?;
        let find = |name: &str, kind: u64| -> Result<Option<usize>> {
            let matches: Vec<_> = names
                .iter()
                .enumerate()
                .filter(|(_, value)| value.as_str() == Some(name))
                .collect();
            ensure!(
                matches.len() <= 1,
                "Ambiguous controller animation variable {name}"
            );
            let Some((index, _)) = matches.first() else {
                return Ok(None);
            };
            ensure!(
                infos.get(*index).and_then(|info| info["type"].as_u64()) == Some(kind),
                "Incorrect controller animation type for {name}"
            );
            Ok(Some(*index))
        };
        Ok(Self {
            supported: find("VAR_SupportedState", 3)?,
            motion: find("VAR_MotionState", 3)?,
            vertical: find("VAR_Y_Velocity", 4)?,
            ledge_jump_direction: find("VAR_LedgeJump_Direction", 3)?,
            slide_facing: find("VAR_Slide_Facing", 4)?,
            slide_slope: find("VAR_Slide_Slope", 4)?,
        })
    }
    pub fn apply(
        &self,
        player: &super::physics::Player,
        state: &mut super::behavior_state::State,
    ) -> Result<()> {
        if let (Some(index), Some(support)) = (self.supported, player.support_state) {
            state.set_integer(index, support as i32)?;
        }
        if let Some(index) = self.motion {
            state.set_integer(index, player.motion_state())?;
        }
        if let Some(index) = self.vertical {
            state.set_real(index, player.animation_velocity[1])?;
        }
        if let Some(index) = self.ledge_jump_direction {
            state.set_integer(index, player.ledge.ledge_jump_direction)?;
        }
        if let Some(index) = self.slide_facing {
            state.set_real(index, player.slide_facing)?;
        }
        if let Some(index) = self.slide_slope {
            state.set_real(index, player.slide_slope)?;
        }
        Ok(())
    }
}
