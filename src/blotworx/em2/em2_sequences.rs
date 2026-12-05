//! Original ConversationComponent resources and PC FireSequence admission.
//! A prepared request is not a started SequencePlayer or a completed event.
use anyhow::{Context,Result,ensure};
use std::collections::HashMap;
#[derive(serde::Serialize)]
struct Resource {path:String,key:String,sequence:super::sequence44::Sequence}
#[derive(serde::Serialize)]
struct Start {owner:usize,resource:usize,context:Option<usize>,cursor:usize}
#[derive(serde::Serialize)]
struct ActiveDialog {event:usize,line:super::em2_dialogue::Line,selection:usize,serial:u64}
enum Phase { Dialogue(ActiveDialog), Delay(f32) }
struct Active { request: Start, phase: Phase }
enum Next { Dialogue(usize, super::em2_dialogue::Line), Delay(f32), End(Option<u16>) }
#[derive(serde::Serialize)]
struct Finished { name: String, end_flags: Option<u16> }
#[derive(Default)]
pub(super) struct Catalog {
    resources:Vec<Resource>,names:HashMap<String,usize>,registrations:HashMap<usize,Vec<usize>>,
    errors:Vec<serde_json::Value>,pending:Option<Start>,dictionary:Option<super::em2_dialogue::Dictionary>,active:Option<Active>,playtest_completed:u64,playtest_interrupted:u64,dialogue_serial:u64,
    last_finished: Option<Finished>,
    completed_delays: u64,
}
fn filename(path:&str)->Result<&str> {
    // LoadSequence: prefer the last backslash; the end is the first dot.
    let start=path.rfind('\\').or_else(||path.rfind('/')).context("Sequence declaration has no folder separator")?+1;
    let end=path.find('.').unwrap_or(path.len());ensure!(start<end,"Invalid sequence filename range");Ok(&path[start..end])
}
impl Catalog {
    pub fn load(entities:&[super::assets::RuntimeEntity],files:&[epic_mickey_lib_rs::packfile::VirtualFile])->Result<Self> {
        let mut catalog=Self::default();
        catalog.admit(entities,0,files)?;
        Ok(catalog)
    }
    pub(super) fn admit(&mut self,entities:&[super::assets::RuntimeEntity],base:usize,files:&[epic_mickey_lib_rs::packfile::VirtualFile])->Result<()> {
        let sources=files.iter().map(|f|(f.path.replace('\\',"/").to_ascii_lowercase(),f)).collect::<HashMap<_,_>>();
        for (index,entity) in entities.iter().enumerate() {
            let owner=base+index;
            for component in entity.components.iter().filter(|c|c.class_name=="ConversationComponent") {
                // The native array property defaults empty. Player/archetype
                // components legitimately omit an empty serialized list.
                let Some(paths)=component.properties.iter().find(|p|p.name=="Sequences").map(|p|&p.value) else{continue;};
                for path in super::actor_scripts::authored_paths(paths).with_context(||format!("Conversation sequence declarations on {}",entity.name))? {
                    let result=(||->Result<usize> {
                        let key=filename(&path)?;
                        if let Some(&id)=self.names.get(key){return Ok(id);}
                        let source=sources.get(&path.replace('\\',"/").to_ascii_lowercase()).with_context(||format!("Missing sequence asset {path}"))?;
                        let sequence=super::sequence44::load(&source.data).with_context(||format!("Sequence {path}"))?;
                        let id=self.resources.len();self.names.insert(key.into(),id);
                        self.resources.push(Resource {path:source.path.clone(),key:key.into(),sequence});Ok(id)
                    })();
                    match result {Ok(id)=>self.registrations.entry(owner).or_default().push(id),
                        Err(error)=>self.errors.push(serde_json::json!({"owner":owner,"entity":entity.name,"path":path,"error":format!("{error:#}")})),}
                }
            }
        }Ok(())
    }
    pub(super) fn retire(&mut self, owner:usize) {
        self.registrations.remove(&owner);
        if self.pending.as_ref().is_some_and(|request|request.owner==owner) { self.pending=None; }
        if self.active.as_ref().is_some_and(|dialogue|dialogue.request.owner==owner) {
            self.active=None;
            self.playtest_interrupted+=1;
        }
    }
    /// a504f0 checks owner registration before CanStart. Null/unknown decline.
    /// No active player exists until presentation start is actually committed.
    pub fn prepare(&mut self,owner:Option<usize>,name:Option<&str>,context:Option<usize>,player_index:Option<usize>,globals:&super::em2_global_state::State,forced:bool)->Result<bool> {
        let Some((owner,name))=owner.zip(name) else{return Ok(false);};
        let Some(&resource)=self.names.get(name) else{return Ok(false);};
        if !self.registrations.get(&owner).is_some_and(|ids|ids.contains(&resource)){return Ok(false);}
        let sequence=&self.resources[resource].sequence;
        if let Some(active)=self.active.as_ref() {
            let current=&self.resources[active.request.resource].sequence;
            // PC a4ff60..a50017: same bound owner/name, blocking,
            // uninterruptible, then important-current vs ordinary-incoming.
            let admitted = if forced {
                // SequenceManager::ForceSequence declines the same play and a
                // blocking, uninterruptible sequence (EM2 Wii U cross-reference).
                (active.request.owner != owner || active.request.resource != resource)
                    && (current.flags & 2 == 0 || current.flags & 0x20 != 0)
            } else {
                active_admits(active.request.owner,&current.name,current.flags,owner,name,sequence.flags)
            };
            if !admitted {return Ok(false);}
        }
        if forced {
            self.pending=Some(Start {owner,resource,context,cursor:0});
            return Ok(true);
        }
        // PC b07200/b07230/b07240: forced-only, Mickey-only, Oswald-only.
        if sequence.flags&0x800!=0 {return Ok(false);}
        if sequence.flags&0x4000!=0 && player_index!=Some(0) {return Ok(false);}
        if sequence.flags&0x8000!=0 && player_index!=Some(1) {return Ok(false);}
        // PC b072c0 checks the once-only mask0x8 before the condition tree.
        if sequence.flags&8!=0 {
            let bytes=sequence.name.as_bytes();let mut played=bytes[..bytes.len().min(127)].to_vec();
            played.extend_from_slice(&b"_Played"[..(127-played.len()).min(7)]);
            if globals.get(std::str::from_utf8(&played)?).is_some_and(|value|value!=0){return Ok(false);}
        }
        if !condition(sequence.condition.tag,&sequence.condition.fields,globals)? {return Ok(false);}
        self.pending=Some(Start {owner,resource,context,cursor:0});Ok(true)
    }
    /// ConversationComponent use: the first of the owner's authored sequences whose
    /// start checks and condition tree pass is prepared (authored order).
    pub fn prepare_conversation(&mut self,owner:usize,context:Option<usize>,player_index:Option<usize>,globals:&super::em2_global_state::State)->Result<bool> {
        let names:Vec<String>=self.registrations.get(&owner).map(|ids|ids.iter().map(|&id|self.resources[id].key.clone()).collect()).unwrap_or_default();
        for name in &names {
            match self.prepare(Some(owner),Some(name),context,player_index,globals,false) {
                Ok(true)=>return Ok(true),
                Ok(false)=>{
                    let resource=self.names[name.as_str()];let seq=&self.resources[resource].sequence;
                    let text=seq.condition.fields.to_string();
                    let values:Vec<String>=text.split("\"name\":\"").skip(1).filter_map(|t|t.split('"').next()).map(|n|format!("{n}={:?}",globals.get(n))).collect();
                    log::info!("EM2 conversation candidate {name}: declined (flags {:#x}, globals {})",seq.flags,values.join(", "));
                }
                Err(error)=>log::info!("EM2 conversation candidate {name}: {error:#}"),
            }
        }
        Ok(false)
    }
    pub fn force_interrupt(&mut self,owner:Option<usize>,name:Option<&str>)->bool {
        let matches = self.is_playing(owner, name);
        if matches {
            self.active = None;
            self.playtest_interrupted += 1;
        }
        matches
    }

