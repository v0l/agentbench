use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub name: String,
    pub members: Vec<String>,
}

fn class_dir(root: &Path, name: &str) -> PathBuf {
    root.join("sys/class/block").join(name)
}

fn whole_disks(root: &Path, dir: &Path, depth: u32) -> Vec<String> {
    let Ok(real) = std::fs::canonicalize(dir) else { return vec![] };
    if real.join("partition").exists() {
        return real.parent().and_then(|p| p.file_name()).map(|n| vec![n.to_string_lossy().to_string()]).unwrap_or_default();
    }
    let slaves: Vec<String> = std::fs::read_dir(real.join("slaves"))
        .map(|d| d.filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().to_string())).collect())
        .unwrap_or_default();
    if !slaves.is_empty() && depth < 4 {
        let mut out: Vec<String> = slaves.iter().flat_map(|s| whole_disks(root, &class_dir(root, s), depth + 1)).collect();
        out.sort();
        out.dedup();
        return out;
    }
    real.file_name().map(|n| vec![n.to_string_lossy().to_string()]).unwrap_or_default()
}

pub fn disks_named(root: &Path, name: &str) -> Vec<String> {
    whole_disks(root, &class_dir(root, name), 0)
}

fn block_dir(root: &Path, dev: (u32, u32), source: &str) -> Option<PathBuf> {
    let by_number = root.join(format!("sys/dev/block/{}:{}", dev.0, dev.1));
    if by_number.exists() {
        return Some(by_number);
    }
    let name = source.strip_prefix("/dev/")?;
    let by_name = class_dir(root, name.rsplit('/').next().unwrap_or(name));
    by_name.exists().then_some(by_name)
}

pub fn unit_of(root: &Path, dev: (u32, u32), source: &str, fstype: &str, pool_members: &dyn Fn(&str) -> Vec<String>) -> Option<Unit> {
    if fstype == "zfs" {
        let pool = source.split('/').next().filter(|p| !p.is_empty())?;
        let mut members: Vec<String> = pool_members(pool).iter().flat_map(|m| disks_named(root, m)).collect();
        members.sort();
        members.dedup();
        return (!members.is_empty()).then(|| Unit { name: pool.to_string(), members });
    }
    let members = whole_disks(root, &block_dir(root, dev, source)?, 0);
    (!members.is_empty()).then(|| Unit { name: members.join("+"), members })
}

pub fn pool_members_from_status(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let first = l.split_whitespace().next()?;
            let name = first.strip_prefix("/dev/").unwrap_or(first);
            let name = name.rsplit('/').next().unwrap_or(name);
            let disk = ["sd", "vd", "nvme", "xvd", "hd"].iter().any(|p| name.starts_with(p));
            disk.then(|| name.to_string())
        })
        .collect()
}

pub fn zpool_members(pool: &str) -> Vec<String> {
    std::process::Command::new("zpool")
        .args(["status", "-L", pool])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| pool_members_from_status(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

pub fn is_disk_mount(source: &str, fstype: &str) -> bool {
    fstype == "zfs" || source.starts_with("/dev/")
}
