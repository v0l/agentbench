use agent_core::limits::Limits;
use agent_core::shell::Shell;
use agent_native::remote::{Node, RemoteHost, loopback};
use agent_native::{CancellationToken, Chunk, Place, ToolHost};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn session() -> agentbench_core::SessionId {
    "00000000-0000-4000-8000-0000000000bb".parse().unwrap()
}

fn place(root: &std::path::Path) -> Place {
    Place { session: session(), root: root.to_path_buf(), env: Vec::new() }
}

async fn until(mut f: impl FnMut() -> bool) -> bool {
    for _ in agent_core::testing::polls() {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_cut_off_by_a_dead_link_is_reattached_with_its_output() {
    let dir = tempfile::tempdir().unwrap();
    let node = Arc::new(Node::default());
    let (primary, far) = loopback();
    let first = tokio::spawn({
        let node = node.clone();
        async move { node.link(far).await }
    });
    let host = Arc::new(RemoteHost::new("loopback", primary));
    let seen = Arc::new(Mutex::new(String::new()));
    let call = tokio::spawn({
        let (host, seen, root) = (host.clone(), seen.clone(), dir.path().to_path_buf());
        async move {
            host.bash(
                &place(&root),
                "echo one; sleep 2; echo two",
                Duration::from_secs(30),
                Limits::default(),
                Shell::Posix,
                &move |c| {
                    if let Chunk::Out(s) = c {
                        seen.lock().unwrap().push_str(&s);
                    }
                },
                &CancellationToken::new(),
            )
            .await
        }
    });
    assert!(until(|| seen.lock().unwrap().contains("one")).await, "no first line");

    let (mine, theirs) = loopback();
    host.drop_link();
    first.await.unwrap();
    let lost = call.await.unwrap().unwrap_err();
    assert!(lost.contains("lost"), "{lost}");
    assert_eq!(host.unreattached().len(), 1);

    let second = tokio::spawn({
        let node = node.clone();
        async move { node.link(theirs).await }
    });
    host.attach(mine);
    assert!(until(|| host.unreattached().is_empty()).await, "the call was not reattached");
    let mut recovered = Vec::new();
    for _ in agent_core::testing::polls() {
        recovered.extend(host.take_recovered());
        if !recovered.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].ok, "{:?}", recovered[0]);
    assert!(recovered[0].text.contains("one\ntwo"), "{:?}", recovered[0].text);
    second.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn output_read_while_the_link_was_down_is_replayed_after_reattach() {
    let dir = tempfile::tempdir().unwrap();
    let node = Arc::new(Node::default());
    let (primary, far) = loopback();
    let first = tokio::spawn({
        let node = node.clone();
        async move { node.link(far).await }
    });
    let host = Arc::new(RemoteHost::new("loopback", primary));
    let at = place(dir.path());
    let handle = host.job_start(&at, "sleep 1; echo built", Limits::default(), Shell::Posix).await.unwrap();
    let read = tokio::spawn({
        let (host, at, handle) = (host.clone(), at.clone(), handle.clone());
        async move { host.job_output(&at, Some(&handle), Duration::from_secs(20), Some("exit"), &CancellationToken::new()).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (mine, theirs) = loopback();
    host.drop_link();
    first.await.unwrap();
    assert!(read.await.unwrap().unwrap_err().contains("lost"));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let second = tokio::spawn({
        let node = node.clone();
        async move { node.link(theirs).await }
    });
    host.attach(mine);
    let mut recovered = Vec::new();
    for _ in agent_core::testing::polls() {
        recovered.extend(host.take_recovered());
        if !recovered.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    assert!(recovered[0].text.contains("built"), "{:?}", recovered[0].text);
    second.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_for_a_root_the_node_does_not_hold_is_refused() {
    let node = Node::default();
    let (primary, far) = loopback();
    tokio::spawn(node.serve(far));
    let host = RemoteHost::new("loopback", primary);
    let at = place(std::path::Path::new("/no/such/root"));
    let r = host
        .bash(&at, "true", Duration::from_secs(5), Limits::default(), Shell::Posix, &|_c: Chunk| {}, &CancellationToken::new())
        .await;
    assert!(r.unwrap_err().contains("does not hold"), "refused");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_holds_for_the_restart_drain_default_until_the_primary_says_otherwise() {
    let node = Node::default();
    assert_eq!(node.hold(), Duration::from_secs(agentbench_core::RESTART_DRAIN_DEFAULT));
    node.set_hold(Duration::from_secs(5));
    assert_eq!(node.hold(), Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_kills_what_it_kept_when_nobody_comes_back_within_the_hold() {
    let dir = tempfile::tempdir().unwrap();
    let node = Arc::new(Node::default());
    node.set_hold(Duration::from_millis(300));
    let (primary, far) = loopback();
    let link = tokio::spawn({
        let node = node.clone();
        async move { node.link(far).await }
    });
    let host = RemoteHost::new("loopback", primary);
    let handle = host.job_start(&place(dir.path()), "sleep 600", Limits::default(), Shell::Posix).await.unwrap();
    assert!(handle.starts_with("job-"));
    assert_eq!(node.kept(), 1);
    host.drop_link();
    link.await.unwrap();
    assert!(until(|| node.kept() == 0).await, "the node still holds {}", node.kept());
}