    pub(super) fn is_playing(&self, owner: Option<usize>, name: Option<&str>) -> bool {
        self.active.as_ref().is_some_and(|active| owner == Some(active.request.owner)
            && name == Some(self.resources[active.request.resource].key.as_str()))
    }

    pub(super) fn is_any_playing(&self) -> bool { self.active.is_some() }
    pub fn enable_playtest(&mut self,root:&std::path::Path,language:&str)->Result<()> {
        if self.dictionary.is_none(){self.dictionary=Some(super::em2_dialogue::Dictionary::load(root,language)?);}Ok(())
    }
    pub fn present_prepared(&mut self, globals: &mut super::em2_global_state::State,
        mut schedule: impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<bool> {
        let Some(dictionary) = self.dictionary.as_ref() else { return Ok(false) };
        let request = self.pending.as_mut().context("No admitted sequence to present")?;
        let sequence = &self.resources[request.resource].sequence;
        let next = advance_request(sequence, dictionary, request, globals, &mut schedule)?;
        let request = self.pending.take().unwrap();
        if self.active.take().is_some() { self.playtest_interrupted += 1; }
        self.commit(request, next, globals)?;
        Ok(true)
    }

    fn dialogue(&self) -> Option<(&Active, &ActiveDialog)> {
        let active = self.active.as_ref()?;
        match &active.phase { Phase::Dialogue(dialogue) => Some((active, dialogue)), Phase::Delay(_) => None }
    }

    pub(super) fn active_line(&self) -> Option<(u64, &super::em2_dialogue::Line, bool)> {
        self.dialogue().map(|(_, dialogue)| (dialogue.serial, &dialogue.line, self.blocks_playtest_input()))
    }

    pub(super) fn active_voice(&self) -> Option<(u64, usize, &str)> {
        let (active, dialogue) = self.dialogue()?;
        let key = dialogue.line.audio_key.as_deref().filter(|key| !key.is_empty())?;
        Some((dialogue.serial, active.request.owner, key))
    }

    pub fn blocks_playtest_input(&self) -> bool {
        self.active.as_ref().is_some_and(|active| self.resources[active.request.resource].sequence.flags & 2 != 0)
    }

    pub fn answer_playtest(&mut self, answer: usize, globals: &mut super::em2_global_state::State,
        schedule: impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<()> {
        if let Some((active, dialogue)) = self.dialogue() {
            let _ = (active, dialogue, answer);
            return self.advance_active(globals, schedule);
        }
        Ok(())
    }

    pub(super) fn advance(&mut self, delta: f32, globals: &mut super::em2_global_state::State,
        schedule: impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<()> {
        let Some(Active { phase: Phase::Delay(remaining), .. }) = self.active.as_mut() else { return Ok(()); };
        *remaining -= delta;
        if *remaining > 0. { return Ok(()); }
        self.advance_active(globals, schedule)?;
        self.completed_delays += 1;
        Ok(())
    }

    fn advance_active(&mut self, globals: &mut super::em2_global_state::State,
        mut schedule: impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<()> {
        let active = self.active.as_mut().context("Sequence player has no active request")?;
        let sequence = &self.resources[active.request.resource].sequence;
        let dictionary = self.dictionary.as_ref().context("Active dialogue dictionary unavailable")?;
        let next = advance_request(sequence, dictionary, &mut active.request, globals, &mut schedule)?;
        let request = self.active.take().unwrap().request;
        self.commit(request, next, globals)
    }

    fn commit(&mut self, request: Start, next: Next, globals: &mut super::em2_global_state::State) -> Result<()> {
        let phase = match next {
            Next::Dialogue(event, line) => {
                self.dialogue_serial = self.dialogue_serial.wrapping_add(1);
                Phase::Dialogue(ActiveDialog { event, line, selection: 0, serial: self.dialogue_serial })
            }
            Next::Delay(seconds) => Phase::Delay(seconds),
            Next::End(end_flags) => {
                let sequence = &self.resources[request.resource].sequence;
                finish_request(sequence, globals)?;
                self.last_finished = Some(Finished { name: sequence.name.clone(), end_flags });
                self.playtest_completed += 1;
                return Ok(());
            }
        };
        self.active = Some(Active { request, phase });
        Ok(())
    }

    pub fn draw_playtest(&mut self, ui: &egui::Ui, pad_edges: u16, globals: &mut super::em2_global_state::State,
        schedule: impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<()> {
        let answer = self.active.as_mut().and_then(|active| match &mut active.phase {
            Phase::Dialogue(dialogue) => super::dialogue_panel::draw(ui, &dialogue.line.speaker, &dialogue.line.text, Some(&[]), &mut dialogue.selection, pad_edges),
            Phase::Delay(_) => None,
        });
        if let Some(answer) = answer { self.answer_playtest(answer, globals, schedule)?; }
        Ok(())
    }

    pub fn pending_description(&self)->String {
        let Some(start)=&self.pending else{return "No prepared sequence".into();};
        let resource=&self.resources[start.resource];
        format!("{} ({}, first event {:?}) requires SequencePlayer presentation start; request retained",resource.key,resource.path,resource.sequence.events.first().map(|e|e.tag))
    }
    pub fn summary(&self)->serde_json::Value {
        serde_json::json!({"resources":self.resources.len(),"registered_entities":self.registrations.len(),"load_errors":self.errors,
            "pending_start":self.pending.as_ref().map(|s|serde_json::json!({"owner":s.owner,"context":s.context,"resource":&self.resources[s.resource]})),
            "active":self.active.is_some(),"playtest_dialogue":self.dialogue().map(|(active, dialogue)| serde_json::json!({
                "request": active.request, "event": dialogue.event, "line": dialogue.line, "selection": dialogue.selection,
                "blocking": self.blocks_playtest_input(), "serial": dialogue.serial,
            })),"active_delay":self.active.as_ref().and_then(|active| match &active.phase {Phase::Delay(remaining)=>Some(*remaining), _=>None}),
            "last_finished":self.last_finished,"completed_delays":self.completed_delays,"dictionary":self.dictionary.as_ref().map(|d|&d.source),"playtest_completed":self.playtest_completed,"playtest_interrupted":self.playtest_interrupted,"scope":"Native admission and current dictionary line for the PC HUD; simple dialogue acknowledgement and authored Lua callbacks use the shared scheduler. Voice timing, speaking animation and other event receivers remain pending"})
    }
}
fn active_admits(current_owner:usize,current_name:&str,current_flags:u16,incoming_owner:usize,incoming_name:&str,incoming_flags:u16)->bool {
    !(current_owner==incoming_owner && current_name==incoming_name)
        && current_flags&2==0 && current_flags&0x20!=0
        && (current_flags&0x10==0 || incoming_flags&0x10!=0)
}

/// SequenceEventLuaCall::Execute schedules source on the bound entity through
/// ScriptSystemThread::ExecuteStringOnThread. It does not wait for completion.
/// Advance only after successful admission, so a later unsupported event cannot
/// cause an earlier Lua event to be scheduled twice when retried.
fn advance_request(sequence:&super::sequence44::Sequence,dictionary:&super::em2_dialogue::Dictionary,request:&mut Start,globals:&mut super::em2_global_state::State,schedule:&mut impl FnMut(&str,usize)->Result<()>)->Result<Next> {
    while let Some(event)=sequence.events.get(request.cursor) {
        match event.tag {
            0=>{let line=dictionary.line(&event.fields)?;let index=request.cursor;request.cursor+=1;return Ok(Next::Dialogue(index,line));}
            7=>{if let Some(source)=event.fields["lua"].as_str().filter(|s|!s.is_empty()){schedule(source,request.owner)?;}request.cursor+=1;}
            // multi-line dialog: show the first line (selection mode not reproduced)
            1=>{
                let index=request.cursor;request.cursor+=1;
                if let Some(first)=event.fields["dialogs"].as_array().and_then(|d|d.first()) {
                    return Ok(Next::Dialogue(index,dictionary.line(&serde_json::json!({"dialog":first}))?));
                }
            }
            // global changes (flag treated as "add to current value"; inferred, not reverse engineered)
            9=>{
                if let Some(changes)=event.fields["changes"].as_array() {for change in changes {
                    let (Some(name),Some(value))=(change["name"].as_str(),change["value"].as_i64()) else {continue};
                    let value=if event.fields["flag"].as_bool()==Some(true) {i64::from(globals.get(name).unwrap_or(0))+value}else{value};
                    if globals.set(name,value.clamp(i16::MIN as i64,i16::MAX as i64) as i32).is_none() {log::warn!("Sequence global {name} is not registered");}
                }}
                request.cursor+=1;
            }
            // A top-level End closes the sequence. Later authored rows are unreachable.
            8 => {
                let mode = event.fields["mode"].as_u64().context("Missing sequence End mode")?;
                request.cursor += 1;
                return Ok(Next::End(Some(u16::try_from(mode)?)));
            }
            // The authored delay is latent and rearms each time the sequence starts.
            10 => {
                let seconds = event.fields["seconds"].as_f64().context("Missing sequence delay")? as f32;
                request.cursor += 1;
                if seconds > 0. { return Ok(Next::Delay(seconds)); }
            }
            tag=>{
                // Other event receivers (animations, inventory, cameras...) aren't built yet: skip the
                // event instead of stopping the level's scripts, and say so once per kind.
                static SEEN:std::sync::Mutex<Option<std::collections::HashSet<u16>>>=std::sync::Mutex::new(None);
                if SEEN.lock().map(|mut s|s.get_or_insert_with(Default::default).insert(tag)).unwrap_or(false) {
                    log::warn!("EM2 world service not implemented (ignored): SequenceEvent{tag}");
                }
                request.cursor+=1;
            }
        }
    }Ok(Next::End(None))
}
fn finish_request(sequence:&super::sequence44::Sequence,globals:&mut super::em2_global_state::State)->Result<()> {
    if sequence.flags&8!=0 {
        let bytes=sequence.name.as_bytes();let mut key=bytes[..bytes.len().min(127)].to_vec();key.extend_from_slice(&b"_Played"[..(127-key.len()).min(7)]);
        let key=std::str::from_utf8(&key)?;ensure!(globals.set(key,1).is_some(),"Once-only sequence global {key} is not registered");
    }Ok(())
}

fn condition(tag:u16,fields:&serde_json::Value,globals:&super::em2_global_state::State)->Result<bool> {
    Ok(match tag {
        0|1=>{
            let mut value=tag==0;
            for child in fields["children"].as_array().context("Missing sequence conditions")? {
                let next=condition(child["tag"].as_u64().context("Missing condition tag")? as u16,&child["fields"],globals)?;
                if tag==0 && !next {return Ok(false);}if tag==1 && next {return Ok(true);}value=next;
            }value
        },
        2=>{
            let Some(actual)=fields["name"].as_str().and_then(|name|globals.get(name)) else{return Ok(false);};
            let expected=fields["value"].as_i64().context("Missing condition value")? as i16;
            match fields["comparison"].as_u64().context("Missing condition comparison")? {
                0=>actual==expected,1=>actual!=expected,2=>actual>expected,3=>actual>=expected,4=>actual<expected,5=>actual<=expected,_=>false,
            }
        },
        _=>anyhow::bail!("Apprentice44 condition {tag} requires its original mood/inventory/quest service"),
    })
}
