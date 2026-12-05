//! PC brush data adapter for the shared projectile and jigsaw runtimes.
use super::{
    brush::{EmissionClock, Ink},
    brush_preview::{self, LaunchProfile, Projectiles},
    cursor::Ray,
    physics::V,
};
use anyhow::{Context, Result, ensure};
use epic_mickey_lib_rs::{hkx_file::HkxFile, packfile::VirtualFile, scene_file::SceneFile};
use std::collections::BTreeMap;

pub(super) struct Brush {
    profiles: [LaunchProfile; 2],
    range: f32,
    height: f32,
    target_offset: f32,
    interval: f32,
    burst: i32,
    clock: EmissionClock,
    active_ink: Option<Ink>,
    filter: super::physics_filter::GameFilter,
    pub(super) projectiles: Projectiles,
    /// Last aimed point while firing (drives the hose effect direction).
    pub(super) last_target: Option<V>,
}

impl Brush {
    pub(super) fn load(
        settings: &BTreeMap<String, String>,
        files: &[VirtualFile],
        palette: &SceneFile,
    ) -> Result<Self> {
        let setting = |name: &str| {
            ["MickeyAbilities_Brush_", "DefaultAbilities_Brush_"]
                .into_iter()
                .find_map(|prefix| settings.get(&format!("{prefix}{name}")))
                .with_context(|| format!("Missing PC brush setting {name}"))
        };
        let number = |name: &str| -> Result<f32> {
            let value: f32 = setting(name)?.parse()?;
            ensure!(value.is_finite(), "Invalid PC brush setting {name}");
            Ok(value)
        };
        let find_file = |path: &str| {
            files
                .iter()
                .find(|file| file.path.eq_ignore_ascii_case(path))
        };
        let profile = |channel: &str| -> Result<LaunchProfile> {
            let name = setting(&format!("{channel}StimProjectileName"))?;
            let prefab = palette
                .objects
                .iter()
                .find(|entity| entity.name.eq_ignore_ascii_case(name))
                .with_context(|| format!("Missing PC brush projectile {name}"))?;
            let body = prefab
                .components
                .iter()
                .find(|c| c.class_name == "PhysicsRigidBodyDynamicComponent")
                .context("Missing PC brush projectile body")?;
            let property = |name: &str| {
                body.properties
                    .iter()
                    .find(|p| p.name == name)
                    .map(|p| &p.value)
            };
            let hull = property("RB Hull File Path")
                .and_then(|v| v.as_str())
                .context("Missing projectile hull")?;
            let hkx = find_file(hull).context("Missing PC projectile hull resource")?;
            let hkx = HkxFile::load_bytes(&hkx.data).map_err(|error| anyhow::anyhow!("{error}"))?;
            let (radius, filter) = super::havok_2012_geometry::projectile_sphere(&hkx)?;
            let layer = property("Collision Layer")
                .and_then(|v| v.as_u64())
                .filter(|&v| v < 32)
                .context("Invalid PC brush collision layer")? as u32;
            let flag = |name| {
                property(name)
                    .and_then(|v| v.as_bool())
                    .map(u8::from)
                    .context("Missing PC brush body flag")
            };
            let filter = super::body_filter::change_layer(
                filter,
                layer,
                flag("Is Painted")?,
                flag("Is Real")?,
            );
            Ok(LaunchProfile {
                speed: number(&format!("{channel}_Speed"))?,
                lifetime: number(&format!("{channel}_Lifetime"))?,
                radius,
                filter,
            })
        };
        let range = number("CursorRange")?;
        let interval = number("ProjectileIntervalTime")?;
        let burst = setting("NumStimProjectilesToSpawn")?.parse()?;
        ensure!(
            range > 0. && interval > 0. && burst > 0,
            "Invalid PC brush cadence or range"
        );
        Ok(Self {
            profiles: [profile("Paint")?, profile("Thinner")?],
            range,
            height: number("ProjectileHeight")?,
            target_offset: number("TargetPositionYOffset")?,
            interval,
            burst,
            clock: Default::default(),
            active_ink: None,
            last_target: None,
            projectiles: Default::default(),
            filter: super::physics_filter::GameFilter {
                matrix: super::physics_filter::Matrix::retail(),
                ..Default::default()
            },
        })
    }

    pub(super) fn advance(
        &mut self,
        world: &super::scene_static_collision::Loaded,
        owner: usize,
        position: V,
        fire: Option<(Ink, Ray)>,
        dt: f32,
    ) -> Result<()> {
        if let Some((ink, ray)) = fire {
            if self.active_ink.is_none() {
                self.clock.elapsed = self.interval;
            }
            self.active_ink = Some(ink);
            let shots = self.clock.update(dt, self.interval, self.burst, -2);
            if shots > 0 {
                let mut origin = position;
                origin[1] += self.height;
                let mut target = brush_preview::target(&world.collision, ray, origin, self.range)?;
                target[1] += self.target_offset;
                self.last_target = Some(target);
                let profile = &self.profiles[usize::from(ink == Ink::Thinner)];
                for _ in 0..shots {
                    self.projectiles
                        .spawn_resolved(ink, owner as u64, origin, target, profile)?;
                }
            }
        } else {
            self.active_ink = None;
            self.last_target = None;
        }
        let filter = &self.filter;
        self.projectiles
            .advance_filtered(&world.collision, dt, |source, candidate| {
                Ok(filter.collision_info(
                    source,
                    world.collision.simulation_filter_word(candidate.shape)?,
                ) >> 24
                    != 0)
            })
    }
}
