use serde::{Deserialize, Serialize};

pub const API_DISK: u32 = 36;

pub const OWNER_ISSUE: &str = "issue";
pub const OWNER_SHARED: &str = "shared";
pub const OWNER_HAND: &str = "hand named";
pub const OWNER_TRASH: &str = "trash";
pub const OWNER_MERGE: &str = "merge gate";
pub const OWNER_KEPT: &str = "cache";
pub const OWNER_LINK: &str = "symlink";

pub const KEEP: &str = "keep";
pub const DELETE: &str = "delete";
pub const TRIM: &str = "trim";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskDir {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub sized: bool,
    #[serde(default)]
    pub last_used: i64,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub issue: Option<i64>,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub live_reason: String,
    #[serde(default)]
    pub needs_user: bool,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub delete_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskRemoval {
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskReport {
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub free: u64,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub line: u64,
    #[serde(default)]
    pub reserve: u64,
    #[serde(default)]
    pub pressure: bool,
    #[serde(default)]
    pub auto: String,
    #[serde(default)]
    pub idle_days: u64,
    #[serde(default)]
    pub hand_hours: u64,
    #[serde(default)]
    pub issue_hours: u64,
    #[serde(default)]
    pub max_gb_per_project: u64,
    #[serde(default)]
    pub dirs: Vec<DiskDir>,
    #[serde(default)]
    pub needs_user: Vec<String>,
    #[serde(default)]
    pub removals: Vec<DiskRemoval>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskSweepRequest {
    #[serde(default = "yes")]
    pub dry_run: bool,
    #[serde(default)]
    pub pressure: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskSweep {
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub removed: Vec<DiskRemoval>,
    #[serde(default)]
    pub freed: u64,
    #[serde(default)]
    pub failed: Vec<String>,
}

pub fn gb_text(bytes: u64) -> String {
    let g = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if g >= 10.0 { format!("{g:.0} GB") } else { format!("{g:.1} GB") }
}

pub fn idle_text(ms: i64) -> String {
    let ms = ms.max(0);
    let hours = ms / 3_600_000;
    if hours >= 48 {
        format!("{} days", hours / 24)
    } else if hours >= 1 {
        format!("{hours} hours")
    } else {
        format!("{} minutes", ms / 60_000)
    }
}
