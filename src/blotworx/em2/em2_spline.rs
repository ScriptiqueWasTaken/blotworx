//! Scene adapter for PC SplineKnotComponent/SplineFollowerComponent. The
//! authored handles and timing feed the same curve implementation as EM1.
use super::{RuntimeEntity, spline_curve::{self, Path}, property};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashMap, HashSet};
use super::super::game_random::Pc;

const FOLLOWER: &str = "SplineFollowerComponent";
const KNOT: &str = "SplineKnotComponent";

struct Segment { start: usize, end: usize, path: Path, phase: f32, duration: f32 }
struct Follower {
    knot: Option<usize>,
    initial: u32,
    speed: f32,
    disabled: bool,
    stopped: bool,
    ease: bool,
    hold: f32,
    segment: Option<Segment>,
}

#[derive(Default)]
pub(in crate::blotworx) struct State(BTreeMap<usize, Follower>);

#[derive(Default)]
pub(in crate::blotworx) struct Frame {
    pub poses: Vec<(usize, [f32; 3])>,
    pub outputs: Vec<(usize, &'static str, usize)>,
}

fn number(entity: &RuntimeEntity, class: &str, name: &str) -> f32 {
    property(entity, class, name).and_then(|value| value.as_f64()).unwrap_or(0.) as f32
}
fn flag(entity: &RuntimeEntity, class: &str, name: &str) -> bool {
    property(entity, class, name).and_then(|value| value.as_bool()).unwrap_or(false)
}
fn link(entity: &RuntimeEntity, class: &str, name: &str) -> u32 {
    property(entity, class, name).and_then(|value| value.as_u64())
        .and_then(|value| u32::try_from(value).ok()).unwrap_or(0)
}
fn position(entity: &RuntimeEntity) -> [f32; 3] { entity.transform[12..15].try_into().unwrap() }
fn handle(entity: &RuntimeEntity, name: &str) -> Result<[f32; 3]> {
    property(entity, KNOT, name).map(|value| {
        crate::render_support::scene::parse_point3(value).with_context(|| format!("Invalid {name} on {}", entity.name))
    }).transpose().map(|value| value.unwrap_or([0.; 3]))
}

impl State {
    pub fn admit(&mut self, base: usize, entities: &[RuntimeEntity]) {
        for (index, entity) in entities.iter().enumerate().filter(|(_, entity)| entity.components.iter().any(|component| component.class_name == FOLLOWER)) {
            self.0.insert(base + index, Follower {knot:None, initial:link(entity,FOLLOWER,"InitialKnotEntity"),
                speed:number(entity,FOLLOWER,"InitialSpeed"), disabled:flag(entity,FOLLOWER,"StartDisabled"),
                stopped:false, ease:flag(entity,FOLLOWER,"EaseInOut"), hold:0., segment:None});
        }
    }
    pub fn retire(&mut self, owner: usize) {
        self.0.remove(&owner);
        for follower in self.0.values_mut() {
            if follower.knot == Some(owner) || follower.segment.as_ref().is_some_and(|s| s.start == owner || s.end == owner) {
                follower.knot = None;
                follower.segment = None;
                follower.stopped = true;
            }
        }
    }
    pub fn has_path(&self, owner: usize) -> bool {
        self.0.get(&owner).is_some_and(|follower| follower.initial != 0 || follower.knot.is_some())
    }
    pub fn teleport(&mut self, owner: usize, knot: usize) -> bool {
        let Some(follower) = self.0.get_mut(&owner) else { return false; };
        follower.knot = Some(knot);
        follower.segment = None;
        follower.hold = 0.;
        follower.stopped = false;
        true
    }
    pub fn set_speed(&mut self, owner: usize, speed: f32) -> Result<()> {
        ensure!(speed.is_finite(), "Invalid spline speed");
        if let Some(follower) = self.0.get_mut(&owner) { follower.speed = speed.max(0.); }
        Ok(())
    }
    pub fn set_disabled(&mut self, owner: usize, disabled: bool) {
        if let Some(follower) = self.0.get_mut(&owner) { follower.disabled = disabled; }
    }
    pub fn advance(&mut self, delta: f32, entities: &[RuntimeEntity], ids: &HashMap<u32, usize>,
        retired: &HashSet<usize>, random: &mut Pc,
    ) -> Result<Frame> {
        let mut frame = Frame::default();
        for (&owner, follower) in &mut self.0 {
            if follower.disabled || follower.stopped || follower.speed <= 0. || retired.contains(&owner) { continue; }
            let mut remaining = delta;
            let mut last = None;
            // A zero-length cycle cannot consume a tick forever.
            for _ in 0..64 {
                let Some(knot) = follower.knot.or_else(|| ids.get(&follower.initial).copied()) else { break; };
                follower.knot = Some(knot);
                if follower.hold > 0. {
                    let consumed = remaining.min(follower.hold);
                    follower.hold -= consumed;
                    remaining -= consumed;
                    if follower.hold > 0. { break; }
                    frame.outputs.push((knot, "OnHoldEnd", owner));
                }
                if follower.segment.is_none() {
                    let start = &entities[knot];
                    let next = ids.get(&link(start,KNOT,"NextStopEntity")).copied();
                    let branch = ids.get(&link(start,KNOT,"BranchPathEntity")).copied();
                    let (end, branched) = super::super::spline_branch::select(knot, next, branch,
                        number(start,KNOT,"BranchPathChance"),random.draw());
                    if end == knot {
                        follower.stopped = true;
                        break;
                    }
                    let target = &entities[end];
                    let path = Path::new(position(start),handle(start,"OutgoingHandle")?,handle(target,"IncomingHandle")?,position(target),!branched)?;
                    let duration = number(start,KNOT,if branched { "BranchPathTime" } else { "MainPathTime" });
                    follower.segment = Some(Segment { start:knot,end,path,phase:0.,duration });
                }
                let segment = follower.segment.as_mut().unwrap();
                segment.path.update_endpoints(position(&entities[segment.start]), position(&entities[segment.end]))?;
                let duration = segment.path.duration(segment.duration, follower.speed);
                let step = spline_curve::phase_step(segment.phase, remaining, segment.path.length(), duration, false);
                segment.phase = step.phase;
                let phase = if follower.ease { spline_curve::ease_phase(step.phase,
                    flag(&entities[segment.start],KNOT,"Do Not Ease In/Out"),flag(&entities[segment.end],KNOT,"Do Not Ease In/Out")) }
                    else { step.phase };
                last = Some(segment.path.sample(phase));
                if step.boundary == 0 { break; }
                let end = segment.end;
                follower.knot = Some(end);
                follower.segment = None;
                frame.outputs.push((end,"OnPass",owner));
                frame.outputs.push((owner,"OnReachedPosition",owner));
                follower.hold = number(&entities[end],KNOT,"HoldTime").max(0.);
                if follower.hold > 0. { frame.outputs.push((end,"OnHold",owner)); }
                remaining = step.residual;
                if remaining <= 0. { break; }
            }
            if let Some(position) = last { frame.poses.push((owner, position)); }
        }
        Ok(frame)
    }
}
