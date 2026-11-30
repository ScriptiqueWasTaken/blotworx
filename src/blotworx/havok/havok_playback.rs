//! Character-independent Havok graph playback. Uses the same fixed-tick
//! scheduler as Mickey; unsupported callbacks/root motion remain explicit.
use anyhow::{ensure, Context, Result};
use epic_mickey_lib_rs::hkx_file::{HkxBone, HkxSkeleton};
pub struct Playback {
    rig: HkxSkeleton,
    property_words: Vec<u32>,
    mirrored_skeleton: Option<super::behavior::MirroredSkeleton>,
    pub pose: Vec<HkxBone>,
    pub root_motion: Option<epic_mickey_lib_rs::ffi_anim::FfiTransform>,
    pub attributes: super::animation_attributes::Track,
    pub observed_events: u64,
    pub delivered_events: Vec<super::state_machine::Event>,
    external_delivered_events: Vec<super::state_machine::Event>,
    event_flags: Vec<u32>,
    pub(super) pending_events: std::collections::VecDeque<super::state_machine::Event>,
    /// Output from the most recent advance, grouped by fixed update. Incoming
    /// controller commands are excluded. The world consumes this before the
    /// next advance; bulk preview advances retain every update's markers.
    pub emitted_frames: Vec<Vec<super::state_machine::Event>>,
    pending_emitted: Vec<super::state_machine::Event>,
}
impl Playback {
    pub fn initialize(
        graph: &super::behavior::Document,
        prepared: &mut super::generator_plan::Prepared,
        resources: &mut super::animation_resources::Resources,
    ) -> Result<Self> {
        prepared.activate_pending(graph, resources)?;
        let rig = resources.rig.clone();
        let mut tracks = std::collections::BTreeMap::new();
        for node in &prepared.plan.nodes {
            if let Some(definition) = prepared.state.clips.get(&node.object) {
                let resource = resources.clip_binding(&definition.settings.animation_name,definition.settings.animation_binding_index)?;
                let instance = prepared.clips.get(&node.object)?;
                tracks.insert(
                    node.object.clone(),
                    resource.sample_tracks(rig.bones.len(), instance.clock.local_time)?,
                );
            }
        }
        let output = compose(
            graph,
            prepared,
            &rig,
            &resources.property_words,
            resources.mirrored_skeleton.as_ref(),
            tracks,
        )?;
        let pose = super::pose_blend::resolve(&rig, &output.transforms)?;
        let event_flags = graph.single("hkbBehaviorGraphData")?["eventInfos"]
            .as_array()
            .context("Missing graph event flags")?
            .iter()
            .map(|v| {
                v["flags"]
                    .as_u64()
                    .context("Invalid graph event flags")
                    .and_then(|n| u32::try_from(n).map_err(Into::into))
            })
            .collect::<Result<_>>()?;
        let initial = std::mem::take(&mut prepared.plan.pending_events);
        Ok(Self {
            rig,
            property_words: resources.property_words.clone(),
            mirrored_skeleton: resources.mirrored_skeleton.clone(),
            pose,
            root_motion: None,
            attributes: output.attributes,
            observed_events: 0,
            delivered_events: Vec::new(),
            external_delivered_events: Vec::new(),
            event_flags,
            pending_events: initial.clone().into(),
            pending_emitted: initial,
            emitted_frames: Vec::new(),
        })
    }
    pub(super) fn deliver_event(
        &mut self,
        graph: &super::behavior::Document,
        prepared: &mut super::generator_plan::Prepared,
        resources: &mut super::animation_resources::Resources,
        event: super::state_machine::Event,
    ) -> Result<()> {
        let emitted = Self::dispatch_event(graph, prepared, resources, &event)?;
        self.record_delivery(event, emitted);
        Ok(())
    }
    /// Native script callbacks can dispatch while the world owns the graph.
    /// Retain the resulting playback history without dispatching it twice.
    pub(super) fn record_external_delivery(
        &mut self,
        event: super::state_machine::Event,
        emitted: Vec<super::state_machine::Event>,
    ) {
        self.external_delivered_events.push(event.clone());
        self.record_delivery(event, emitted);
    }
    fn record_delivery(
        &mut self,
        event: super::state_machine::Event,
        emitted: Vec<super::state_machine::Event>,
    ) {
        self.pending_emitted.extend(emitted.iter().cloned());
        self.pending_events.extend(emitted);
        self.delivered_events.push(event);
    }
    pub(super) fn dispatch_event(
        graph: &super::behavior::Document,
        prepared: &mut super::generator_plan::Prepared,
        resources: &mut super::animation_resources::Resources,
        event: &super::state_machine::Event,
    ) -> Result<Vec<super::state_machine::Event>> {
        let mut emitted = Vec::new();
        prepared.dispatch_and_rebuild(
            graph,
            &event,
            resources,
            |owner, id| Ok(active_nested_state(graph, owner, id)),
            |_, notice| {
                match notice {
                    super::machine_runtime::Notice::Event(event) => {
                        emitted.push(event.clone());
                    }
                    super::machine_runtime::Notice::SyncVariable { .. }
                    | super::machine_runtime::Notice::Listener { .. } => {}
                }
                Ok(())
            },
        )?;
        let events = std::mem::take(&mut prepared.plan.pending_events);
        emitted.extend(events);
        Ok(emitted)
    }
    pub fn queue_named_event(
        &mut self,
        graph: &super::behavior::Document,
        name: &str,
    ) -> Result<()> {
        let strings = graph.single("hkbBehaviorGraphStringData")?;
        let names = strings["eventNames"]
            .as_array()
            .context("Missing animation events")?;
        let matches: Vec<_> = names
            .iter()
            .enumerate()
            .filter(|(_, n)| n.as_str() == Some(name))
            .collect();
        ensure!(
            matches.len() == 1,
            "Missing or ambiguous animation event {name}"
        );
        self.pending_events.push_back(super::state_machine::Event {
            id: matches[0].0.try_into()?,
            payload: None,
        });
        Ok(())
    }
    pub fn advance_character(
        &mut self,
        graph: &super::behavior::Document,
        prepared: &mut super::generator_plan::Prepared,
        resources: &mut super::animation_resources::Resources,
        ticks: u64,
    ) -> Result<()> {
        self.emitted_frames.clear();
        for _ in 0..ticks {
            self.root_motion = None;
            self.delivered_events.clear();
            self.delivered_events
                .append(&mut self.external_delivered_events);
            prepared.activate_pending(graph, resources)?;
            let activation = std::mem::take(&mut prepared.plan.pending_events);
            self.pending_emitted.extend(activation.iter().cloned());
            self.pending_events.extend(activation);
            while let Some(event) = self.pending_events.pop_front() {
                self.deliver_event(graph, prepared, resources, event)?;
            }
            // Self-transition operations belong to synchronization, before
            // any clip advances or samples its restarted/echoed playback.
            let effects: Vec<_> = prepared
                .plan
                .nodes
                .iter()
                .filter_map(|n| n.effect)
                .collect();
            for handle in effects {
                prepared.service_blend_self_transition(graph, handle, resources)?;
                prepared.synchronize_generated(graph, handle, resources, &self.event_flags)?;
            }
            let mut events = Vec::new();
            let mut blender_changed = false;
            // Execute clips and expressions in the authored active-node order.
            // A transition may retain its source while activating a new target;
            // each generator owns its clock even when resources are shared.
            let update_nodes = prepared
                .plan
                .nodes
                .iter()
                .map(|node| (node.object.clone(), node.effect, node.flags))
                .collect::<Vec<_>>();
            for (object, effect, flags) in update_nodes {
                let node = super::generator_plan::Node {
                    object,
                    parent: None,
                    event_parent: None,
                    children: vec![],
                    effect,
                    flags,
                    effect_flags: None,
                };
                if let Some(handle) = node.effect {
                    if !prepared.update_generated(graph, handle, resources, super::STEP)? {
                        prepared.transitions.advance_duration_blend(
                            handle,
                            &prepared.state.transition_effects,
                            super::STEP,
                        )?;
                    }
                } else if let Some(children) = prepared.blenders.get_mut(&node.object) {
                    blender_changed |= super::blender::update_authored(
                        graph,
                        &prepared.state,
                        &node.object,
                        children,
                    )?;
                } else if let Some(definition) = prepared.state.clips.get(&node.object) {
                    let resource = resources.clip_binding(&definition.settings.animation_name,definition.settings.animation_binding_index)?;
                    let frame = prepared.clips.update(
                        &node.object,
                        definition,
                        prepared.state.words(),
                        resource,
                        super::STEP,
                        &self.event_flags,
                    )?;
                    // Record extracted clip root motion for callers that consume
                    // authored Havok root displacement/turn deltas.
                    let t = frame.motion.translation;
                    let r = frame.motion.rotation;
                    if t[0] != 0. || t[1] != 0. || t[2] != 0. || (r[3] - 1.).abs() > 1e-6 {
                        self.root_motion = Some(frame.motion);
                    }
                    if !node.flags.discard_events {
                        events.extend(frame.events);
                    }
                } else if prepared
                    .state
                    .expression_modifiers
                    .contains_key(&node.object)
                {
                    prepared.expressions.update_with_random(
                        graph,
                        &mut prepared.state,
                        &node.object,
                        node.flags.discard_events,
                        &mut events,
                        &mut prepared.random_seed,
                    )?;
                } else if prepared
                    .attachment_modifiers
                    .instances
                    .contains_key(&node.object)
                {
                    // Attachment update is inherited blr; its wrapper still
                    // reconciles enable/activation even on zero-time updates.
                    prepared
                        .attachment_modifiers
                        .synchronize(graph, &node.object)?;
                } else if let Some(runtime) = prepared.machines.get_mut(&node.object) {
                    let definition = &prepared.state.machines[&node.object];
                    runtime.advance_windows(definition, super::STEP)?;
                }
            }
            self.observed_events += events.len() as u64;
            self.pending_emitted.extend(events.iter().cloned());
            self.pending_events.extend(events);
            // The native graph rebuilds after update, before pose generation.
            // Retired sources must not be sampled or modify the final output.
            let mut completed = Vec::new();
            for node in &prepared.plan.nodes {
                if let Some(stack) = prepared.transition_stacks.get(&node.object) {
                    let handles: Vec<_> = stack.records.iter().map(|r| r.effect).collect();
                    for index in (0..handles.len()).rev() {
                        let handle = handles[index];
                        let mut retire = prepared.transitions.finished(handle)?;
                        if !retire && index + 1 < handles.len() {
                            // DOL 0x8021ac6c enumerates the next effect's direct
                            // children and retires this prefix when that source
                            // effect no longer appears, even before its clock ends.
                            let children = prepared.transitions.children(
                                handles[index + 1],
                                &prepared.state.transition_effects,
                                2,
                            )?;
                            retire = !children.nodes.iter().any(|child| {
                                child.binding
                                    == super::transition_instances::Binding::Effect(handle)
                            });
                        }
                        if retire {
                            completed.push((node.object.clone(), index));
                            break;
                        }
                    }
                }
            }
            for (id, index) in &completed {
                prepared.retire_transitions(id, *index, |_, notice| {
                    queue_notice(&mut self.pending_events, &mut self.pending_emitted, notice)
                })?;
            }
            // Native machine update802182d8..80218364 advances time, retires
            // effects, then arbitrates with event=-1. Ordinary graph delivery
            // deliberately filters that sentinel, so it cannot supply this pass.
            let machines = prepared
                .plan
                .nodes
                .iter()
                .filter(|node| {
                    node.effect.is_none() && prepared.state.machines.contains_key(&node.object)
                })
                .map(|node| node.object.clone())
                .collect::<Vec<_>>();
            let mut automatic_changed = false;
            for id in machines {
                automatic_changed |= prepared.service_machine_echo(&id, |_, notice| {
                    queue_notice(&mut self.pending_events, &mut self.pending_emitted, notice)
                })?;
                let nested = active_nested_state(graph, prepared, &id);
                automatic_changed |=
                    prepared.dispatch_machine_event(&id, -1, nested, |_, notice| {
                        queue_notice(&mut self.pending_events, &mut self.pending_emitted, notice)
                    })?;
            }
            if !completed.is_empty()
                || blender_changed
                || automatic_changed
                || prepared.transitions.topology_changed
            {
                let removed = super::generator_plan::rebuild_in_place(graph, prepared)?;
                prepared.deactivate_removed(graph, &removed, |_, notice| {
                    queue_notice(&mut self.pending_events, &mut self.pending_emitted, notice)
                })?;
                prepared.activate_pending(graph, resources)?;
                prepared.transitions.topology_changed = false;
            }
            let mut tracks = std::collections::BTreeMap::new();
            for node in &prepared.plan.nodes {
                if let Some(definition) = prepared.state.clips.get(&node.object) {
                    let resource = resources.clip_binding(&definition.settings.animation_name,definition.settings.animation_binding_index)?;
                    tracks.insert(
                        node.object.clone(),
                        prepared.clips.sample(
                            &node.object,
                            definition,
                            prepared.state.words(),
                            resource,
                            self.rig.bones.len(),
                        )?,
                    );
                }
            }
            let output = compose(
                graph,
                prepared,
                &self.rig,
                &self.property_words,
                self.mirrored_skeleton.as_ref(),
                tracks,
            )?;
            self.pose = super::pose_blend::resolve(&self.rig, &output.transforms)?;
            self.attributes = output.attributes;
            self.emitted_frames
                .push(std::mem::take(&mut self.pending_emitted));
        }
        Ok(())
    }
}

