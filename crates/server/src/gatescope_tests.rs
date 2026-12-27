use super::*;

fn member(name: &str, dir: &str, deps: &[&str]) -> Member {
    Member { name: name.into(), dir: dir.into(), deps: deps.iter().map(|d| d.to_string()).collect(), lib: true, default: true, headers: Vec::new() }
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
    let scope = Scope { crates, base: "abc".into(), changed: 1, ..Default::default() };
    assert_eq!(scope.describe(), "app (depends on server), server (changed crates/server/src/lib.rs)");
    assert_eq!(scope.command("cargo nextest run --workspace"), "cargo nextest run -p app -p server");
}

#[test]
fn the_merge_gate_tests_only_the_crates_in_scope() {
    let gate = "cargo nextest run --workspace && cargo test --doc --workspace && cargo clippy --locked --workspace --all-targets -- -D warnings";
    let clippy = "cargo clippy --locked --workspace --all-targets -- -D warnings";
    let scope = |files: &[&str]| {
        let changed: Vec<String> = files.iter().map(|f| f.to_string()).collect();
        Scope { crates: plan(&workspace(), &changed), changed: changed.len(), ..Default::default() }
    };
    assert_eq!(
        scope(&["crates/server/src/lib.rs"]).gate(gate),
        format!("cargo nextest run -p app -p server --no-tests=pass && cargo test -p app -p server --doc && {clippy}")
    );
    assert_eq!(scope(&["README.md"]).gate(gate), format!("true && true && {clippy}"));
    assert_eq!(scope(&["crates/voice/a.rs"]).gate("cargo test && ./check.sh"), "cargo test -p voice && ./check.sh");
    for kept in ["cargo test -p core", "cargo test --workspace --exclude app", "cargo test --workspace one_test", "make test"] {
        assert_eq!(scope(&["crates/voice/a.rs"]).gate(kept), kept);
    }
}

#[test]
fn only_whole_crate_test_runs_cover_a_crate() {
    let scope = Scope { crates: plan(&workspace(), &["crates/server/a.rs".to_string()]), changed: 1, ..Default::default() };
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
fn a_dependent_is_left_out_only_when_ci_never_tests_it() {
    let table: [(&str, &[&str]); 9] = [
        ("cargo test -p core", &["app", "server"]),
        ("cargo test -p core -p server --test one", &["app"]),
        ("bash -c 'cargo nextest run -p core -p app some_filter'", &["server"]),
        ("cargo test -p core\ncargo test -p app --no-run", &["app", "server"]),
        ("cargo test --workspace --exclude app", &["app"]),
        ("cargo test", &[]),
        ("cargo test -p ${{ matrix.crate }}", &[]),
        ("./scripts/run-e2e.sh", &[]),
        ("cargo build --workspace", &[]),
    ];
    for (ci, left_out) in table {
        let mut scope = Scope { crates: plan(&workspace(), &["crates/core/a.rs".to_string()]), ..Default::default() };
        scope.leave_out_untested(&[ci.to_string()]);
        assert_eq!(scope.left_out, left_out, "{ci}");
        assert!(scope.crates.iter().any(|c| c.name == "core"), "{ci}");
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
