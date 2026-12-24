use super::*;
use crate::client::IssuePageKey;

#[derive(Default)]
pub(super) struct IssueStore {
    bodies: HashMap<Id, Issue>,
    asked: HashSet<(Id, i64)>,
    looked_up: HashMap<Id, Instant>,
    done: HashMap<Id, Issue>,
    rows: HashMap<Id, agentbench_core::IssueList>,
    pages: HashMap<IssuePageKey, DonePage>,
}

const LOOKUP_WAIT: Duration = Duration::from_secs(15);

fn shown(view: Option<u32>, id: Id) -> bool {
    view.is_none_or(|v| crate::hub::slot_of(id) == v)
}

#[derive(Default)]
struct DonePage {
    cursor: Option<Id>,
    loading: bool,
    end: bool,
}

impl IssueStore {
    pub(super) fn fill(&self, o: &mut Overview, view: Option<u32>) {
        for row in o.list_issues.iter_mut() {
            if let Some(full) = self.bodies.get(&row.id).filter(|f| f.updated_at == row.updated_at) {
                row.body_length = Some(full.body.chars().count());
            }
        }
        for i in o.issues.iter_mut().filter(|i| i.body.is_empty()) {
            if let Some(full) = self.bodies.get(&i.id).filter(|f| f.updated_at == i.updated_at) {
                i.body = full.body.clone();
            }
        }
        if !o.slim() {
            return;
        }
        let listed: HashSet<Id> = o.issues.iter().map(|i| i.id).collect();
        let mut done: Vec<Issue> = self
            .done
            .values()
            .filter(|i| shown(view, i.id) && !listed.contains(&i.id))
            .map(|i| match self.bodies.get(&i.id).filter(|f| f.updated_at == i.updated_at) {
                Some(full) => full.clone(),
                None => i.clone(),
            })
            .collect();
        done.sort_by_key(|i| std::cmp::Reverse(i.id));
        o.issues.extend(done);
    }

    fn take_body(&mut self, issue: Issue) {
        if issue.state == IssueState::Done {
            self.done.insert(issue.id, issue.clone().summary());
        } else {
            self.done.remove(&issue.id);
        }
        self.bodies.insert(issue.id, issue);
    }

    fn take_page(&mut self, key: IssuePageKey, list: Vec<Issue>) {
        let page = self.pages.entry(key).or_default();
        page.loading = false;
        page.end = list.len() < agentbench_core::DONE_PAGE;
        page.cursor = list.iter().map(|i| i.id).min().or(page.cursor);
        for i in list {
            self.done.insert(i.id, i);
        }
    }

    fn forget_pages(&mut self) {
        let bodies = &self.bodies;
        self.done.retain(|id, _| bodies.contains_key(id));
        self.pages.clear();
    }

    pub(super) fn forget_in_flight(&mut self) {
        self.asked.clear();
        self.looked_up.clear();
        for page in self.pages.values_mut() {
            page.loading = false;
        }
    }

    pub(super) fn done_complete(&self, key: &IssuePageKey) -> bool {
        self.pages.get(key).is_some_and(|p| p.end)
    }

    pub(super) fn body_of(&self, row: &agentbench_core::IssueList) -> Option<&str> {
        let full = self.held(row.id)?;
        (full.updated_at == row.updated_at).then_some(full.body.as_str())
    }

    pub(super) fn held(&self, id: Id) -> Option<&Issue> {
        self.bodies.get(&id)
    }

    pub(super) fn done_values(&self, view: Option<u32>) -> Vec<Issue> {
        let mut out: Vec<Issue> = self.done.values().filter(|i| shown(view, i.id)).cloned().collect();
        out.sort_by_key(|i| std::cmp::Reverse(i.id));
        out
    }

    pub(super) fn take_rows(&mut self, rows: Vec<agentbench_core::IssueList>) {
        for row in rows {
            self.rows.insert(row.id, row);
        }
    }

    pub(super) fn extra_rows(&self, view: Option<u32>) -> Vec<agentbench_core::IssueList> {
        self.rows.values().filter(|r| shown(view, r.id)).cloned().collect()
    }

