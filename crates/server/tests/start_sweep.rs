#![cfg(unix)]

use agentbench_server::store::Store;
use std::time::{Duration, SystemTime};

#[tokio::test]
async fn an_in_process_server_leaves_the_home_folder_alone() {
    let home = tempfile::tempdir().unwrap();
    unsafe {
        std::env::set_var("HOME", home.path());
        std::env::remove_var("XDG_DATA_HOME");
        std::env::remove_var("AGENTBENCH_HOME");
    }
    let orphan = home.path().join(".a/t/dead");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::File::open(&orphan).unwrap().set_modified(SystemTime::now() - Duration::from_secs(86_400)).unwrap();
    let store = Store::open(&home.path().join("test.db")).unwrap();
    let project = agentbench_server::projects::ensure_supervisor(&store, &home.path().join("supervisor")).unwrap();
    let tree = store.main_worktree(project.id).unwrap();
    store.add_session(tree.id, "echo", "hi", None, None).unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(agentbench_server::serve_agents(store, Vec::new(), None, listener, home.path().join("models"), std::future::pending()));
    tokio::net::TcpStream::connect(address).await.unwrap();
    for _ in 0..40 {
        assert!(orphan.is_dir(), "a test server swept the home folder");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    server.abort();
}
