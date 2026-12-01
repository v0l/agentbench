use crate::store::Store;
use agent_core::shell::Shell;
use agentbench_core::ShellSettings;

pub const SETTING: &str = "shell";

pub fn settings(store: &Store) -> ShellSettings {
    let chosen = store.setting(SETTING).ok().flatten().unwrap_or_default();
    ShellSettings {
        shell: chosen,
        choices: Shell::NAMES.iter().map(|s| s.to_string()).collect(),
        windows: cfg!(windows),
    }
}

pub fn apply(store: &Store) {
    let chosen = store.setting(SETTING).ok().flatten().and_then(|n| Shell::parse(&n));
    Shell::set_choice(chosen.filter(|s| *s != Shell::Posix || !cfg!(windows)));
}

pub fn save(store: &Store, s: &ShellSettings) -> Result<ShellSettings, String> {
    let name = s.shell.trim();
    if !name.is_empty() && Shell::parse(name).is_none() {
        return Err(format!("unknown shell {name:?}; use one of {}", Shell::NAMES.join(", ")));
    }
    store.set_setting(SETTING, name).map_err(|e| e.0)?;
    apply(store);
    Ok(settings(store))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_is_kept_applied_and_a_bad_name_refused() {
        let store = Store::memory().unwrap();
        assert_eq!(settings(&store).shell, "");
        assert!(save(&store, &ShellSettings { shell: "fish".into(), ..Default::default() }).is_err());
        let saved = save(&store, &ShellSettings { shell: "cmd".into(), ..Default::default() }).unwrap();
        assert_eq!(saved.shell, "cmd");
        assert_eq!(Shell::current(), Shell::Cmd);
        save(&store, &ShellSettings::default()).unwrap();
        assert_eq!(Shell::current(), Shell::platform_default());
    }
}