    pub(super) fn debug_rows(&self) -> Vec<String> {
        self.bodies.iter().map(|(id, i)| format!("{id}:{}:{}", i.updated_at, i.depends_on.len())).collect()
    }

    pub(super) fn page_ends(&self) -> Vec<String> {
        self.pages.iter().map(|(k, p)| format!("{k:?}:{}:{}", p.loading, p.end)).collect()
    }
}

impl App {
    pub(super) fn issue_reply(&mut self, reply: Reply) {
        match reply {
            Reply::Issue(issue) => self.issue_store.take_body(issue),
            Reply::IssuePage(key, list) => self.issue_store.take_page(key, list),
            Reply::IssueRows(rows) => self.issue_store.take_rows(rows),
            _ => return,
        }
        if let Some(mut o) = self.overview.take() {
            self.issue_store.fill(&mut o, self.view);
            self.overview = Some(o);
        }
    }

    pub(super) fn issues_changed(&mut self) {
        let wanted: Vec<IssuePageKey> = self.issue_store.pages.keys().copied().collect();
        self.issue_store.forget_pages();
        for key in wanted {
            self.want_done(key, false);
        }
    }

    pub(super) fn want_body(&mut self, issue: &Issue) {
        if !issue.body.is_empty() || !self.server_has(issue.id, agentbench_core::API_SLIM_OVERVIEW) {
            return;
        }
        if self.issue_store.asked.insert((issue.id, issue.updated_at))
            && let Some(c) = &mut self.client
        {
            c.issue(issue.id);
        }
    }

    pub(super) fn awaiting_issue(&mut self, id: Id) -> bool {
        if !self.overview.as_ref().is_some_and(|o| o.slim()) {
            return false;
        }
        if let Some(at) = self.issue_store.looked_up.get(&id) {
            return at.elapsed() < LOOKUP_WAIT;
        }
        self.issue_store.looked_up.insert(id, Instant::now());
        if let Some(c) = &mut self.client {
            c.issue(id);
        }
        true
    }

    fn done_keys(&self, project: Option<Id>) -> Vec<IssuePageKey> {
        let state = IssueState::Done;
        match project {
            Some(p) => vec![IssuePageKey { project: Some(p), state, slot: crate::hub::slot_of(p) }],
            None => self
                .client
                .as_ref()
                .map(|c| c.slots())
                .unwrap_or_default()
                .into_iter()
                .map(|slot| IssuePageKey { project: None, state, slot })
                .collect(),
        }
    }

    pub(super) fn want_done_issues(&mut self, project: Option<Id>) {
        if !self.overview.as_ref().is_some_and(|o| o.slim()) {
            return;
        }
        for key in self.done_keys(project) {
            if !self.issue_store.pages.contains_key(&key) {
                self.want_done(key, false);
            }
        }
    }

    pub(super) fn more_done_issues(&mut self, project: Option<Id>) {
        for key in self.done_keys(project) {
            self.want_done(key, true);
        }
    }

    pub(super) fn done_issues_complete(&self, project: Option<Id>) -> bool {
        !self.overview.as_ref().is_some_and(|o| o.slim())
            || self.done_keys(project).iter().all(|k| self.issue_store.done_complete(k))
    }

