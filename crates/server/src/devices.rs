use crate::store::{Store, StoreError, now};
use agentbench_core::{Device, DeviceLease, Session, SessionId, SessionStatus};
use rusqlite::{OptionalExtension, params};

type Result<T> = std::result::Result<T, StoreError>;

pub fn live(status: SessionStatus) -> bool {
    !matches!(status, SessionStatus::Stopped | SessionStatus::Failed)
}

pub fn validate(devices: &[Device]) -> Result<Vec<Device>> {
    let mut out: Vec<Device> = Vec::new();
    for d in devices {
        let name = d.name.trim().to_string();
        let pattern = d.pattern.trim().to_string();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(StoreError("a device needs a name without spaces".into()));
        }
        if out.iter().any(|o| o.name == name) {
            return Err(StoreError(format!("device {name} is listed twice")));
        }
        regex::Regex::new(&pattern).map_err(|e| StoreError(format!("the pattern of device {name} is not a regular expression: {e}")))?;
        out.push(Device { name, pattern });
    }
    Ok(out)
}

pub fn parse_devices(spec: &str) -> Result<Vec<Device>> {
    let mut list = Vec::new();
    if spec.trim() == "none" {
        return Ok(list);
    }
    for part in spec.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (name, pattern) = part.split_once('=').ok_or_else(|| StoreError(format!("`{part}` is not name=pattern")))?;
        list.push(Device { name: name.into(), pattern: pattern.into() });
    }
    validate(&list)
}

pub enum Taken {
    Acquired(DeviceLease),
    Refused(DeviceLease),
}

impl Store {
    fn lease_row(&self, device: &str) -> Result<Option<(SessionId, i64, String)>> {
        Ok(self
            .read_db()
            .query_row("SELECT session, taken_at, reason FROM device_leases WHERE device = ?1", [device], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?)
    }

    fn lease_of(&self, device: &str, holder: SessionId, taken_at: i64, reason: String) -> DeviceLease {
        let session = self.session(holder).ok();
        DeviceLease {
            device: device.into(),
            session: Some(holder),
            title: session.as_ref().map(|s| s.title.clone()).unwrap_or_default(),
            issue_id: session.as_ref().and_then(|s| s.issue_id),
            taken_at,
            reason,
        }
    }

    fn holder_alive(&self, holder: SessionId) -> bool {
        self.session(holder).is_ok_and(|s| live(s.status))
    }

    pub fn lease(&self, device: &str) -> Result<Option<(DeviceLease, bool)>> {
        Ok(self.lease_row(device)?.map(|(holder, at, why)| (self.lease_of(device, holder, at, why), self.holder_alive(holder))))
    }

    pub fn leases(&self) -> Result<Vec<DeviceLease>> {
        let rows: Vec<(String, SessionId, i64, String)> = {
            let db = self.read_db();
            let mut stmt = db.prepare("SELECT device, session, taken_at, reason FROM device_leases ORDER BY device")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?
        };
        Ok(rows.into_iter().filter(|(_, h, _, _)| self.holder_alive(*h)).map(|(d, h, at, why)| self.lease_of(&d, h, at, why)).collect())
    }

    pub fn acquire_device(&self, device: &str, session: SessionId, reason: &str) -> Result<Taken> {
        let held = self.lease_row(device)?;
        if let Some((holder, at, why)) = &held
            && *holder != session
            && self.holder_alive(*holder)
        {
            return Ok(Taken::Refused(self.lease_of(device, *holder, *at, why.clone())));
        }
        let at = now();
        let db = self.db();
        let changed = match &held {
            Some((holder, _, _)) => db.execute(
                "UPDATE device_leases SET session = ?1, taken_at = ?2, reason = ?3 WHERE device = ?4 AND session = ?5",
                params![session, at, reason, device, holder],
            )?,
            None => db.execute(
                "INSERT OR IGNORE INTO device_leases (device, session, taken_at, reason) VALUES (?1, ?2, ?3, ?4)",
                params![device, session, at, reason],
            )?,
        };
        drop(db);
        if changed == 0 {
            return match self.lease_row(device)? {
                Some((holder, at, why)) if holder != session => Ok(Taken::Refused(self.lease_of(device, holder, at, why))),
                _ => self.acquire_device(device, session, reason),
            };
        }
        Ok(Taken::Acquired(self.lease_of(device, session, at, reason.into())))
    }

    pub fn release_device(&self, device: &str, session: SessionId) -> Result<bool> {
        Ok(self.db().execute("DELETE FROM device_leases WHERE device = ?1 AND session = ?2", params![device, session])? > 0)
    }

    pub fn release_devices_of(&self, session: SessionId) -> Result<usize> {
        Ok(self.db().execute("DELETE FROM device_leases WHERE session = ?1", [session])?)
    }

}

pub fn age_text(taken_at: i64, now_ms: i64) -> String {
    let secs = ((now_ms - taken_at) / 1000).max(0);
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        _ => format!("{}h{}m", secs / 3600, secs % 3600 / 60),
    }
}

