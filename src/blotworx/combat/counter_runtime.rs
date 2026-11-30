//! Retail `PaintThinnerCounterComponent` stimulus & state-transition runtime
//! (`REL 0x361db4..0x365000`), paired with `BEH_NPCPuddle` (`REL 0x068df0..0x0691f0`).

use super::assets::World;
use anyhow::Result;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct State {
    pub(super) states: BTreeMap<usize, u32>,
    pub hits: u64,
    pub changes: u64,
}

impl World {
    pub(super) fn initialize_counter_runtime(&mut self) {
        self.counter_runtime.states = self
            .paint_counters
            .iter()
            .map(|(&id, c)| (id, c.status()))
            .collect();
    }

    pub(super) fn apply_counter_stimulus(
        &mut self,
        entity: usize,
        stimuli: &[(u32, f32)],
        self_hit: bool,
    ) -> Result<()> {
        let Some(counter) = self.paint_counters.get(&entity) else {
            return Ok(());
        };
        let component = self.entities[entity]
            .components
            .iter()
            .find(|c| c.class_name == "PaintThinnerCounterComponent")
            .unwrap();
        let force = component
            .properties
            .iter()
            .any(|p| p.name == "ForceInvulnerable" && p.value.as_bool() == Some(true));
        if force
            || self
                .counter_materials
                .get(&entity)
                .is_some_and(|m| m.invulnerable_remaining > 0.)
        {
            return Ok(());
        }
        let duration = component
            .properties
            .iter()
            .find(|p| p.name == "InvulnerableDuration")
            .and_then(|p| p.value.as_f64())
            .unwrap_or(0.) as f32;
        if let Some(change) = counter.prepare_stimulus(stimuli, 1., self_hit)? {
            self.counter_runtime
                .states
                .entry(entity)
                .or_insert(counter.status());
            if change.scaled_amount != 0. {
                self.paint_counters.get_mut(&entity).unwrap().value = change.value;
                self.counter_runtime.hits += 1;
                self.advance_counter_materials(entity..entity + 1);
                self.activate_counter_impact(entity, change.scaled_amount)?;
                if self.paint_counters[&entity].status() == self.counter_runtime.states[&entity] {
                    self.counter_actor_effect(entity, &["spatterimpactfx", "fx_npc_hit"], false);
                }
                if let Some(material) = self.counter_materials.get_mut(&entity) {
                    material.invulnerable_remaining = duration;
                }
                let previous = self.counter_runtime.states[&entity];
                let current = self.paint_counters[&entity].status();
                self.publish_counter_state(entity, previous, current)?;
            }
        }
        Ok(())
    }

    fn counter_actor_effect(&mut self, entity: usize, candidates: &[&str], detached: bool) {
        if !self.entities[entity].has_character_body() {
            return;
        }
        let Some(templates) = self.entities[entity]
            .components
            .iter()
            .find(|component| component.class_name == "FXComponent")
            .and_then(|component| component.properties.iter().find(|p| p.name == "FXTemplate"))
            .and_then(|property| property.value.as_array())
        else {
            return;
        };
        let Some(name) = candidates.iter().copied().find(|name| {
            templates.iter().any(|value| {
                value
                    .as_str()
                    .is_some_and(|template| template.eq_ignore_ascii_case(name))
            })
        }) else {
            return;
        };
        let result = if detached {
            self.start_one_shot_effect(entity, name)
        } else {
            self.dispatch_animation_emitter(entity, 0x214, name)
        };
        if let Err(error) = result {
            log::debug!(
                "Counter actor effect {} -> {name}: {error:#}",
                self.entities[entity].name
            );
        }
    }

    pub(super) fn advance_counter_states(&mut self) -> Result<()> {
        let changes = self
            .paint_counters
            .iter()
            .filter_map(|(&id, c)| {
                let previous = self
                    .counter_runtime
                    .states
                    .get(&id)
                    .copied()
                    .unwrap_or(c.status());
                (c.status() != previous).then_some((id, previous, c.status()))
            })
            .collect::<Vec<_>>();
        for (entity, previous, current) in changes {
            self.publish_counter_state(entity, previous, current)?;
        }
        Ok(())
    }

    fn publish_counter_state(&mut self, entity: usize, previous: u32, current: u32) -> Result<()> {
        if previous == current || self.removed_entities.contains(&entity) {
            return Ok(());
        }
        self.counter_runtime.states.insert(entity, current);
        self.paint_counters
            .get_mut(&entity)
            .unwrap()
            .published_status = current;
        self.counter_runtime.changes += 1;
        // Remove the converted-team outcome before publishing a death.
        if (previous == 1) != (current == 1) && self.ai_brains.contains_key(&entity) {
            self.emit_entity_output(entity, "OnTeamChanged", entity);
        }
        let body_publishes_completion = self.model_paint.contains_key(&entity);
        if current == 2 {
            self.counter_actor_effect(entity, &["blotlingpuddle_fx_small", "puddlesplash"], true);
            if !body_publishes_completion {
                self.emit_entity_output(entity, "OnFullySketched", self.player_entity);
            }
            self.emit_entity_output(entity, "OnCharacterPuddled", self.player_entity);
            let zero = self.entities[entity]
                .components
                .iter()
                .filter(|c| c.class_name == "PaintThinnerCounterComponent")
                .any(|c| {
                    c.properties
                        .iter()
                        .any(|p| p.name == "SendZeroHPEvent" && p.value.as_bool() == Some(true))
                });
            if zero {
                let actions = self.component_events.receive_zero_health(
                    entity,
                    true,
                    self.animation_time,
                )?;
                self.execute_component_events(actions)?;
                if let Err(error) = self.receive_death_rewards(entity, 2) {
                    log::debug!(
                        "Death reward counter receiver {}: {error:#}",
                        self.entities[entity].name
                    );
                }
                self.emit_entity_output(entity, "OnDeath", self.player_entity);
            }
            // REL 0x068df0..0x0691f0 (BEH_NPCPuddle): only actors with
            // SendZeroHPEvent (enemies) are retired; friendly NPCs stay visible
            // and puddle in place until repainted.
            if zero && self.ai_brains.contains_key(&entity) {
                self.set_entity_hidden(entity, true)?;
            }
        } else {
            if previous == 2 {
                if self.ai_brains.contains_key(&entity) {
                    self.set_entity_hidden(entity, false)?;
                }
                self.emit_entity_output(entity, "OnCharacterRestored", self.player_entity);
            }
            if current == 1 {
                self.counter_actor_effect(
                    entity,
                    &[
                        "fx_turn_good_gremlin",
                        "fx_turn_good_seer",
                        "fx_turn_good",
                        "fx_turn_good_shared",
                    ],
                    false,
                );
                if !body_publishes_completion {
                    self.emit_entity_output(entity, "OnFullyPainted", self.player_entity);
                }
                self.emit_entity_output(entity, "OnCharacterPainted", self.player_entity);
            }
        }
        Ok(())
    }
}
