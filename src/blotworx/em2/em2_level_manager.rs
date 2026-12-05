//! PC state selection and streaming readiness (DEM2_unpacked.exe: ec9210,
//! 998cda, ec65b0, 998420). Desired state and mounted zone state differ while
//! a transition owns outstanding resource work.
use super::compiled_level::Level;
use anyhow::{ensure,Context,Result};
use std::{collections::HashSet,sync::Arc};
#[derive(serde::Serialize)]
struct ResourceDelta {
    incoming: Vec<super::compiled_level::Resource>,
    outgoing: Vec<super::compiled_level::Resource>,
}

#[derive(serde::Serialize)]
struct Transition {
    serial: u64,
    from: String,
    to: String,
    resources: ResourceDelta,
    preparation: Preparation,
}

#[derive(serde::Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum Preparation {
    Queued,
    Reading,
    Prepared { resources: Vec<PreparedResource> },
    Failed { error: String },
}

#[derive(serde::Serialize)]
pub(super) struct PreparedResource {
    pub path: String,
    pub archive_members: usize,
    pub scene_entities: Option<usize>,
    pub bank_objects: Option<usize>,
}

pub(super) struct StreamRequest {
    pub serial: u64,
    pub incoming: Vec<super::compiled_level::Resource>,
    pub active: Vec<super::compiled_level::Resource>,
}

