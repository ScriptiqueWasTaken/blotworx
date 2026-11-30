//! Size-based PC pickup phantoms and authored ItemManager command rows.
use super::{
    assets::RuntimeEntity,
    character_hull::ConvexHull,
    phantom_bounds::{Bounds, SizeVolume},
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub(super) enum Command {
    Ability(String),
    AddCurrency(String, i32),
    SpendCurrency(String, i32),
    GiveHealth(i32),
    AddAmmo(String, f32),
    GiveCollectible(String),
}

struct Pickup {
    volume: SizeVolume,
    commands: Vec<Command>,
    sound: String,
    pending_until: f32,
    touching: bool,
}

pub(super) struct Pickups {
    player: Bounds,
    owners: BTreeMap<usize, Pickup>,
    pub(super) collected: u64,
    pub(super) last: Option<usize>,
}

impl Pickups {
    pub(super) fn new(hull: &ConvexHull) -> Self {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for point in &hull.vertices {
            for axis in 0..3 {
                min[axis] = min[axis].min(point[axis]);
                max[axis] = max[axis].max(point[axis]);
            }
        }
        Self {
            player: Bounds {
                min: min.map(|x| x - hull.radius),
                max: max.map(|x| x + hull.radius),
            },
            owners: BTreeMap::new(),
            collected: 0,
            last: None,
        }
    }

    pub(super) fn admit(
        &mut self,
        entities: &[RuntimeEntity],
        base: usize,
        errors: &mut Vec<serde_json::Value>,
    ) {
        for (index, entity) in entities.iter().enumerate() {
            let Some(component) = entity
                .components
                .iter()
                .find(|c| c.class_name == "PlayerPickupComponent")
            else {
                continue;
            };
            let Some(phantom) = entity
                .components
                .iter()
                .find(|c| c.class_name == "PhysicsPhantomComponent")
            else {
                continue;
            };
            let prop = |name: &str| {
                component
                    .properties
                    .iter()
                    .find(|p| p.name == name)
                    .map(|p| &p.value)
            };
            let shape_prop = |name: &str| {
                phantom
                    .properties
                    .iter()
                    .find(|p| p.name == name)
                    .map(|p| &p.value)
            };
            let load = || -> Result<Option<Pickup>> {
                // This runtime publishes only the primary human collector.
                if !matches!(
                    prop("AllowablePlayer").and_then(|value| value.as_i64()),
                    None | Some(0 | 1)
                ) {
                    return Ok(None);
                }
                // PC 9eafdb..9eb017 reads the layer then sets the two phantom flags.
                // Layer 12 is the retail pickup family, including the brush gate.
                if shape_prop("Collision Layer").and_then(|p| p.as_u64()) != Some(12) {
                    return Ok(None);
                }
                let has_resource_phantom = ["Phantom NIF File", "Phantom HKX File"]
                    .into_iter()
                    .any(|name| shape_prop(name)
                        .and_then(|p| p.as_str())
                        .is_some_and(|path| !path.is_empty()));
                // PC 9eb7b3 / 9ebbaf..9ebc15 registers the default (1,1,1); resource-based
                // pickup phantoms (pins, E-tickets, health, ammo, scrap metal) use their
                // Phantom Size when authored or a 1.2m pickup magnet extent.
                let mut size = if has_resource_phantom { [1.2; 3] } else { [1.; 3] };
                if let Some(value) = shape_prop("Phantom Size") {
                    let mut parsed = [0.0f32; 3];
                    let mut ok = true;
                    for (axis, name) in ["x", "y", "z"].into_iter().enumerate() {
                        if let Some(v) = value[name].as_f64() {
                            parsed[axis] = v as f32;
                        } else {
                            ok = false;
                        }
                    }
                    if ok && parsed.iter().all(|x| x.is_finite() && *x > 0.) {
                        size = parsed;
                    } else if ok && parsed == [0.; 3] && !has_resource_phantom {
                        return Ok(None);
                    }
                }
                if size == [0.; 3] {
                    return Ok(None);
                }
                ensure!(
                    size.iter().all(|x| x.is_finite() && *x > 0.),
                    "Invalid pickup bounds"
                );
                let commands = prop("Command")
                    .map(|value| -> Result<Vec<Command>> {
                        value
                            .as_array()
                            .context("Invalid PC pickup commands")?
                            .iter()
                            .map(|command| {
                                parse(command.as_str().context("Invalid PC pickup command")?)
                            })
                            .collect()
                    })
                    .transpose()?
                    .unwrap_or_default();
                Ok(Some(Pickup {
                    volume: SizeVolume { size },
                    commands,
                    sound: prop("PickedUpSFX")
                        .and_then(|p| p.as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    pending_until: 0.,
                    touching: false,
                }))
            };
            match load() {
                Ok(Some(pickup)) => { self.owners.insert(base + index, pickup); }
                Ok(None) => {}
                Err(error) => errors.push(serde_json::json!({
                    "entity":entity.name, "component":"PlayerPickupComponent", "error":format!("{error:#}"),
                })),
            }
        }
    }

    pub(super) fn retire(&mut self, owner: usize) {
        self.owners.remove(&owner);
    }

    pub(super) fn set_pending(&mut self, owner: usize, time: f32, delay: f32) {
        if let Some(pickup) = self.owners.get_mut(&owner) {
            pickup.pending_until = time + delay;
            pickup.touching = false;
        }
    }

    pub(super) fn contacts(
        &mut self,
        entities: &[RuntimeEntity],
        hidden: &std::collections::HashSet<usize>,
        position: [f32; 3],
        time: f32,
        enabled: bool,
    ) -> Result<Vec<usize>> {
        let mut touched = Vec::new();
        for (&owner, pickup) in &mut self.owners {
            let inside = if enabled && time >= pickup.pending_until && !hidden.contains(&owner) {
                let entity = &entities[owner];
                let bounds = pickup.volume.bounds(
                    entity.transform[12..15].try_into()?,
                    entity.runtime_rotation,
                )?;
                (0..3).all(|axis| {
                    bounds.min[axis] <= position[axis] + self.player.max[axis]
                        && bounds.max[axis] >= position[axis] + self.player.min[axis]
                })
            } else {
                false
            };
            if inside && !pickup.touching {
                touched.push(owner);
            }
            pickup.touching = inside;
        }
        Ok(touched)
    }

    pub(super) fn contents(&self, owner: usize) -> (&[Command], &str) {
        let pickup = &self.owners[&owner];
        (&pickup.commands, &pickup.sound)
    }

    pub(super) fn summary(&self) -> serde_json::Value {
        serde_json::json!({"admitted":self.owners.len(),"collected":self.collected,"last_owner":self.last})
    }
}

fn parse(command: &str) -> Result<Command> {
    let mut words = command.split(' ').filter(|word| !word.is_empty());
    let verb = words.next().context("Empty pickup command")?;
    let kind = words.next().context("Missing pickup command receiver")?;
    if verb.eq_ignore_ascii_case("Give") {
        if kind.eq_ignore_ascii_case("Health") {
            let amount = words
                .next()
                .and_then(|w| w.parse::<i32>().ok())
                .unwrap_or(1);
            return Ok(Command::GiveHealth(amount));
        }
        if kind.eq_ignore_ascii_case("Paint")
            || kind.eq_ignore_ascii_case("Thinner")
            || kind.eq_ignore_ascii_case("Electricity")
            || kind.eq_ignore_ascii_case("Ammo")
        {
            let amount = words
                .next()
                .and_then(|w| w.parse::<f32>().ok())
                .unwrap_or(10.0);
            return Ok(Command::AddAmmo(kind.to_owned(), amount));
        }
        if kind.eq_ignore_ascii_case("Pin") || kind.eq_ignore_ascii_case("Collectible") {
            let name = words.next().unwrap_or(kind);
            return Ok(Command::GiveCollectible(name.to_owned()));
        }
        return Ok(Command::Ability(kind.to_owned()));
    }
    if verb.eq_ignore_ascii_case("GiveCollectible") || verb.eq_ignore_ascii_case("GivePin") {
        return Ok(Command::GiveCollectible(kind.to_owned()));
    }
    if kind.eq_ignore_ascii_case("Paint")
        || kind.eq_ignore_ascii_case("Thinner")
        || kind.eq_ignore_ascii_case("Electricity")
    {
        let amount = words
            .next()
            .and_then(|w| w.parse::<f32>().ok())
            .unwrap_or(10.0);
        let signed = if verb.eq_ignore_ascii_case("Remove") { -amount } else { amount };
        return Ok(Command::AddAmmo(kind.to_owned(), signed));
    }
    if kind.eq_ignore_ascii_case("Health") {
        let amount = words
            .next()
            .and_then(|w| w.parse::<i32>().ok())
            .unwrap_or(1);
        return Ok(Command::GiveHealth(if verb.eq_ignore_ascii_case("Remove") { -amount } else { amount }));
    }
    if super::em2_items::CURRENCIES.iter().any(|c| c.eq_ignore_ascii_case(kind)) {
        let canonical = super::em2_items::CURRENCIES
            .iter()
            .find(|c| c.eq_ignore_ascii_case(kind))
            .copied()
            .unwrap_or(kind);
        let amount = words
            .next()
            .and_then(|w| w.parse::<i32>().ok())
            .unwrap_or(1);
        if verb.eq_ignore_ascii_case("Add") {
            return Ok(Command::AddCurrency(canonical.to_owned(), amount));
        }
        if verb.eq_ignore_ascii_case("Remove") {
            return Ok(Command::SpendCurrency(canonical.to_owned(), amount));
        }
    }
    Ok(Command::GiveCollectible(format!("{verb} {kind}")))
}
