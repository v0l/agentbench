use agentbench_core::{Id, ModelLevel, ModelPrice, ModelQuota, ModelRow, ModelTable};
use crate::{runner::Runner, store::Store};

pub fn top_model(store: &Store, project: Id) -> String {
    let own = store.project(project).map(|p| p.top_model.trim().to_string()).unwrap_or_default();
    if !own.is_empty() {
        return own;
    }
    store
        .setting(agentbench_core::TOP_MODEL_SETTING)
        .ok()
        .flatten()
        .map(|m| m.trim().to_string())
        .unwrap_or_default()
}

pub fn price_of(runner: &Runner, model: &str) -> Option<ModelPrice> {
    let price = runner.prices.of(model)?;
    Some(agentbench_core::price_of(price.input, price.output, price.cache_read, price.cache_write))
}

pub fn quota_of(runner: &Runner, model: &str, now: i64) -> Vec<ModelQuota> {
    runner
        .quotas
        .all()
        .into_iter()
        .filter(|q| q.applies_to(model))
        .map(|q| {
            let until = q.exhausted_until(now);
            ModelQuota {
                host: q.host,
                window: q.window,
                used_pct: q.used_pct,
                resets_at: q.resets_at,
                next_available_at: q.next_available_at,
                exhausted_until: until,
            }
        })
        .collect()
}

pub fn blocked_until(runner: &Runner, model: &str, now: i64) -> Option<i64> {
    runner.quotas.exhausted_until(model, now)
}

pub fn cost_note(top: &str, model: &str) -> String {
    if top.is_empty() || model.is_empty() || model != top {
        return String::new();
    }
    format!("note: {model} is the most expensive model here; the project's top model, so nothing starts or moves onto it without an explicit yes")
}

fn models_of(runner: &Runner, agent: &str, project: Id, asked: &str) -> Vec<String> {
    let Some(word) = agentbench_core::level_word(asked) else { return vec![asked.trim().to_string()] };
    let own = crate::providers::subscription_kind(agent).is_none().then(|| {
        runner.base.lock().unwrap_or_else(|e| e.into_inner()).model.as_ref()?.level(word).map(|m| m.model)
    });
    runner.concrete(agent, project, word).into_iter().chain(own.flatten()).filter(|m| !m.is_empty()).collect()
}

pub fn rule_bar(runner: &Runner, agent: &str, project: Id, asked: &str) -> Option<crate::guards::Hit> {
    let models = |name: &str| models_of(runner, agent, project, name);
    let floor = models("low");
    let wanted = models(asked);
    let level = agentbench_core::level_word(asked);
    [("low", &["low"][..]), ("medium", &["medium", "med"]), ("high", &["high"])]
        .into_iter()
        .filter(|(word, _)| level == Some(*word) || models(word).iter().any(|m| wanted.contains(m) && !floor.contains(m)))
        .flat_map(|(_, spellings)| spellings.iter())
        .find_map(|name| crate::guards::hit(runner.store(), "switch_model", &serde_json::json!({ "level": name })))
}

pub fn top_bar(runner: &Runner, agent: &str, project: Id, asked: &str) -> Option<crate::guards::Hit> {
    let top = top_model(runner.store(), project);
    let model = models_of(runner, agent, project, asked).into_iter().find(|m| !cost_note(&top, m).is_empty())?;
    Some(crate::guards::Hit { id: "top-model".into(), ask: false, message: format!("{model} is the most expensive model here") })
}

pub fn barred(runner: &Runner, agent: &str, project: Id, asked: &str) -> Option<crate::guards::Hit> {
    rule_bar(runner, agent, project, asked).or_else(|| top_bar(runner, agent, project, asked))
}

pub fn table(runner: &Runner, agent: &str, project: Id) -> ModelTable {
    let now = crate::store::now();
    let default = runner.agent_default(agent);
    let rows: Vec<ModelRow> = ModelLevel::ALL
        .into_iter()
        .filter(|l| *l != ModelLevel::Unknown)
        .map(|level| {
            let word = match level {
                ModelLevel::Low => "low",
                ModelLevel::Med => "medium",
                _ => "high",
            };
            let set_here = runner.levels_set(project).contains(&level.as_str().to_string());
            let model = runner
                .concrete(agent, project, word)
                .filter(|m| !m.is_empty())
                .or_else(|| {
                    let named = runner.table_name(project, level).trim().to_string();
                    (!named.is_empty()).then_some(named)
                })
                .or_else(|| {
                    let base = runner.base.lock().unwrap_or_else(|e| e.into_inner());
                    base.model.as_ref().and_then(|m| m.level(word)).map(|m| m.model).filter(|m| !m.is_empty())
                })
                .unwrap_or_default();
            let agent_default = model.is_empty() || (level != ModelLevel::Low && model == default);
            let shown = if agent_default { default.clone() } else { model };
            ModelRow {
                level: level.as_str().to_string(),
                model: shown.clone(),
                set_here: set_here && !agent_default,
                agent_default,
                price: price_of(runner, &shown),
                quota: quota_of(runner, &shown, now),
                blocked_until: blocked_until(runner, &shown, now),
            }
        })
        .collect();
    let top = top_model(runner.store(), project);
    let top_level = if top.is_empty() {
        None
    } else {
        rows.iter().find(|r| r.model == top).map(|r| r.level.clone())
    };
    ModelTable { rows, top_model: top, top_level }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner_with(table: agentbench_core::ModelLevels, top: &str) -> (Runner, Id) {
        let store = Store::memory().unwrap();
        let (p, _) = crate::store::testing::project(&store, "/models");
        store
            .update_project(p.id, &agentbench_core::ProjectPatch { model_levels: Some(table), ..Default::default() })
            .unwrap();
        if !top.is_empty() {
            store.set_setting(agentbench_core::TOP_MODEL_SETTING, top).unwrap();
        }
        let runner = Runner::new(store, vec![]);
        *runner.base.lock().unwrap_or_else(|e| e.into_inner()) = crate::runner::Base {
            model: Some(agent_native::native::Model {
                model: "code".into(),
                medium: agent_native::native::Level { model: "code-high".into(), ..Default::default() },
                ..Default::default()
            }),
            ..Default::default()
        };
        (runner, p.id)
    }

    #[test]
    fn the_level_table_names_the_model_each_level_runs_on() {
        let (runner, project) = runner_with(
            agentbench_core::ModelLevels { low: "code".into(), med: String::new(), high: "code-x-high".into() },
            "code-x-high",
        );
        runner.quotas.set_base(&runner.base.lock().unwrap().model.clone().unwrap());
        let table = table(&runner, "native", project);
        assert_eq!(table.row("low").map(|r| r.model.as_str()), Some("code"));
        assert_eq!(table.row("med").map(|r| r.model.as_str()), Some("code-high"));
        assert_eq!(table.row("high").map(|r| r.model.as_str()), Some("code-x-high"));
        assert_eq!(table.row("high").map(|r| r.set_here), Some(true));
        assert!(!table.row("med").unwrap().set_here);
        assert_eq!(table.top_model, "code-x-high");
        assert_eq!(table.top_level.as_deref(), Some("high"));
    }

    #[test]
    fn the_cost_cap_names_the_project_over_the_global_one() {
        let (runner, project) = runner_with(agentbench_core::ModelLevels::default(), "code-x-high");
        assert_eq!(top_model(runner.store(), project), "code-x-high");
        runner
            .store()
            .update_project(project, &agentbench_core::ProjectPatch { top_model: Some(Some("code-high".into())), ..Default::default() })
            .unwrap();
        assert_eq!(top_model(runner.store(), project), "code-high");
    }
}