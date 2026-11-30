//! LogicTimerComponent, PC ac2a00/ac2e90/ac2ff0. TimerSetInterval writes
//! the interval at +40, TimerReset replaces the remaining time at +5c,
//! and TimerForceFire emits outputs without changing the remaining time.
use super::{assets::RuntimeEntity, game_random, logic_timer};
use epic_mickey_lib_rs::scene_file::{Component, Property};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Timers {
    clocks: BTreeMap<(usize, usize), logic_timer::State>,
}

impl Timers {
    pub fn admit(&mut self, entities: &[RuntimeEntity], base: usize, rng: &mut game_random::Pc) {
        for (offset, entity) in entities.iter().enumerate() {
            for (index, component) in entity.components.iter().enumerate() {
                if component.class_name == "LogicTimerComponent" {
                    let mut clock = logic_timer::State::default();
                    Self::reset(&mut clock, component, rng);
                    self.clocks.insert((base + offset, index), clock);
                }
            }
        }
    }

    fn reset(clock: &mut logic_timer::State, component: &Component, rng: &mut game_random::Pc) {
        let number = |name| {
            field(component, name)
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.)
        };
        clock.remaining = if flag(component, "UseRandomInterval") {
            let min = number("MinRandomInterval");
            let max = number("MaxRandomInterval");
            (min + (max - min) * rng.fraction()) as f32
        } else {
            number("TimerInterval") as f32
        };
    }

    pub fn retire(&mut self, owner: usize) {
        self.clocks.retain(|&(entity, _), _| entity != owner);
    }

    pub fn advance(
        &mut self,
        delta: f32,
        entities: &[RuntimeEntity],
        rng: &mut game_random::Pc,
    ) -> Vec<(usize, bool)> {
        let mut outputs = Vec::new();
        for (&(owner, index), clock) in &mut self.clocks {
            let component = &entities[owner].components[index];
            if let Some(high) = clock.advance(delta, flag(component, "TimerDisabled")) {
                outputs.push((owner, high));
                Self::reset(clock, component, rng);
            }
        }
        outputs
    }

    pub fn command(
        &mut self,
        owner: usize,
        name: &str,
        scalar: Option<f32>,
        entity: &mut RuntimeEntity,
        rng: &mut game_random::Pc,
    ) -> anyhow::Result<(Option<bool>, Option<f32>)> {
        let Some(index) = entity
            .components
            .iter()
            .position(|component| component.class_name == "LogicTimerComponent")
        else {
            return Ok((None, None));
        };
        let Some(clock) = self.clocks.get_mut(&(owner, index)) else {
            return Ok((None, None));
        };
        let component = &mut entity.components[index];
        match name {
            "TimerForceFire" => return Ok((Some(clock.force()), None)),
            "TimerIntervalLeft" => return Ok((None, Some(clock.remaining))),
            "TimerReset" => Self::reset(clock, component, rng),
            "TimerEnable" | "TimerDisable" | "TimerToggle" => {
                let disabled = match name {
                    "TimerEnable" => false,
                    "TimerDisable" => true,
                    _ => !flag(component, "TimerDisabled"),
                };
                store(component, "TimerDisabled", "Boolean", disabled.into());
            }
            name => {
                let field = match name {
                    "TimerSetInterval" => "TimerInterval",
                    "TimerSetMinRandomInterval" => "MinRandomInterval",
                    "TimerSetMaxRandomInterval" => "MaxRandomInterval",
                    _ => anyhow::bail!("Unknown PC logic timer command {name}"),
                };
                let scalar = scalar
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| anyhow::anyhow!("Invalid PC timer interval"))?;
                store(component, field, "Float", scalar.into());
            }
        }
        Ok((None, None))
    }

    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({"count": self.clocks.len(), "expirations": self.clocks.values().map(|clock| clock.expirations).sum::<u64>()})
    }
}

fn field<'a>(component: &'a Component, name: &str) -> Option<&'a serde_json::Value> {
    component
        .properties
        .iter()
        .find(|property| property.name == name)
        .map(|property| &property.value)
}

fn flag(component: &Component, name: &str) -> bool {
    field(component, name)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn store(component: &mut Component, name: &str, class: &str, value: serde_json::Value) {
    if let Some(property) = component
        .properties
        .iter_mut()
        .find(|property| property.name == name)
    {
        property.value = value;
    } else {
        component.properties.push(Property::new(
            class.into(),
            name.into(),
            false,
            false,
            false,
            value,
        ));
    }
}
