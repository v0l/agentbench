use super::*;

fn member(name: &str, dir: &str, deps: &[&str]) -> Member {
    Member { name: name.into(), dir: dir.into(), deps: deps.iter().map(|d| d.to_string()).collect() }
}

fn workspace() -> Vec<Member> {
    vec![member("core", "crates/core", &[]), member("server", "crates/server", &["core"]), member("app", "crates/app", &["server"]), member("voice", "crates/voice", &[])]
}

fn names(files: &[&str]) -> Vec<String> {
    plan(&workspace(), &files.iter().map(|f| f.to_string()).collect::<Vec<_>>()).into_iter().map(|c| c.name).collect()
}

#[test]
fn a_change_needs_its_crate_and_the_crates_that_depend_on_it() {
    let table: [(&[&str], &[&str]); 7] = [
        (&["crates/app/src/lib.rs"], &["app"]),
        (&["crates/server/src/lib.rs"], &["app", "server"]),
        (&["crates/core/src/lib.rs"], &["app", "core", "server"]),
        (&["crates/voice/Cargo.toml"], &["voice"]),
        (&["README.md"], &[]),
        (&["Cargo.lock"], &["app", "core", "server", "voice"]),
        (&["scripts/install-check.sh"], &["app", "core", "server", "voice"]),
    ];
    for (files, expected) in table {
        assert_eq!(names(files), expected, "{files:?}");
    }
}

#[test]
fn the_scope_says_which_crates_and_why() {
    let crates = plan(&workspace(), &["crates/server/src/lib.rs".to_string()]);
    let scope = Scope { crates, base: "abc".into(), changed: 1 };
    assert_eq!(scope.describe(), "app (depends on server), server (changed crates/server/src/lib.rs)");
    assert_eq!(scope.command("cargo nextest run --workspace"), "cargo nextest run -p app -p server");
}

#[test]
fn only_whole_crate_test_runs_cover_a_crate() {
    let scope = Scope { crates: plan(&workspace(), &["crates/server/a.rs".to_string()]), base: String::new(), changed: 1 };
    let table = [
        ("cargo test", true),
        ("cargo nextest run --workspace", true),
        ("env -u X cargo test -p app -p server 2>&1 | tail -5", true),
        ("cargo test -p server && cargo test --package=app", true),
        ("bash -c 'cargo test -p app -p server'", true),
        ("cargo test --workspace --exclude app", false),
        ("cargo test -p server", false),
        ("cargo test -p app -p server one_test", false),
        ("cargo test -p app -p server --lib", false),
        ("cargo clippy -p app -p server", false),
        ("cargo nextest list", false),
    ];
    for (command, covered) in table {
        assert_eq!(scope.uncovered(&commands::test_coverage(command)).is_empty(), covered, "{command}");
    }
}

#[test]
fn the_scope_comes_from_cargo_metadata_and_the_branch_diff() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |file: &str, text: &str| {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git").arg("-C").arg(root).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).status().unwrap();
        assert!(ok.success(), "{args:?}");
    };
    let package = |name: &str, deps: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{deps}");
    write("Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"low\", \"high\", \"other\"]\n");
    write("low/Cargo.toml", &package("low", ""));
    write("high/Cargo.toml", &package("high", "low = { path = \"../low\" }\n"));
    write("other/Cargo.toml", &package("other", ""));
    for name in ["low", "high", "other"] {
        write(&format!("{name}/src/lib.rs"), "");
    }
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "base"]);
    git(&["checkout", "-qb", "work"]);
    write("low/src/new.rs", "");
    let scope = of_tree(root, "main").unwrap();
    assert_eq!(scope.describe(), "high (depends on low), low (changed low/src/new.rs)");
}