    fn want_done(&mut self, key: IssuePageKey, more: bool) {
        if !self.server_has(crate::hub::tag(key.slot, 0), agentbench_core::API_SLIM_OVERVIEW) {
            return;
        }
        let page = self.issue_store.pages.entry(key).or_default();
        if page.loading || page.end || (more && page.cursor.is_none()) || (!more && page.cursor.is_some()) {
            return;
        }
        page.loading = true;
        let cursor = page.cursor;
        if let Some(c) = &mut self.client {
            c.issue_page(key, cursor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: Id, state: IssueState, body: &str, updated_at: i64) -> Issue {
        serde_json::from_value(serde_json::json!({
            "id": id, "project_id": 1, "title": format!("t{id}"), "body": body, "state": state,
            "priority": 0, "labels": [], "created_at": 0, "updated_at": updated_at,
        }))
        .unwrap()
    }

    fn slim(issues: Vec<Issue>) -> Overview {
        let mut o: Overview = serde_json::from_value(serde_json::json!({
            "version": "x", "agents": [], "projects": [], "worktrees": [], "issues": [], "sessions": [], "cursor": 1,
        }))
        .unwrap();
        o.issue_tally = agentbench_core::tally_issues(&issues);
        o.issues = issues.into_iter().filter(|i| i.state.is_open()).map(Issue::summary).collect();        o
    }

    #[test]
    fn a_narrowed_view_shows_no_cached_issue_of_another_server() {
        let (here, there) = (crate::hub::tag(0, 1), crate::hub::tag(1, 2));
        let mut s = IssueStore::default();
        for id in [here, there] {
            s.take_body(issue(id, IssueState::Done, "", 5));
            s.take_rows(vec![agentbench_core::IssueList::from(&issue(id, IssueState::Todo, "", 5))]);
        }
        let mut o = slim(Vec::new());
        o.issue_tally = agentbench_core::tally_issues(&[issue(there, IssueState::Done, "", 5)]);
        s.fill(&mut o, Some(1));
        assert_eq!(o.issues.iter().map(|i| i.id).collect::<Vec<_>>(), [there]);
        assert_eq!(s.done_values(Some(1)).iter().map(|i| i.id).collect::<Vec<_>>(), [there]);
        assert_eq!(s.extra_rows(Some(1)).iter().map(|r| r.id).collect::<Vec<_>>(), [there]);
        assert_eq!(s.done_values(None).len(), 2);
        assert_eq!(s.extra_rows(None).len(), 2);
    }

    #[test]
    fn a_fetched_body_fills_the_summary_until_the_issue_changes() {
        let mut s = IssueStore::default();
        s.take_body(issue(1, IssueState::Todo, "the details", 5));
        let mut o = slim(vec![issue(1, IssueState::Todo, "the details", 5)]);
        s.fill(&mut o, None);
        assert_eq!(o.issues[0].body, "the details");
        let mut later = slim(vec![issue(1, IssueState::Todo, "new details", 6)]);
        s.fill(&mut later, None);
        assert_eq!(later.issues[0].body, "", "a stale body is not shown");
    }

    fn listed(issues: Vec<Issue>) -> Overview {
        let mut o = slim(issues.clone());
        o.issues.clear();
        o.list_issues = issues.iter().map(agentbench_core::IssueList::from).collect();
        o
    }

    #[test]
    fn a_listed_issue_shows_its_body_once_it_has_been_fetched() {
        let mut s = IssueStore::default();
        let o = listed(vec![issue(1, IssueState::Todo, "the details", 5)]);
        assert!(o.list_issues[0].body_length.unwrap_or(0) > 0);
        s.take_body(issue(1, IssueState::Todo, "the details", 5));
        s.fill(&mut o.clone(), None);
        let row = &o.list_issues[0];
        assert_eq!(s.body_of(row), Some("the details"));
        s.take_body(issue(1, IssueState::Todo, "new details", 6));
        assert_eq!(s.body_of(row), None, "a body from an older version of the issue is not shown");
    }

    #[test]
    fn done_pages_join_the_open_issues_and_a_reopened_one_is_not_doubled() {
        let mut s = IssueStore::default();
        let key = IssuePageKey { project: Some(1), state: IssueState::Done, slot: 0 };
        s.take_page(key, vec![issue(3, IssueState::Done, "", 1), issue(2, IssueState::Done, "", 1)]);
        assert!(s.done_complete(&key));
        let mut o = slim(vec![issue(1, IssueState::Todo, "x", 1), issue(2, IssueState::Todo, "x", 2), issue(3, IssueState::Done, "x", 1)]);
        s.fill(&mut o, None);
        let ids: Vec<Id> = o.issues.iter().map(|i| i.id).collect();
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(o.issue_counts(1, None), [0, 2, 0, 0, 1]);
    }
}
