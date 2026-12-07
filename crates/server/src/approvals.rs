use crate::runner::Runner;
use crate::store::Store;
use agentbench_core::approval::risk_of;
use agentbench_core::{
    Approval, ApprovalChoice, ApprovalKind, Automation, ChoiceKind, Fact, FactList, Project, Risk,
    Risky, SessionId,
};
use serde_json::Value;

const LIST_MAX: usize = 60;

fn clip(text: &str, max: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    format!("{}...", t.chars().take(max).collect::<String>())
}

pub fn level_name(level: Automation) -> String {
    level.label().to_string()
}

pub fn reason_of(args: &Value) -> String {
    args.get("reason").and_then(Value::as_str).map(|r| clip(r, 300)).unwrap_or_default()
}

pub fn kind_of(tool: &str) -> ApprovalKind {
    if let Some(action) = tool.strip_prefix("risky_action:").and_then(Risky::parse) {
        return ApprovalKind::RiskyAction { action };
    }
    match tool {
        "restart_server" => ApprovalKind::RestartServer,
        "merge_branch" => ApprovalKind::MergeBranch,
        "start_session" => ApprovalKind::StartInOtherProject,
        "set_automation" => ApprovalKind::SetAutomation,
        _ => ApprovalKind::Other,
    }
}

fn risk_for(kind: &ApprovalKind) -> Risk {
    match kind {
        ApprovalKind::RestartServer => Risk::Severe,
        ApprovalKind::RiskyAction { action } => risk_of(*action),
        ApprovalKind::MergeBranch | ApprovalKind::SetAutomation => Risk::High,
        _ => Risk::Normal,
    }
}

fn choices_for(kind: &ApprovalKind, tool: &str, project: Option<&Project>) -> Vec<ApprovalChoice> {
    let mut out = Approval { choices: Approval::standard_choices(), ..Default::default() };
    if let (Some(p), Some(needs)) = (project, agent_native::gate::required(tool))
        && !matches!(kind, ApprovalKind::RiskyAction { .. } | ApprovalKind::RestartServer)
    {
        out = out.with_session(&format!("Raise {} to {}", p.name, needs.label()), "raise");
    }
    out.choices
}

fn merge_facts(store: &Store, args: &Value) -> (Vec<Fact>, FactList) {
    let mut facts = Vec::new();
    let mut list = FactList { label: "Files changed".into(), items: Vec::new() };
    let Some(session) =
        args.get("id").and_then(Value::as_str).and_then(|s| s.parse::<SessionId>().ok())
    else {
        return (facts, list);
    };
    let Ok(session) = store.session(session) else { return (facts, list) };
    if let Ok(tree) = store.worktree(session.worktree_id) {
        facts.push(Fact::new("Branch", tree.label()));
    }
    let head = crate::autopilot::head_of(store, &session);
    facts.push(Fact::new(
        "Head commit",
        head.as_deref()
            .map(|h| h.chars().take(9).collect::<String>())
            .unwrap_or_else(|| "unknown".into()),
    ));
    let stat = crate::autopilot::diff_summary(store, &session);
    let mut lines: Vec<&str> = stat.lines().filter(|l| !l.trim().is_empty()).collect();
    if let Some(total) = lines.pop().filter(|l| l.contains("changed")) {
        facts.push(Fact::new("Changes", total.trim()));
    } else if !stat.trim().is_empty() {
        lines.push(stat.lines().last().unwrap_or_default());
    }
    list.items = lines.iter().take(LIST_MAX).map(|l| l.trim().to_string()).collect();
    let verdict = match crate::autopilot::current_verdict(store, &session) {
        Some(v) => format!("{} by {}", v.verdict, v.judge),
        None => "none for the current head".into(),
    };
    facts.push(Fact::new("Verdict allowing it", verdict));
    (facts, list)
}

fn start_facts(store: &Store, args: &Value) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(p) = args
        .get("project")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .and_then(|i| store.project(i).ok())
    {
        facts.push(Fact::new("Project", p.name));
        facts.push(Fact::new("Path", p.path));
    }
    facts.push(Fact::new(
        "Agent",
        args.get("agent").and_then(Value::as_str).unwrap_or("its own agent"),
    ));
    facts
}

pub fn gated(
    store: &Store,
    tool: &str,
    what: &str,
    project: Option<&Project>,
    needs: &str,
    level: Automation,
    args: &Value,
) -> Approval {
    let kind = kind_of(tool);
    let mut facts = vec![Fact::new(
        "Project",
        project.map_or("the global default".to_string(), |p| p.name.clone()),
    )];
    facts.push(Fact::new("Level now", level_name(level)));
    facts.push(Fact::new("Needs", needs));
    let mut list = FactList::default();
    match &kind {
        ApprovalKind::MergeBranch => {
            let (more, files) = merge_facts(store, args);
            facts.extend(more);
            list = files;
        }
        ApprovalKind::StartInOtherProject => facts.extend(start_facts(store, args)),
        _ => {}
    }
    Approval {
        title: what.to_string(),
        reason: reason_of(args),
        risk: risk_for(&kind),
        choices: choices_for(&kind, tool, project),
        kind,
        project: project.map(|p| p.id),
        facts,
        list,
    }
}

