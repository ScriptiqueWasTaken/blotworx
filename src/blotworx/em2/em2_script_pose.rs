//! PC Lua transform wrappers 0x9598e0, 0x9597f0, and 0x9ca940.
//! SetTransformation detaches at 0x96ec29, publishes position and rotation,
//! and resets movement owners. This adapter admits non-physics transform
//! owners. Body warps, authored bone sockets and PC rounding remain separate.
use super::{assets::RuntimeEntity, model_body_binding, native_transform_record};
use crate::render_support::viewport3d::GpuDrawCommand;
use anyhow::{ensure, Result};
use std::collections::{BTreeMap, BTreeSet};

struct Parent {
    owner: usize,
    position: [f32; 3],
    rotation: [f32; 9],
}

#[derive(Default)]
pub(super) struct State {
    parents: BTreeMap<usize, Parent>,
    changed: BTreeSet<usize>,
    draw_bindings: BTreeMap<usize, Vec<(usize, [f32; 16])>>,
    transforms: u64,
    parent_changes: u64,
}

fn has_transform(entity: &RuntimeEntity) -> bool {
    entity.components.iter().any(|component| component.class_name == "JPSTransformationComponent")
}

pub(super) fn position(entity: &RuntimeEntity) -> Option<[f32; 3]> {
    has_transform(entity).then(|| entity.transform[12..15].try_into().unwrap())
}

fn admit_child(entity: &RuntimeEntity) -> Result<()> {
    ensure!(
        !entity.components.iter().any(|component| component.class_name.starts_with("Physics")),
        "EM2 transform writes for physics owners require native body relocation"
    );
    admit_hierarchy(entity)
}

fn admit_hierarchy(entity: &RuntimeEntity) -> Result<()> {
    let transform = entity.components.iter().find(|component| component.class_name == "JPSTransformationComponent");
    if let Some(transform) = transform {
        ensure!(
            entity.transform_parent_id()?.is_none()
                && !transform.properties.iter().any(|property| {
                    matches!(property.name.as_str(), "Parent Entity Name" | "Bone Attach Name")
                        && property.value.as_str().is_some_and(|name| !name.is_empty())
                }),
            "EM2 authored hierarchy changes require the existing parent or socket binding"
        );
    }
    Ok(())
}

fn set_pose(entity: &mut RuntimeEntity, position: [f32; 3], rotation: [f32; 9]) {
    entity.runtime_rotation = rotation;
    entity.transform = super::render_transform::from_entity(rotation, position, entity.authored_scale);
}

impl State {
    pub(super) fn patrol_pose(&mut self, entities: &mut [RuntimeEntity], owner: usize,
        position: [f32; 3], rotation: [f32; 9],
    ) {
        set_pose(&mut entities[owner], position, rotation);
        self.changed.insert(owner);
    }

    pub(super) fn teleport(
        &mut self, entities: &mut [RuntimeEntity], owner: usize,
        position: [f32; 3], rotation: [f32; 9], character: bool,
    ) -> Result<()> {
        let entity = &mut entities[owner];
        if !has_transform(entity) { return Ok(()); }
        if character { admit_hierarchy(entity)?; } else { admit_child(entity)?; }
        ensure!(position.iter().chain(&rotation).all(|value| value.is_finite()), "Nonfinite EM2 teleport");
        self.parents.remove(&owner);
        set_pose(entity, position, rotation);
        self.changed.insert(owner);
        self.transforms += 1;
        Ok(())
    }

    pub(super) fn set_transform(
        &mut self, entities: &mut [RuntimeEntity], owner: usize,
        position: [f32; 4], mut facing: [f32; 4],
    ) -> Result<()> {
        let entity = &mut entities[owner];
        if !has_transform(entity) { return Ok(()); }
        admit_child(entity)?;
        ensure!(position.iter().chain(&facing).all(|value| value.is_finite()), "Nonfinite EM2 transform");
        // PC 0x959864..0x9598ae only normalizes a positive XYZ norm.
        // (0, 0, 0) proceeds to the yaw/pitch converter and yields identity.
        let length_squared = (facing[0] * facing[0] + facing[1] * facing[1]) + facing[2] * facing[2];
        if length_squared > 0. {
            let length = length_squared.sqrt();
            facing[..3].iter_mut().for_each(|axis| *axis /= length);
        }
        let rotation = super::facing_rotation::from_direction(facing)?;
        self.parents.remove(&owner);
        set_pose(entity, position[..3].try_into().unwrap(), rotation);
        self.changed.insert(owner);
        self.transforms += 1;
        Ok(())
    }