pub(super) struct Manager {
    level: Arc<Level>,
    current: usize,
    desired: Vec<u32>,
    mounted: Vec<u32>,
    interior: Option<usize>,
    pending: Option<Transition>,
    serial: u64,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_publishes_identity_before_io_and_ignores_superseded_results() -> Result<()> {
        use super::super::compiled_level::{Link, Resource, State, Zone};
        let resource = |path: &str| Resource { path: path.into(), alias: path.into(), reload: 0 };
        let zones = [
            ("old", vec![resource("shared.asl"), resource("old.gsa")]),
            ("new", vec![resource("SHARED.asl"), resource("new.gsa")]),
        ].into_iter().map(|(name, files)| Zone {
            name: name.into(), folder: String::new(), metadata: [0; 5], files, dependencies: vec![],
        }).collect();
        let states = [("old", 1), ("new", 1), ("new", 3)].into_iter().enumerate().map(|(index, (zone, kind))| State {
            name: format!("test.{index}"), level: "test".into(),
            links: vec![Link { zone: zone.into(), kind, flag: 0 }], destinations: vec![],
        }).collect();
        let mut manager = Manager::new(Arc::new(Level {
            version: 9, trusted_measurements: 0, zones, states,
        }), 0)?;
        assert!(manager.finished_streaming()?);
        manager.select(1)?;
        assert_eq!(manager.current_state_name(), "test.1");
        assert!(!manager.finished_streaming()?);
        let (serial, incoming) = manager.begin_preparation().context("Missing requested work")?;
        assert_eq!(incoming.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["new.gsa"]);
        assert_eq!(manager.pending.as_ref().unwrap().resources.outgoing[0].path, "old.gsa");
        assert!(manager.accepts_preparation(serial));
        assert!(manager.active_resource_requested("NEW.GSA"));
        assert!(!manager.active_resource_requested("old.gsa"));
        manager.finish_preparation(serial, Ok(Vec::new()));
        assert!(!manager.accepts_preparation(serial));
        assert!(!manager.finished_streaming()?);
        manager.select(2)?;
        assert!(!manager.finished_streaming()?);
        manager.select(0)?;
        manager.finish_preparation(serial, Ok(Vec::new()));
        assert!(manager.pending.is_none());
        assert!(manager.finished_streaming()?);
        Ok(())
    }
    #[test]
    fn zone_targets_match_isolated_original_pc_instructions()->Result<()> {
        use super::super::compiled_level::{State,Zone,Link};
        let fixture:serde_json::Value=serde_json::from_str(include_str!("../../../tools/blotworx/fixtures/em2_level_state_reference.json"))?;
        for case in fixture["cases"].as_array().unwrap() {
            let desired=case["desired"].as_array().unwrap().iter().map(|n|n.as_u64().unwrap() as u32).collect::<Vec<_>>();
            let zones=(0..desired.len()).map(|i|Zone {name:format!("zone{i}"),folder:String::new(),metadata:[0;5],files:vec![],dependencies:vec![]}).collect();
            let states=["old","next"].iter().map(|name|State {name:name.to_string(),level:"level".into(),destinations:vec![],
                links:case[name].as_array().unwrap().iter().map(|link|Link {zone:format!("zone{}",link[0]),kind:link[1].as_u64().unwrap() as u32,flag:0}).collect()}).collect();
            let manager=Manager {level:Arc::new(Level {version:9,trusted_measurements:0,zones,states}),current:0,desired:desired.clone(),
                interior:case["interior"].as_u64().map(|n|n as usize),pending:None,mounted:desired.clone(),serial:0};
            let (actual,interior)=if case["same"]==true {(desired,manager.interior)}else{manager.targets(Some(0),1)?};
            assert_eq!(serde_json::json!(actual),case["reference"]["desired"],"{}",case["name"]);
            assert_eq!(serde_json::json!(interior),case["reference"]["interior"],"{}",case["name"]);
        }
        Ok(())
    }
}
impl Manager {
    /// MouseTrap::PauseMenuMapState::GetMapName returns dictionary keys for
    /// the active level. Rainbow Falls also distinguishes the two map regions.
    pub(super) fn map_title_key(&self, in_2d: bool) -> &'static str {
        if in_2d { return "UI_NoMap"; }
        let state = &self.level.states[self.current];
        match state.level.as_str() {
            "yensidslab" => "Critical_Yensid_Name",
            "darkbeautycastle_v1" => "Critical_DBC_Name",
            "meanstreet_south" => "Critical_MSS_Name",
            "meanstreetsutilidors" => "Critical_Underground_Name",
            "meanstreet_north" => "Critical_MSN_Name",
            "ost_center" => "Critical_OsTown_Name",
            "rbc_falls" => match state.name.as_str() {
                "rbc_falls.entrancev1" | "rbc_falls.entrancev2"
                | "rbc_falls.machineroomv1" | "rbc_falls.machineroomv2" => "Critical_RBF_Name",
                _ => "Critical_RBC_Name",
            },
            "ftl_gulch" => "Critical_Gulch1_Name",
            "nos_bogeasy" => "Critical_BogEasy_Name",
            "nos_blotalley_main" => "Critical_BlotAlley_Name",
            "trt_traintunnels" => "Critical_TT_Name",
            "ftl_fort01a" => "Critical_Gulch2_Name",
            "ftl_floatgraveyard" => "Critical_Floatyard_Name",
            "vtl_oasis" => "Critical_Ventureland_Name",
            "tcy_autotopia_visit1" => "Critical_Autotopia_Name",
            "lmr_maddoctorattic" => "Critical_Attic_Name",
            "ftl_blotworxdragon" => "Critical_Boss1_Name",
            "ftl_prescottsarena" => "Critical_Boss2_Name",
            "mst_newride" => "Critical_Boss3_Name",
            _ => "UI_NoMap",
        }
    }

    pub(super) fn current_state_name(&self) -> &str {
        &self.level.states[self.current].name
    }

    pub fn new(level:Arc<Level>,state:usize)->Result<Self> {
        ensure!(state<level.states.len(),"Missing initial compiled level state");
        let mut manager = Self {
            desired: vec![0; level.zones.len()], mounted: vec![0; level.zones.len()],
            level, current: state, interior: None, pending: None, serial: 0,
        };
        let (desired, interior) = manager.targets(None, state)?;
        // Startup publishes the authored active zones. A preload link does
        // not establish active status or satisfy HasStateFinishedStreaming.
        manager.mounted = desired.iter().map(|&status| u32::from(status == 1)).collect();
        manager.desired = desired;
        manager.interior = interior;
        Ok(manager)
    }
    fn zone(&self,name:&str)->Result<usize> {
        self.level.zones.iter().position(|z|z.name.eq_ignore_ascii_case(name)).with_context(||format!("Unmounted compiled level zone {name}"))
    }
    fn targets(&self,old:Option<usize>,next:usize)->Result<(Vec<u32>,Option<usize>)> {
        let mut desired=self.desired.clone();let mut interior=None;let mut touched=HashSet::new();
        for link in &self.level.states[next].links {
            let zone=self.zone(&link.zone)?;touched.insert(zone);
            match link.kind {
                0..=2=>desired[zone]=link.kind,
                3=>{if desired[zone]==0 {desired[zone]=2;}},
                4=>{},
                5=>{if desired[zone]!=0 {
                    if let Some(previous)=interior {desired[previous]=0;desired[zone]=0;}
                    else {interior=Some(zone);}
                }},
                kind=>anyhow::bail!("Unsupported compiled level link operation {kind}"),
            }
        }
        if interior.is_some_and(|zone|desired[zone]==0){interior=None;}
        if let Some(old)=old {for link in &self.level.states[old].links {
            let zone=self.zone(&link.zone)?;if !touched.contains(&zone){desired[zone]=0;}
        }}
        Ok((desired,interior))
    }
    fn resources(&self, statuses: &[u32]) -> Vec<super::compiled_level::Resource> {
        let mut seen = HashSet::new();
        self.level.zones.iter().zip(statuses).filter(|(_, status)| **status != 0)
            .flat_map(|(zone, _)| &zone.files)
            .filter(|resource| seen.insert(resource.path.to_ascii_lowercase()))
            .cloned().collect()
    }

    fn select(&mut self, next: usize) -> Result<()> {
        if self.current == next { return Ok(()); }
        let (desired, interior) = self.targets(Some(self.current), next)?;
        let available = self.resources(&self.mounted);
        let requested = self.resources(&desired);
        let only_in = |source: Vec<super::compiled_level::Resource>, other: &[super::compiled_level::Resource]| {
            let keys = other.iter().map(|resource| resource.path.to_ascii_lowercase()).collect::<HashSet<_>>();
            source.into_iter().filter(|resource| !keys.contains(&resource.path.to_ascii_lowercase())).collect()
        };
        let incoming = only_in(requested.clone(), &available);
        let outgoing = only_in(available, &requested);
        let from = self.current_state_name().to_owned();
        // 0x998cda: publish the newly selected state before I/O starts.
        self.current = next;
        self.desired = desired;
        self.interior = interior;
        self.serial = self.serial.wrapping_add(1);
        self.pending = (self.desired != self.mounted).then(|| Transition {
            serial: self.serial,
            from,
            to: self.current_state_name().to_owned(),
            resources: ResourceDelta { incoming, outgoing },
            preparation: Preparation::Queued,
        });
        Ok(())
    }

    fn finished_streaming(&self) -> Result<bool> {
        // 0x998437..0x998476 tests kind 1 for current status 1 and
        // an empty file pipeline. Kind 3 returns false directly.
        for link in &self.level.states[self.current].links {
            match link.kind {
                1 if self.mounted[self.zone(&link.zone)?] != 1 => return Ok(false),
                3 => return Ok(false),
                _ => {}
            }
        }
        Ok(true)
    }

    pub(super) fn begin_preparation(&mut self) -> Option<(u64, Vec<super::compiled_level::Resource>)> {
        let request = self.pending.as_mut()?;
        if !matches!(request.preparation, Preparation::Queued) { return None; }
        request.preparation = Preparation::Reading;
        Some((request.serial, request.resources.incoming.clone()))
    }

    pub(super) fn request_stream(&mut self) -> Option<StreamRequest> {
        let (serial, incoming) = self.begin_preparation()?;
        let statuses: Vec<_> = self.desired.iter().map(|&status| u32::from(status == 1)).collect();
        Some(StreamRequest {serial, incoming, active: self.resources(&statuses)})
    }

    pub(super) fn publish_stream(&mut self, serial: u64) {
        if self.pending.as_ref().is_some_and(|request| request.serial == serial &&
            matches!(request.preparation, Preparation::Prepared { .. })) {
            self.mounted = self.desired.iter().map(|&status| u32::from(status == 1)).collect();
            self.pending = None;
        }
    }

    pub(super) fn finish_preparation(&mut self, serial: u64, result: Result<Vec<PreparedResource>>) {
        if !self.accepts_preparation(serial) { return; }
        let request = self.pending.as_mut().unwrap();
        request.preparation = match result {
            Ok(resources) => Preparation::Prepared { resources },
            Err(error) => Preparation::Failed { error: format!("{error:#}") },
        };
    }

    pub(super) fn accepts_preparation(&self, serial: u64) -> bool {
        self.pending.as_ref().is_some_and(|request| request.serial == serial && matches!(request.preparation, Preparation::Reading))
    }

    pub(super) fn active_resource_requested(&self, path: &str) -> bool {
        self.level.zones.iter().zip(&self.desired).any(|(zone, status)| *status == 1 &&
            zone.files.iter().any(|resource| resource.path.eq_ignore_ascii_case(path)))
    }

    pub fn call(&mut self,lua:&mlua::Lua,name:&str,args:mlua::MultiValue)->mlua::Result<mlua::MultiValue> {
        use mlua::{FromLua,Value};
        if name == "LevelManager_HasStateFinishedStreaming" {
            let finished = self.finished_streaming().map_err(mlua::Error::external)?;
            return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(finished)]));
        }
        // WaitForLevelLoad helper: true while a zone/state stream is queued or still loading.
        if name == "BwxIsLevelLoadPending" {
            let pending = self.pending.is_some()
                || !self.finished_streaming().map_err(mlua::Error::external)?;
            return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(pending)]));
        }
        if name == "LevelManager_WaitingForStreamingSync" {
            let waiting = self.pending.is_some()
                || !self.finished_streaming().map_err(mlua::Error::external)?;
            return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(waiting)]));
        }
        if name == "LevelManager_HasZoneFinishedStreaming" {
            let zone_name = args.back().cloned().and_then(|v| lua.coerce_string(v).ok().flatten())
                .and_then(|s| s.to_str().ok().map(|s| s.split('\0').next().unwrap_or("").to_owned()))
                .unwrap_or_default();
            let done = self.level.zones.iter().position(|z| z.name.eq_ignore_ascii_case(&zone_name))
                .map_or(true, |idx| self.mounted.get(idx).copied() == self.desired.get(idx).copied());
            return Ok(mlua::MultiValue::from_vec(vec![Value::Boolean(done)]));
        }
        if matches!(name, "LevelManager_SetZoneStatusActive" | "LevelManager_SetZoneStatusUnloaded") {
            let zone_name = args.back().cloned().and_then(|v| lua.coerce_string(v).ok().flatten())
                .and_then(|s| s.to_str().ok().map(|s| s.split('\0').next().unwrap_or("").to_owned()))
                .unwrap_or_default();
            if let Some(idx) = self.level.zones.iter().position(|z| z.name.eq_ignore_ascii_case(&zone_name)) {
                let target = if name == "LevelManager_SetZoneStatusActive" { 1 } else { 0 };
                if self.desired.get(idx).copied() != Some(target) {
                    let available = self.resources(&self.mounted);
                    self.desired[idx] = target;
                    let requested = self.resources(&self.desired);
                    let only_in = |source: Vec<super::compiled_level::Resource>, other: &[super::compiled_level::Resource]| {
                        let keys = other.iter().map(|r| r.path.to_ascii_lowercase()).collect::<HashSet<_>>();
                        source.into_iter().filter(|r| !keys.contains(&r.path.to_ascii_lowercase())).collect()
                    };
                    let incoming = only_in(requested.clone(), &available);
                    let outgoing = only_in(available, &requested);
                    let current = self.current_state_name().to_owned();
                    self.serial = self.serial.wrapping_add(1);
                    self.pending = Some(Transition {
                        serial: self.serial,
                        from: current.clone(),
                        to: current,
                        resources: ResourceDelta { incoming, outgoing },
                        preparation: Preparation::Queued,
                    });
                }
            }
            return Ok(mlua::MultiValue::new());
        }
        let state=&self.level.states[self.current];
        let value=match name {
            "LevelManager_GetCurrentLevelName"=>Some(state.level.as_str()),
            "LevelManager_GetCurrentState"=>Some(state.name.as_str()),
            "LevelManager_GetCurrentInterior"=>self.interior.map(|zone|self.level.zones[zone].name.as_str()),
            "LevelManager_SetCurrentState"=>{
                let value=args.back().cloned().unwrap_or(Value::Nil);
                if matches!(value,Value::Nil){return Ok(mlua::MultiValue::new());}
                let string=mlua::String::from_lua(value,lua)?;let bytes=string.as_bytes();
                let value=std::str::from_utf8(bytes.split(|b|*b==0).next().unwrap_or_default()).map_err(mlua::Error::external)?;
                // Native lookup failure and selecting the same state are no-ops.
                let Some(next)=self.level.states.iter().position(|s|s.name.eq_ignore_ascii_case(value)) else{return Ok(mlua::MultiValue::new());};
                self.select(next).map_err(mlua::Error::external)?;
                return Ok(mlua::MultiValue::new());
            },
            _=>return Err(mlua::Error::external("Unknown compiled level operation")),
        };
        Ok(mlua::MultiValue::from_vec(vec![match value {Some(value)=>Value::String(lua.create_string(value)?),None=>Value::Nil}]))
    }
    pub fn summary(&self)->serde_json::Value {
        let state=&self.level.states[self.current];
        serde_json::json!({"level":state.level,"state":state.name,"interior":self.interior.map(|i|&self.level.zones[i].name),"pending_transition":self.pending,
            "streaming_finished":self.finished_streaming().ok(),
            "scope":"PC state selection, archive preparation and active-world publication; native preload residency remains partial"})
    }
}