pub fn risky(project: &Project, action: Risky, level: Automation, args: &Value) -> Approval {
    let kind = ApprovalKind::RiskyAction { action };
    let command = match (action, project.deploy.as_deref().map(str::trim).filter(|d| !d.is_empty()))
    {
        (Risky::Deploy, Some(c)) => c.to_string(),
        (Risky::Deploy, None) => "none set in the project settings".to_string(),
        _ => "none, the agent does the work itself".to_string(),
    };
    let mut facts = vec![
        Fact::new("Project", project.name.clone()),
        Fact::new("Action", action.label()),
        Fact::new("Project level", level_name(level)),
        Fact::new("Switched on", if project.risky.contains(&action) { "yes" } else { "no" }),
        Fact::new("Command", command),
    ];
    if action == Risky::Deploy {
        facts.push(Fact::new("Runs in", project.path.clone()));
    }
    Approval {
        title: format!("Allow {} in {}", action.label(), project.name),
        reason: reason_of(args),
        risk: risk_for(&kind),
        choices: Approval::standard_choices(),
        project: Some(project.id),
        facts,
        list: FactList::default(),
        kind,
    }
}

pub fn installed_version() -> Option<String> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        let out =
            std::process::Command::new(crate::restart::program()).arg("--version").output().ok()?;
        let said = String::from_utf8(out.stdout).ok()?;
        let said = said.trim();
        let version = said.split_once(' ').map_or(said, |(_, v)| v).trim();
        (!version.is_empty()).then(|| version.to_string())
    }
}

pub fn restart(
    store: &Store,
    runner: Option<&Runner>,
    me: SessionId,
    args: &Value,
    drain: u64,
    after: Option<String>,
) -> Approval {
    let now = crate::cli::version_text().to_string();
    let mut facts = vec![Fact::new("Drain limit", format!("{drain} s"))];
    facts.push(Fact::new("Version now", now.clone()));
    match after {
        Some(v) if v != now => facts.push(Fact::new("Version after", v)),
        Some(_) => facts.push(Fact::new("Version after", "same as now, no new binary installed")),
        None => {}
    }
    let items: Vec<String> = runner
        .map(|r| r.running_turns())
        .unwrap_or_default()
        .into_iter()
        .filter(|id| *id != me)
        .filter_map(|id| store.session(id).ok())
        .map(|s| {
            let project = store.project(s.project_id).map(|p| p.name).unwrap_or_default();
            format!("{} ({project})", s.title)
        })
        .collect();
    facts.insert(0, Fact::new("Turns parked", items.len().to_string()));
    Approval {
        kind: ApprovalKind::RestartServer,
        project: None,
        title: "Restart the agentbench server".into(),
        reason: reason_of(args),
        facts,
        list: FactList {
            label: "Running turns".into(),
            items: items.into_iter().take(LIST_MAX).collect(),
        },
        risk: Risk::Severe,
        choices: Approval::standard_choices(),
    }
}

pub fn start_in_other(store: &Store, args: &Value, from: &str, found: &Value) -> Approval {
    let name = found["name"].as_str().unwrap_or("that project").to_string();
    let mut facts = vec![
        Fact::new("Asked from", from),
        Fact::new("Project", name.clone()),
        Fact::new("Path", found["path"].as_str().unwrap_or_default()),
    ];
    facts.extend(start_facts(store, args).into_iter().filter(|f| f.label == "Agent"));
    facts.push(Fact::new("Access", "the same as the session that asked"));
    let what = args
        .get("prompt")
        .and_then(Value::as_str)
        .map(|p| clip(p, 300))
        .or_else(|| args.get("issue").map(|i| format!("work on issue #{i}")))
        .unwrap_or_default();
    let mut choices = Approval { choices: Approval::standard_choices(), ..Default::default() };
    choices = choices.with_session(&format!("Always allow in {name}"), "project");
    choices = choices.with_session("Always allow, any project", "all");
    Approval {
        kind: ApprovalKind::StartInOtherProject,
        project: found["id"].as_i64(),
        title: format!("Start a session in {name}"),
        reason: what,
        facts,
        list: FactList::default(),
        risk: Risk::Normal,
        choices: choices.choices,
    }
}

pub fn allowed(choice: &ApprovalChoice) -> bool {
    choice.kind.allows()
}

pub fn is_free_text(kind: ChoiceKind) -> bool {
    kind.takes_reason()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_key_maps_to_its_kind() {
        assert_eq!(
            kind_of("risky_action:publish"),
            ApprovalKind::RiskyAction { action: Risky::Publish }
        );
        assert_eq!(kind_of("restart_server"), ApprovalKind::RestartServer);
        assert_eq!(kind_of("file_issue"), ApprovalKind::Other);
    }
}
