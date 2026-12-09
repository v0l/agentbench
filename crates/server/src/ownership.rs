use crate::store::Store;
use std::path::Path;

pub const OWNER_SETTING: &str = "store_owner";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Ownership {
    #[default]
    Owner,
    Copy(String),
}

impl Ownership {
    pub fn disabled(&self) -> Option<&str> {
        match self {
            Ownership::Owner => None,
            Ownership::Copy(why) => Some(why),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub recorded: Option<String>,
    pub here: String,
    pub default_home: bool,
    pub has_sessions: bool,
    pub adopt: bool,
    pub no_agents: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    pub ownership: Ownership,
    pub record: Option<String>,
}

pub fn decide(f: &Facts) -> Decision {
    let copy = |why: &str| Decision { ownership: Ownership::Copy(why.into()), record: None };
    if f.no_agents {
        return copy("agents were turned off for this server");
    }
    if f.adopt {
        return Decision { ownership: Ownership::Owner, record: Some(f.here.clone()) };
    }
    match &f.recorded {
        Some(r) if *r == f.here => Decision { ownership: Ownership::Owner, record: None },
        Some(_) => copy("copy of the store, agents disabled"),
        None if f.has_sessions && !f.default_home => copy("copy of the store, agents disabled"),
        None => Decision { ownership: Ownership::Owner, record: Some(f.here.clone()) },
    }
}

fn identity(db: &Path) -> String {
    std::fs::canonicalize(db).unwrap_or_else(|_| db.to_path_buf()).to_string_lossy().into_owned()
}

pub fn claim(store: &Store, db: &Path, default_db: &Path, adopt: bool, no_agents: bool) -> Result<Ownership, String> {
    let facts = Facts {
        recorded: store.setting(OWNER_SETTING).map_err(|e| e.0)?,
        here: identity(db),
        default_home: identity(db) == identity(default_db),
        has_sessions: !store.sessions().map_err(|e| e.0)?.is_empty(),
        adopt,
        no_agents,
    };
    let decision = decide(&facts);
    if let Some(id) = &decision.record {
        store.set_setting(OWNER_SETTING, id).map_err(|e| e.0)?;
    }
    Ok(decision.ownership)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(recorded: Option<&str>, here: &str) -> Facts {
        Facts { recorded: recorded.map(Into::into), here: here.into(), ..Default::default() }
    }

    #[test]
    fn the_rule_table() {
        let rows: Vec<(&str, Facts, bool, Option<&str>)> = vec![
            ("fresh store claims", facts(None, "/a/db"), false, Some("/a/db")),
            ("same path stays owner", facts(Some("/a/db"), "/a/db"), false, None),
            ("other path is a copy", facts(Some("/a/db"), "/b/db"), true, None),
            ("unclaimed with sessions elsewhere is a copy", Facts { has_sessions: true, ..facts(None, "/b/db") }, true, None),
            ("unclaimed with sessions in the default home claims", Facts { has_sessions: true, default_home: true, ..facts(None, "/a/db") }, false, Some("/a/db")),
            ("adopt claims a copy", Facts { adopt: true, ..facts(Some("/a/db"), "/b/db") }, false, Some("/b/db")),
            ("no agents wins over the owner", Facts { no_agents: true, ..facts(Some("/a/db"), "/a/db") }, true, None),
            ("no agents wins over adopt", Facts { no_agents: true, adopt: true, ..facts(None, "/a/db") }, true, None),
        ];
        for (name, f, copy, record) in rows {
            let d = decide(&f);
            assert_eq!(d.ownership.disabled().is_some(), copy, "{name}");
            assert_eq!(d.record.as_deref(), record, "{name}");
        }
    }

    #[test]
    fn a_backup_of_the_store_in_another_folder_is_a_copy() {
        let live = tempfile::tempdir().unwrap();
        let copy = tempfile::tempdir().unwrap();
        let db = live.path().join("agentbench.db");
        let store = Store::open_with_memory(&db, live.path().join("memory")).unwrap();
        let (_, main) = crate::store::testing::project(&store, "/tmp");
        store.add_session(main.id, "echo", "s", None, None).unwrap();
        assert_eq!(claim(&store, &db, &db, false, false).unwrap(), Ownership::Owner);
        drop(store);
        std::fs::copy(&db, copy.path().join("agentbench.db")).unwrap();
        let other = copy.path().join("agentbench.db");
        let store = Store::open_with_memory(&other, copy.path().join("memory")).unwrap();
        assert!(claim(&store, &other, &db, false, false).unwrap().disabled().is_some());
        assert_eq!(claim(&store, &other, &db, true, false).unwrap(), Ownership::Owner);
    }
}
