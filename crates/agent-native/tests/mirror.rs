#![cfg(unix)]

use agent_core::mirror;
use agent_native::remote::{Node, RemoteHost, loopback};
use agent_native::{CancellationToken, Chunk, Place, ToolHost};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Duration;

fn session() -> agentbench_core::SessionId {
    "00000000-0000-4000-8000-0000000000bb".parse().unwrap()
}

fn place(root: &Path) -> Place {
    Place { session: session(), root: root.to_path_buf(), env: Vec::new() }
}

fn unlock(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
    if let Ok(read) = fs::read_dir(path) {
        for e in read.flatten() {
            if e.path().is_dir() {
                unlock(&e.path());
            }
        }
    }
}

#[tokio::test]
async fn a_node_mirrors_skills_and_bin_read_only_and_uses_them() {
    let primary = tempfile::tempdir().unwrap();
    let skills = primary.path().join("skills");
    let bin = primary.path().join("bin");
    fs::create_dir_all(skills.join("demo")).unwrap();
    fs::create_dir_all(skills.join("demo/secrets")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::write(skills.join("demo/SKILL.md"), "---\nname: demo\ndescription: a demo\n---\nversion one\n").unwrap();
    fs::write(skills.join("demo/secrets/key"), "hunter2").unwrap();
    fs::write(bin.join("gpu-run"), "#!/bin/sh\necho mirrored gpu-run\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(bin.join("gpu-run"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    let home = tempfile::tempdir().unwrap();
    let agents = home.path().join("agents");
    let (here, far) = loopback();
    tokio::spawn(Node::mirrored(agents.clone()).serve(far));
    let remote = RemoteHost::new("loopback", here);

    let s = mirror::pack(&skills);
    let b = mirror::pack(&bin);
    remote.sync("skills", &s.version, s.bytes.clone()).await.unwrap();
    remote.sync("bin", &b.version, b.bytes.clone()).await.unwrap();

    let held = Node::held(&agents);
    assert_eq!(held.get("skills"), Some(&s.version));
    assert_eq!(held.get("bin"), Some(&b.version));
    assert!(!agents.join("skills/demo/secrets").exists());
    assert!(fs::write(agents.join("skills/demo/SKILL.md"), "mine").is_err());
    assert!(fs::write(agents.join("bin/gpu-run"), "mine").is_err());

    let work = tempfile::tempdir().unwrap();
    let loaded = remote.file(&place(work.path()), "load_skill", &json!({"name": "demo"})).await.unwrap();
    assert!(loaded.text.contains("version one"), "{}", loaded.text);

    let out = remote
        .bash(&place(work.path()), "gpu-run; command -v gpu-run", Duration::from_secs(20), Default::default(), agent_core::shell::Shell::Posix, &|_c: Chunk| {}, &CancellationToken::new())
        .await
        .unwrap();
    assert!(out.contains("mirrored gpu-run"), "{out}");
    assert!(out.contains(&agents.join("bin").to_string_lossy().to_string()), "{out}");

    fs::write(skills.join("demo/SKILL.md"), "---\nname: demo\ndescription: a demo\n---\nversion two\n").unwrap();
    let s2 = mirror::pack(&skills);
    assert_ne!(s.version, s2.version);
    remote.sync("skills", &s2.version, s2.bytes).await.unwrap();
    let loaded = remote.file(&place(work.path()), "load_skill", &json!({"name": "demo"})).await.unwrap();
    assert!(loaded.text.contains("version two"), "{}", loaded.text);
    assert_eq!(Node::held(&agents).get("skills"), Some(&s2.version));

    let bad = remote.sync("skills", "deadbeef", b"junk".to_vec()).await.unwrap_err();
    assert!(bad.contains("hash"), "{bad}");
    let other = remote.sync("secrets", &s.version, s.bytes).await.unwrap_err();
    assert!(other.contains("not a mirrored kind"), "{other}");
    unlock(home.path());
}
