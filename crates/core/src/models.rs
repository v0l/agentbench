use serde::{Deserialize, Serialize};

use crate::{ModelLevel, ModelLevels};

pub const API_MODELS: u32 = 46;

pub const TOP_MODEL_SETTING: &str = "top_model";

pub const PROJECT_TOP_MODEL: &str = "model_top";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    #[serde(default)]
    pub input: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelQuota {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub window: String,
    #[serde(default)]
    pub used_pct: f64,
    #[serde(default)]
    pub resets_at: i64,
    #[serde(default)]
    pub next_available_at: Option<i64>,
    #[serde(default)]
    pub exhausted_until: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelRow {
    pub level: String,
    pub model: String,
    #[serde(default)]
    pub set_here: bool,
    #[serde(default)]
    pub agent_default: bool,
    #[serde(default)]
    pub price: Option<ModelPrice>,
    #[serde(default)]
    pub quota: Vec<ModelQuota>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_until: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelTable {
    #[serde(default)]
    pub rows: Vec<ModelRow>,
    #[serde(default)]
    pub top_model: String,
    #[serde(default)]
    pub top_level: Option<String>,
}

impl ModelTable {
    pub fn row(&self, level: &str) -> Option<&ModelRow> {
        self.rows.iter().find(|r| r.level == level)
    }

    pub fn top(&self, level: &str) -> Option<&str> {
        Some(self.row(level)?.model.as_str()).filter(|m| !m.is_empty())
    }
}

pub fn price_of(input: f64, output: f64, cache_read: f64, cache_write: f64) -> ModelPrice {
    ModelPrice { input: Some(input), output: Some(output), cache_read: Some(cache_read), cache_write: Some(cache_write) }
}

pub fn level_word(text: &str) -> Option<&'static str> {
    match ModelLevel::parse(text)? {
        ModelLevel::Low => Some("low"),
        ModelLevel::Med => Some("medium"),
        ModelLevel::High => Some("high"),
        ModelLevel::Unknown => None,
    }
}

pub fn resolve_choice(table: &ModelLevels, agent_default: &str, choice: &str) -> ModelChoice {
    let asked = choice.trim();
    let word = level_word(asked).unwrap_or_default();
    let named = match word {
        "low" => &table.low,
        "medium" => &table.med,
        "high" => &table.high,
        _ => "",
    };
    if !named.trim().is_empty() {
        return ModelChoice { asked: asked.to_string(), model: named.trim().to_string(), set_here: true, level: word.into() };
    }
    if !word.is_empty() {
        return ModelChoice {
            asked: asked.to_string(),
            model: agent_default.to_string(),
            set_here: false,
            level: word.into(),
        };
    }
    if asked.is_empty() {
        return ModelChoice { asked: String::new(), model: agent_default.to_string(), set_here: false, level: String::new() };
    }
    ModelChoice { asked: asked.to_string(), model: asked.to_string(), set_here: true, level: String::new() }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub asked: String,
    pub model: String,
    pub set_here: bool,
    pub level: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> ModelLevels {
        ModelLevels { low: "code".into(), med: String::new(), high: "code-x-high".into() }
    }

    #[test]
    fn a_level_resolves_to_the_project_table_first_then_the_agent_default() {
        let t = table();
        assert_eq!(resolve_choice(&t, "code-med", "low").model, "code");
        assert_eq!(resolve_choice(&t, "code-med", "med").model, "code-med");
        assert_eq!(resolve_choice(&t, "code-med", "high").model, "code-x-high");
        assert_eq!(resolve_choice(&t, "code-med", "medium").model, "code-med");
        assert_eq!(resolve_choice(&t, "code-med", "huge").model, "huge");
        assert_eq!(resolve_choice(&t, "code-med", "").model, "code-med");
        assert!(resolve_choice(&t, "code-med", "high").set_here);
        assert!(!resolve_choice(&t, "code-med", "med").set_here);
    }

    #[test]
    fn an_empty_level_table_falls_back_to_the_agent_default_for_every_level() {
        let t = ModelLevels::default();
        for level in ["low", "med", "medium", "high"] {
            assert_eq!(resolve_choice(&t, "code", level).model, "code");
        }
    }
}