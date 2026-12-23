use std::collections::{HashMap, HashSet};

use crate::{Session, SessionId, SessionStatus};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub running: usize,
    pub waiting: usize,
    pub done: usize,
}

impl Tally {
    fn add(&mut self, status: SessionStatus) {
        match status {
            SessionStatus::Running => self.running += 1,
            SessionStatus::Waiting => self.waiting += 1,
            _ => self.done += 1,
        }
    }

    pub fn total(self) -> usize {
        self.running + self.waiting + self.done
    }

    pub fn label(self) -> String {
        [(self.running, "running"), (self.waiting, "waiting"), (self.done, "done")]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, word)| format!("{n} {word}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Debug)]
pub struct Row<T> {
    pub item: T,
    pub depth: usize,
    pub kids: Tally,
    pub open: bool,
}

struct Tree<T> {
    items: Vec<Option<T>>,
    ids: Vec<SessionId>,
    statuses: Vec<SessionStatus>,
    children: Vec<Vec<usize>>,
}

impl<T> Tree<T> {
    fn emit(&mut self, at: usize, depth: usize, folded: &HashSet<SessionId>, rows: &mut Vec<Row<T>>) -> Tally {
        let mut kids = Tally::default();
        let Some(item) = self.items[at].take() else { return kids };
        let open = !folded.contains(&self.ids[at]);
        let here = rows.len();
        rows.push(Row { item, depth, kids, open });
        for child in std::mem::take(&mut self.children[at]) {
            if self.items[child].is_none() {
                continue;
            }
            kids.add(self.statuses[child]);
            let below = self.emit(child, depth + 1, folded, rows);
            kids.running += below.running;
            kids.waiting += below.waiting;
            kids.done += below.done;
        }
        rows[here].kids = kids;
        if !open {
            rows.truncate(here + 1);
        }
        kids
    }
}

pub fn nest<T>(
    items: Vec<T>,
    of: impl Fn(&T) -> &Session,
    supervisor: Option<SessionId>,
    folded: &HashSet<SessionId>,
) -> Vec<Row<T>> {
    let n = items.len();
    let index: HashMap<SessionId, usize> = items.iter().enumerate().map(|(i, t)| (of(t).id, i)).collect();
    let parents: Vec<Option<usize>> = items
        .iter()
        .map(|t| of(t).parent.filter(|p| Some(*p) != supervisor).and_then(|p| index.get(&p).copied()))
        .collect();
    let mut children = vec![Vec::new(); n];
    for (i, parent) in parents.iter().enumerate() {
        if let Some(p) = parent {
            children[*p].push(i);
        }
    }
    let ids = items.iter().map(|t| of(t).id).collect();
    let statuses = items.iter().map(|t| of(t).status).collect();
    let mut tree = Tree { items: items.into_iter().map(Some).collect(), ids, statuses, children };
    let mut rows = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    for start in 0..n {
        if placed[start] {
            continue;
        }
        let mut top = start;
        let mut seen = HashSet::from([start]);
        while let Some(p) = parents[top].filter(|p| seen.insert(*p)) {
            top = p;
        }
        let mut below = vec![top];
        while let Some(i) = below.pop() {
            if !placed[i] {
                placed[i] = true;
                below.extend(&tree.children[i]);
            }
        }
        tree.emit(top, 0, folded, &mut rows);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> SessionId {
        serde_json::from_value(serde_json::json!(format!("00000000-0000-0000-0000-0000000000{n:02}"))).unwrap()
    }

    fn session(n: u8, parent: Option<u8>, status: &str) -> Session {
        serde_json::from_value(serde_json::json!({
            "id": id(n), "project_id": 1, "worktree_id": 1, "agent": "a", "title": n.to_string(),
            "cwd": "/", "model": null, "issue_id": null, "parent": parent.map(id), "status": status,
            "agent_session": null, "usage": crate::Usage::default(), "created_at": 0, "updated_at": 0,
        }))
        .unwrap()
    }

    fn shape(list: &[Session], supervisor: Option<u8>, folded: &[u8]) -> Vec<(String, usize, String)> {
        let folded = folded.iter().map(|n| id(*n)).collect();
        nest(list.to_vec(), |s| s, supervisor.map(id), &folded)
            .into_iter()
            .map(|r| (r.item.title, r.depth, r.kids.label()))
            .collect()
    }

    fn rows(want: &[(&str, usize, &str)]) -> Vec<(String, usize, String)> {
        want.iter().map(|(t, d, k)| (t.to_string(), *d, k.to_string())).collect()
    }

    #[test]
    fn children_sit_under_their_parent_with_a_tally() {
        let list = [
            session(2, Some(1), "waiting"),
            session(3, None, "idle"),
            session(4, Some(1), "running"),
            session(1, None, "idle"),
            session(5, Some(1), "failed"),
            session(6, Some(4), "stopped"),
        ];
        assert_eq!(
            shape(&list, None, &[]),
            rows(&[
                ("1", 0, "1 running, 1 waiting, 2 done"),
                ("2", 1, ""),
                ("4", 1, "1 done"),
                ("6", 2, ""),
                ("5", 1, ""),
                ("3", 0, ""),
            ])
        );
        assert_eq!(
            shape(&list, None, &[1]),
            rows(&[("1", 0, "1 running, 1 waiting, 2 done"), ("3", 0, "")])
        );
    }

    #[test]
    fn the_supervisors_children_and_orphans_stay_at_the_top() {
        let list = [session(2, Some(1), "idle"), session(3, Some(9), "idle"), session(1, None, "idle")];
        assert_eq!(shape(&list, Some(1), &[]), rows(&[("2", 0, ""), ("3", 0, ""), ("1", 0, "")]));
    }

    #[test]
    fn a_family_sits_where_its_first_member_would() {
        let list = [session(2, Some(1), "waiting"), session(3, None, "idle"), session(1, None, "idle")];
        assert_eq!(shape(&list, None, &[]), rows(&[("1", 0, "1 waiting"), ("2", 1, ""), ("3", 0, "")]));
    }

    #[test]
    fn a_parent_loop_loses_no_session() {
        let list = [session(1, Some(2), "idle"), session(2, Some(1), "idle"), session(3, Some(3), "idle")];
        let got = shape(&list, None, &[]);
        let mut titles: Vec<&str> = got.iter().map(|r| r.0.as_str()).collect();
        titles.sort();
        assert_eq!(titles, ["1", "2", "3"]);
    }
}