pub fn holder_text(lease: &DeviceLease) -> String {
    let issue = lease.issue_id.map(|i| format!(" on issue #{i}")).unwrap_or_default();
    format!("session {} \"{}\"{issue}", lease.session.map(|s| s.to_string()).unwrap_or_default(), lease.title)
}

pub fn lines(store: &Store) -> String {
    let now_ms = now();
    store
        .leases()
        .unwrap_or_default()
        .iter()
        .map(|l| format!("Device {} held by {} for {}: {}\n", l.device, holder_text(l), age_text(l.taken_at, now_ms), l.reason))
        .collect()
}

pub fn refused_text(device: &str, lease: &DeviceLease) -> String {
    format!(
        "REFUSED: the shared device {device} is held by {} since {}: {}. Do not touch it. Work without it and say so in your report; the holder releases it when its test is done.",
        holder_text(lease),
        age_text(lease.taken_at, now()),
        lease.reason
    )
}

pub fn guard_hit(store: &Store, me: &Session, command: &str) -> Option<crate::guards::Hit> {
    if command.contains("--dry-run") {
        return None;
    }
    let project = store.project(me.project_id).ok()?;
    project.devices.iter().find_map(|d| {
        if !regex::Regex::new(&d.pattern).ok()?.is_match(command) {
            return None;
        }
        let held = store.lease_row(&d.name).ok().flatten();
        if let Some((holder, _, _)) = &held
            && *holder == me.id
        {
            return None;
        }
        let message = match held.filter(|(h, _, _)| store.holder_alive(*h)) {
            Some((h, at, why)) => format!(
                "The shared device {} is held by {}: two workers installed over each other and ruined a test. Do not touch it: work without it and say so in your report. It was taken {} ago: {}.",
                d.name,
                holder_text(&store.lease_of(&d.name, h, at, why.clone())),
                age_text(at, now()),
                why
            ),
            None => format!(
                "The shared device {0} is shared: two workers installed over each other and ruined a test. Take the lease first with `agentbench device acquire {0} \"why\"`, and `agentbench device release {0}` when your test is done (`agentbench device status {0}` shows the holder).",
                d.name
            ),
        };
        Some(crate::guards::Hit { id: format!("device-{}-needs-the-lease", d.name), ask: false, message })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testing::project;
    use agentbench_core::ProjectPatch;

    fn setup() -> (Store, Session, Session) {
        let store = Store::memory().unwrap();
        let (p, main) = project(&store, "/tmp/devices");
        let devices = vec![Device { name: "tv".into(), pattern: r"webos-install\.sh|nc\s+10\.100\.6\.13".into() }];
        store.update_project(p.id, &ProjectPatch { devices: Some(devices), ..Default::default() }).unwrap();
        let a = store.add_session(main.id, "native", "first", None, None).unwrap();
        let b = store.add_session(main.id, "native", "second", None, None).unwrap();
        (store, a, b)
    }

    fn won(t: &Taken) -> bool {
        matches!(t, Taken::Acquired(_))
    }

    #[test]
    fn a_live_holder_refuses_the_next_acquire_and_is_named() {
        let (s, a, b) = setup();
        assert!(won(&s.acquire_device("tv", a.id, "install").unwrap()));
        match s.acquire_device("tv", b.id, "me too").unwrap() {
            Taken::Refused(l) => {
                assert_eq!(l.session, Some(a.id));
                assert_eq!(l.title, "first");
                assert!(refused_text("tv", &l).contains("first"));
            }
            Taken::Acquired(_) => panic!("taken twice"),
        }
        assert!(won(&s.acquire_device("tv", a.id, "again").unwrap()));
        assert!(!s.release_device("tv", b.id).unwrap());
        assert!(s.release_device("tv", a.id).unwrap());
        assert!(won(&s.acquire_device("tv", b.id, "mine").unwrap()));
    }

    #[test]
    fn a_lease_of_a_stopped_holder_is_taken_over() {
        let (s, a, b) = setup();
        s.acquire_device("tv", a.id, "install").unwrap();
        s.db().execute("UPDATE sessions SET status = 'stopped' WHERE id = ?1", [a.id]).unwrap();
        assert!(s.leases().unwrap().is_empty());
        assert!(won(&s.acquire_device("tv", b.id, "mine").unwrap()));
        assert_eq!(s.leases().unwrap()[0].session, Some(b.id));
    }

    #[test]
    fn a_lease_of_a_deleted_holder_is_taken_over() {
        let (s, a, b) = setup();
        s.acquire_device("tv", a.id, "install").unwrap();
        s.db().execute("DELETE FROM sessions WHERE id = ?1", [a.id]).unwrap();
        assert!(won(&s.acquire_device("tv", b.id, "mine").unwrap()));
    }

    #[test]
    fn stopping_a_session_releases_its_lease() {
        let (s, a, _) = setup();
        s.acquire_device("tv", a.id, "install").unwrap();
        assert_eq!(s.leases().unwrap().len(), 1);
        s.set_status(a.id, SessionStatus::Stopped).unwrap();
        assert!(s.lease("tv").unwrap().is_none());
    }

    #[test]
    fn closing_a_session_releases_its_lease() {
        let (s, a, _) = setup();
        s.acquire_device("tv", a.id, "install").unwrap();
        s.delete_session(a.id).unwrap();
        assert!(s.lease("tv").unwrap().is_none());
    }

    #[test]
    fn the_guard_needs_the_lease_for_a_matching_command_and_names_the_holder() {
        let (s, a, b) = setup();
        let cmd = "scripts/webos-install.sh build.ipk";
        let hit = guard_hit(&s, &a, cmd).expect("refused without a lease");
        assert!(hit.message.contains("agentbench device acquire tv"));
        s.acquire_device("tv", a.id, "install").unwrap();
        assert!(guard_hit(&s, &a, cmd).is_none());
        let other = guard_hit(&s, &b, cmd).expect("refused for another session");
        assert!(other.message.contains("first"));
        assert!(guard_hit(&s, &b, "cargo test").is_none());
    }

    #[test]
    fn a_bash_call_through_the_tool_path_needs_the_lease_and_allows_a_dry_run() {
        use agent_native::Api;
        let (s, a, b) = setup();
        let api = crate::tools::StoreApi::new(s.clone());
        let check = |who: &Session, command: &str| {
            api.call("check_guard", &serde_json::json!({ "tool": "bash", "args": { "command": command } }), who.id).unwrap()
        };
        let install = "scripts/webos-install.sh app.ipk";
        assert_eq!(check(&a, install)["hit"], "device-tv-needs-the-lease");
        assert!(check(&a, "scripts/webos-install.sh --dry-run app.ipk")["hit"].is_null());
        s.acquire_device("tv", a.id, "install").unwrap();
        assert!(check(&a, install)["hit"].is_null());
        let other = check(&b, install);
        assert_eq!(other["hit"], "device-tv-needs-the-lease");
        assert!(other["message"].as_str().unwrap().contains("first"));
        assert!(check(&b, "cargo test")["hit"].is_null());
    }

    #[test]
    fn a_dry_run_is_allowed_without_the_lease() {
        let (s, a, _) = setup();
        assert!(guard_hit(&s, &a, "scripts/webos-install.sh --dry-run build.ipk").is_none());
    }

    #[test]
    fn twenty_races_for_one_device_have_exactly_one_winner() {
        for _ in 0..20 {
            let (s, a, b) = setup();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let run = |id: SessionId| {
                let s = s.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    s.acquire_device("tv", id, "race").unwrap()
                })
            };
            let (x, y) = (run(a.id), run(b.id));
            let results = [x.join().unwrap(), y.join().unwrap()];
            assert_eq!(results.iter().filter(|r| won(r)).count(), 1);
            assert_eq!(s.leases().unwrap().len(), 1);
        }
    }

    #[test]
    fn devices_round_trip_through_the_project_and_bad_ones_are_refused() {
        let (s, a, _) = setup();
        let p = s.project(a.project_id).unwrap();
        assert_eq!(p.devices[0].name, "tv");
        let list = parse_devices("tv=webos-install\\.sh\npi=ssh pi@10\\.0\\.0\\.5").unwrap();
        let set = s.update_project(p.id, &ProjectPatch { devices: Some(list.clone()), ..Default::default() }).unwrap();
        assert_eq!(set.devices, list);
        assert_eq!(s.project(p.id).unwrap().devices, list);
        assert!(parse_devices("tv").is_err());
        assert!(parse_devices("tv=(").is_err());
        assert!(parse_devices("tv=a\ntv=b").is_err());
        assert!(parse_devices("none").unwrap().is_empty());
    }
}