/// Resolve the active child state machine's current state ID for nested-state
/// transitions (transition flag 4096).
fn active_nested_state(
    graph: &super::behavior::Document,
    prepared: &super::generator_plan::Prepared,
    machine_id: &str,
) -> Option<i32> {
    let machine = prepared.state.machines.get(machine_id)?;
    let runtime = prepared.machines.get(machine_id)?;
    let state = &machine.states[*machine.state_indices.get(&runtime.current)?];
    let mut current = state.info.generator.id.as_str();
    for _ in 0..8 {
        if let Some(child_runtime) = prepared.machines.get(current) {
            return Some(child_runtime.current);
        }
        let obj = graph.objects.get(current)?;
        match obj.klass.as_str() {
            "hkbModifierGenerator" => {
                current = obj.fields["generator"]["ref"].as_str()?;
            }
            _ => return None,
        }
    }
    None
}

fn queue_notice(
    events: &mut std::collections::VecDeque<super::state_machine::Event>,
    emitted: &mut Vec<super::state_machine::Event>,
    notice: super::machine_runtime::Notice<'_>,
) -> Result<()> {
    match notice {
        super::machine_runtime::Notice::Event(event) => {
            emitted.push(event.clone());
            events.push_back(event.clone());
        }
        super::machine_runtime::Notice::SyncVariable { .. }
        | super::machine_runtime::Notice::Listener { .. } => {}
    }
    Ok(())
}

