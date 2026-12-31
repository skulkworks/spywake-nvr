//! Translate the first format's settings once while preserving the physical stream prefixes and vault references.
use super::*;
use rusqlite::OptionalExtension;
use serde_json::json;
use std::os::unix::fs::MetadataExt;
use sw_api::{PutProfiles, Setting};

pub(crate) fn settings(p: &recorder::Policy) -> Result<Vec<Setting>> {
    let mut v = vec![];
    if let Some(m) = p.mode {
        v.push(Setting::Mode(match m {
            recorder::Mode::Continuous => sw_api::Mode::Continuous,
            recorder::Mode::Off => sw_api::Mode::Off,
            recorder::Mode::IncidentsOnly => sw_api::Mode::Incidents,
        }));
    }
    if let Some(t) = p.keep_days {
        let age = u64::from(t)
            .checked_mul(86_400_000_000)
            .and_then(|us| sw_api::Uint::try_from(us).ok())
            .ok_or(Error::Rule("invalid_value"))?;
        v.push(Setting::MaxAgeUs(age));
    }
    if let Some(n) = p.max_bytes {
        // A limit written before the recorder capped it may exceed an exact JSON number.
        v.push(Setting::MaxBytes(
            n.try_into().map_err(|_| Error::Rule("invalid_value"))?,
        ));
    }
    if let Some(n) = p.pre_seconds {
        v.push(Setting::PreRollUs((u64::from(n) * 1_000_000).try_into()?));
    }
    if let Some(n) = p.post_seconds {
        v.push(Setting::PostRollUs((u64::from(n) * 1_000_000).try_into()?));
    }
    Ok(v)
}
impl Control {
    /// Migrate a recorder snapshot, retaining its archive IDs, selected volume and opaque vault references.
    /// The caller supplies usernames from the private vault for displayable credential metadata.
    pub fn migrate_recorder(
        &mut self,
        legacy: &recorder::Database,
        username: impl Fn(&str) -> Option<String>,
    ) -> Result<()> {
        if self
            .db
            .query_row("SELECT migrated FROM control_config", [], |r| {
                r.get::<_, bool>(0)
            })?
        {
            return Ok(());
        }
        let cfg = legacy.load().map_err(|_| Error::Unavailable)?;
        self.authorized(Credential::Owner,"unix",|a|{
            if a.tx.query_row("SELECT migrated FROM control_config",[],|r|r.get::<_,bool>(0))?{return Ok(());}
            let location=id()?;
            let path=cfg.server.footage.to_str().ok_or(Error::Unavailable)?;
            let volume=legacy.volume(&cfg.server.footage).map_err(|_|Error::Unavailable)?;
            if let Some(tag)=volume {
                let meta=cfg.server.footage.metadata().ok().filter(|_|tag.is_present(&cfg.server.footage));
                a.tx.execute("INSERT INTO control_volumes VALUES(?,?,?,?,?)",params![location.as_str(),path,meta.as_ref().map(|m|m.dev() as i64).unwrap_or(-1),meta.as_ref().map(|m|m.ino() as i64).unwrap_or(-1),tag.as_str()])?;
            }
            a.save("storage",&location,1,json!({"name":"Recordings","directory":path,"purpose":"footage","reserve_bytes":0}))?;
            let mut defaults=policy::defaults(Some(location))?;
            for leaf in settings(&cfg.server.defaults)?{
                for p in [&mut defaults.main,&mut defaults.sub]{
                    if let Some(old)=p.iter_mut().find(|v|std::mem::discriminant(*v)==std::mem::discriminant(&leaf)){*old=leaf.clone();}
                }
            }
            a.seed_defaults(defaults)?;
            for cam in cfg.cameras{
                let public=match Id::try_from(cam.id.clone()){Ok(id)=>id,Err(_)=>id()?};
                a.tx.execute("INSERT INTO control_archives VALUES(?,?)",params![public.as_str(),cam.id])?;
                let reference=legacy.secret(&cam.id).map_err(|_|Error::Unavailable)?;
                let credential=if let Some(reference)=reference{
                    let existing:Option<String>=a.tx.query_row("SELECT id FROM control_vault WHERE kind='credential' AND ref=?",[&reference],|r|r.get(0)).optional()?;
                    if let Some(id)=existing{Some(Id::try_from(id)?)}else{
                        let id=id()?;
                        a.tx.execute("INSERT INTO control_vault VALUES('credential',?,?)",params![id.as_str(),reference])?;
                        a.save("credential",&id,1,json!({"name":cam.id,"username":username(&reference).unwrap_or_default()}))?;
                        Some(id)
                    }
                }else{None};
                let policies=PutProfiles{main:settings(&cam.policy.overlay(&cam.main.policy))?,sub:settings(&cam.policy.overlay(&cam.sub.policy))?};
                let value=json!({"name":cam.id,"enabled":true,"template_id":null,"credential_id":credential,"management":null,"endpoints":{"main":cam.main.url,"sub":cam.sub.url},"settings":policies});
                a.apply_item(ResourceKind::Camera,&public,1,value)?;
            }
            a.remember_retention()?;
            a.tx.execute("UPDATE control_config SET migrated=1",[])?;
            Ok(())
        })
    }
}

impl Control {
    /// Whether the first format's camera and location rows have been imported into the versioned API resources.
    pub fn recorder_migrated(&self) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT migrated FROM control_config", [], |r| r.get(0))?)
    }
}