    pub(super) fn set_parent(
        &mut self, entities: &[RuntimeEntity], child: usize, parent: Option<usize>,
    ) -> Result<()> {
        let entity = &entities[child];
        let Some(world_position) = position(entity) else { return Ok(()); };
        admit_child(entity)?;
        if self.parents.get(&child).map(|binding| binding.owner) == parent { return Ok(()); }
        if let Some(parent) = parent {
            if !has_transform(&entities[parent]) { return Ok(()); }
            let mut ancestor = Some(parent);
            while let Some(owner) = ancestor {
                ensure!(owner != child, "Cyclic EM2 transform parenting");
                ancestor = self.parents.get(&owner).map(|binding| binding.owner);
            }
            let cache = super::rotator_runtime::parent_cache(&entities[parent]);
            let (position, rotation) = native_transform_record::local_pose(&cache, world_position, &entity.runtime_rotation);
            self.parents.insert(child, Parent { owner: parent, position, rotation });
        } else {
            self.parents.remove(&child);
        }
        self.parent_changes += 1;
        Ok(())
    }

    pub(super) fn advance(&mut self, entities: &mut [RuntimeEntity]) {
        let mut visited = BTreeSet::new();
        for &child in self.parents.keys() {
            update_parent_pose(child, &self.parents, entities, &mut visited, &mut self.changed);
        }
    }

    pub(super) fn retire(&mut self, owner: usize) {
        self.parents.remove(&owner);
        self.parents.retain(|_, parent| parent.owner != owner);
        self.changed.remove(&owner);
        self.draw_bindings.remove(&owner);
    }

    pub(super) fn apply_draws(
        &mut self, entities: &[RuntimeEntity], keys: &[(usize, u32)],
        draws: &mut [GpuDrawCommand], sources: &[model_body_binding::DrawSource],
    ) -> Result<()> {
        // A source's original draw transforms are captured once. Every update
        // replaces the entity delta, so moving parents cannot accumulate drift.
        while let Some(&owner) = self.changed.first() {
            let entity = &entities[owner];
            let key = keys[owner];
            let bindings = self.draw_bindings.entry(owner).or_insert_with(|| {
                draws.iter().zip(sources).enumerate()
                    .filter(|(_, (_, source))| (source.scene, source.entity) == key)
                    .map(|(index, (draw, _))| (index, draw.trans_mat))
                    .collect()
            });
            let rigid = |rotation, transform: &[f32; 16]| {
                super::render_transform::from_entity(rotation, transform[12..15].try_into().unwrap(), 1.)
            };
            let initial = rigid(entity.authored_rotation, &entity.authored_transform);
            let current = rigid(entity.runtime_rotation, &entity.transform);
            let delta = model_body_binding::delta(&initial, &current)?;
            for &(index, original) in bindings.iter() {
                draws[index].trans_mat = super::havok_2012_geometry::compose(&delta, &original);
            }
            self.changed.remove(&owner);
        }
        Ok(())
    }

    pub(super) fn summary(&self, entities: &[RuntimeEntity]) -> serde_json::Value {
        serde_json::json!({
            "transforms": self.transforms, "parent_changes": self.parent_changes,
            "attachments": self.parents.iter().map(|(&child, parent)| serde_json::json!({
                "child": entities[child].name, "parent": entities[parent.owner].name,
                "position": &entities[child].transform[12..15],
                "parent_position": &entities[parent.owner].transform[12..15],
                "draws": self.draw_bindings.get(&child).map_or(0, Vec::len),
            })).collect::<Vec<_>>(),
        })
    }
}

fn update_parent_pose(
    owner: usize, parents: &BTreeMap<usize, Parent>, entities: &mut [RuntimeEntity],
    visited: &mut BTreeSet<usize>, changed: &mut BTreeSet<usize>,
) {
    if !visited.insert(owner) { return; }
    let Some(binding) = parents.get(&owner) else { return; };
    update_parent_pose(binding.owner, parents, entities, visited, changed);
    let cache = super::rotator_runtime::parent_cache(&entities[binding.owner]);
    let (position, rotation) = native_transform_record::world_pose(&cache, binding.position, &binding.rotation);
    let child = &mut entities[owner];
    if child.transform[12..15] != position || child.runtime_rotation != rotation {
        set_pose(child, position, rotation);
        changed.insert(owner);
    }
}