fn compose(
    graph: &super::behavior::Document,
    prepared: &mut super::generator_plan::Prepared,
    rig: &HkxSkeleton,
    properties: &[u32],
    mirrored: Option<&super::behavior::MirroredSkeleton>,
    mut tracks: std::collections::BTreeMap<
        String,
        Vec<Option<epic_mickey_lib_rs::ffi_anim::FfiTransform>>,
    >,
) -> Result<super::generator_output::Output> {
    // Output retries are stateful. Keep one owned instance per graph node and
    // restore it even when another modifier fails later in the same output.
    let mut attachments = std::mem::take(&mut prepared.attachment_modifiers);
    let result = super::generator_output::compose(
        graph,
        prepared,
        0.,
        |id| {
            tracks
                .remove(id)
                .with_context(|| format!("Missing updated clip output {id}"))
        },
        |id, output| {
            modify_output(
                graph,
                prepared,
                &mut attachments,
                rig,
                properties,
                mirrored,
                id,
                output,
            )
        },
    );
    prepared.attachment_modifiers = attachments;
    result
}

fn modify_output(
    graph: &super::behavior::Document,
    prepared: &super::generator_plan::Prepared,
    attachments: &mut super::attachment_modifier::Instances,
    rig: &HkxSkeleton,
    properties: &[u32],
    mirrored: Option<&super::behavior::MirroredSkeleton>,
    id: &str,
    output: &mut super::generator_output::Output,
) -> Result<()> {
    let object = graph.objects.get(id).context("Missing preview modifier")?;
    match object.klass.as_str() {
        "hkbEventDrivenModifier" => {
            if object.fields["enable"].as_bool() == Some(true) && prepared.event_modifiers.contains(id) {
                let child = object.fields["modifier"]["ref"].as_str().context("Missing event-driven modifier child")?;
                modify_output(graph, prepared, attachments, rig, properties, mirrored, child, output)?;
            }
            Ok(())
        }
        "hkbModifierWrapper" => {
            if prepared.state.bool_member(graph, id, "enable")? {
                if let Some(child) = object.fields["modifier"]["ref"].as_str() {
                    modify_output(graph, prepared, attachments, rig, properties, mirrored, child, output)?;
                }
            }
            Ok(())
        }
        "hkbModifierList" => {
            if !prepared.state.bool_member(graph, id, "enable")? {
                return Ok(());
            }
            // DOL8020be64 calls each child modifier in serialized order.
            for child in object.fields["modifiers"]
                .as_array()
                .context("Missing modifier list")?
            {
                let id = child["ref"]
                    .as_str()
                    .context("Invalid modifier-list child")?;
                modify_output(graph, prepared, attachments, rig, properties, mirrored, id, output)?;
            }
            Ok(())
        }
        // Expression side effects run in update, never a second time when
        // composing output. Their event delivery remains outside preview.
        "hkbEvaluateExpressionModifier" => Ok(()),
        "hkbTwistModifier" => super::twist_modifier::modify(
            graph,
            &prepared.state,
            id,
            Some(properties),
            rig,
            &mut output.transforms,
        ),
        "hkbMirrorModifier" => {
            if prepared.state.bool_member(graph, id, "enable")? {
                if let Some(info) = mirrored {
                    let is_additive = object.fields["isAdditive"].as_bool().unwrap_or(false);
                    apply_mirror_modifier(rig, info, is_additive, &mut output.transforms);
                }
            }
            Ok(())
        }
        "hkbAttachmentModifier" => attachments.modify(graph, id),
        "hkbAttributeModifier" => {
            let modifier = prepared
                .state
                .attribute_modifiers
                .get(id)
                .context("Missing attribute modifier")?;
            if modifier.enabled {
                modifier.modify(Some(&mut output.attributes.values), None)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Havok 7.0 hkaMirroredSkeleton pose mirroring using authored hkbMirroredSkeletonInfo
/// (mirrorAxis plane normal + bonePairMap) with reference-pose invariance.
fn apply_mirror_modifier(
    rig: &HkxSkeleton,
    info: &super::behavior::MirroredSkeleton,
    is_additive: bool,
    transforms: &mut [Option<epic_mickey_lib_rs::ffi_anim::FfiTransform>],
) {
    let n = info.mirror_axis;
    let reflect_vec = |v: [f32; 3]| -> [f32; 3] {
        let d = 2.0 * (v[0] * n[0] + v[1] * n[1] + v[2] * n[2]);
        [v[0] - d * n[0], v[1] - d * n[1], v[2] - d * n[2]]
    };
    let reflect_quat = |q: [f32; 4]| -> [f32; 4] {
        let d = 2.0 * (q[0] * n[0] + q[1] * n[1] + q[2] * n[2]);
        [d * n[0] - q[0], d * n[1] - q[1], d * n[2] - q[2], q[3]]
    };
    let q_mul = |a: [f32; 4], b: [f32; 4]| -> [f32; 4] {
        [
            a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
            a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
            a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
            a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
        ]
    };
    let q_conj = |q: [f32; 4]| -> [f32; 4] { [-q[0], -q[1], -q[2], q[3]] };
    let q_rot = |q: [f32; 4], v: [f32; 3]| -> [f32; 3] {
        let t = [
            2.0 * (q[1] * v[2] - q[2] * v[1]),
            2.0 * (q[2] * v[0] - q[0] * v[2]),
            2.0 * (q[0] * v[1] - q[1] * v[0]),
        ];
        [
            v[0] + q[3] * t[0] + (q[1] * t[2] - q[2] * t[1]),
            v[1] + q[3] * t[1] + (q[2] * t[0] - q[0] * t[2]),
            v[2] + q[3] * t[2] + (q[0] * t[1] - q[1] * t[0]),
        ]
    };

    let count = rig.bones.len().min(transforms.len());
    if count == 0 || info.bone_pair_map.is_empty() {
        return;
    }
    let pair = |i: usize| -> usize {
        info.bone_pair_map
            .get(i)
            .copied()
            .filter(|&p| p >= 0 && (p as usize) < count)
            .map(|p| p as usize)
            .unwrap_or(i)
    };

    if is_additive {
        let orig = transforms.to_vec();
        for i in 0..count {
            let j = pair(i);
            transforms[i] = orig[j].map(|mut tf| {
                tf.translation = reflect_vec(tf.translation);
                tf.rotation = reflect_quat(tf.rotation);
                tf
            });
        }
        return;
    }

    // Build model-space poses for current pose and reference pose.
    let mut ref_pos = vec![[0.0f32; 3]; count];
    let mut ref_rot = vec![[0.0, 0.0, 0.0, 1.0f32]; count];
    let mut cur_pos = vec![[0.0f32; 3]; count];
    let mut cur_rot = vec![[0.0, 0.0, 0.0, 1.0f32]; count];
    let mut cur_scl = vec![[1.0f32; 3]; count];

    for i in 0..count {
        let b = &rig.bones[i];
        let (lt, lr, ls) = match transforms[i] {
            Some(tf) => (tf.translation, tf.rotation, tf.scale),
            None => (b.local_translation, b.local_rotation, b.local_scale),
        };
        cur_scl[i] = ls;
        if b.parent_index >= 0 && (b.parent_index as usize) < i {
            let p = b.parent_index as usize;
            let rt = q_rot(ref_rot[p], b.local_translation);
            ref_pos[i] = [ref_pos[p][0] + rt[0], ref_pos[p][1] + rt[1], ref_pos[p][2] + rt[2]];
            ref_rot[i] = q_mul(ref_rot[p], b.local_rotation);
            let ct = q_rot(cur_rot[p], lt);
            cur_pos[i] = [cur_pos[p][0] + ct[0], cur_pos[p][1] + ct[1], cur_pos[p][2] + ct[2]];
            cur_rot[i] = q_mul(cur_rot[p], lr);
        } else {
            ref_pos[i] = b.local_translation;
            ref_rot[i] = b.local_rotation;
            cur_pos[i] = lt;
            cur_rot[i] = lr;
        }
    }

    // Mirror in model space with reference-pose invariance:
    // M_i_new = reflect(M_j) * reflect(M_j_ref)^-1 * M_i_ref
    let mut mir_pos = vec![[0.0f32; 3]; count];
    let mut mir_rot = vec![[0.0, 0.0, 0.0, 1.0f32]; count];
    for i in 0..count {
        let j = pair(i);
        mir_pos[i] = reflect_vec(cur_pos[j]);
        let r_j = reflect_quat(cur_rot[j]);
        let r_j_ref_inv = q_conj(reflect_quat(ref_rot[j]));
        mir_rot[i] = q_mul(q_mul(r_j, r_j_ref_inv), ref_rot[i]);
    }

    // Convert mirrored model-space transforms back to local space.
    for i in 0..count {
        let b = &rig.bones[i];
        let j = pair(i);
        let (lt, lr) = if b.parent_index >= 0 && (b.parent_index as usize) < i {
            let p = b.parent_index as usize;
            let p_inv = q_conj(mir_rot[p]);
            let dp = [
                mir_pos[i][0] - mir_pos[p][0],
                mir_pos[i][1] - mir_pos[p][1],
                mir_pos[i][2] - mir_pos[p][2],
            ];
            (q_rot(p_inv, dp), q_mul(p_inv, mir_rot[i]))
        } else {
            (mir_pos[i], mir_rot[i])
        };
        if transforms[i].is_some() || transforms[j].is_some() {
            transforms[i] = Some(epic_mickey_lib_rs::ffi_anim::FfiTransform {
                translation: lt,
                rotation: lr,
                scale: cur_scl[j],
            });
        }
    }
}
