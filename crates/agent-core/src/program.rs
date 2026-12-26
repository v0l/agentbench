use std::path::PathBuf;

pub fn clean_exe(text: &str) -> &str {
    text.strip_suffix(" (deleted)").unwrap_or(text)
}

pub fn running() -> PathBuf {
    let argv0 = std::env::args_os().next().map(PathBuf::from);
    if let Some(p) = argv0.filter(|p| p.is_absolute() && p.is_file()) {
        return p;
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "agentbench-server".into());
    let text = exe.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(t) => PathBuf::from(t),
        None => exe,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deleted_suffix_is_removed_from_the_running_binary_path() {
        assert_eq!(clean_exe("/home/agentbench/.cargo/bin/agentbench-server (deleted)"), "/home/agentbench/.cargo/bin/agentbench-server");
        assert_eq!(clean_exe("/home/agentbench/.cargo/bin/agentbench-server"), "/home/agentbench/.cargo/bin/agentbench-server");
        assert_eq!(clean_exe("agentbench-server"), "agentbench-server");
    }

    #[test]
    fn the_running_binary_path_is_not_deleted() {
        let me = running();
        let text = me.to_string_lossy();
        assert!(!text.ends_with(" (deleted)"), "{text}");
    }
}
