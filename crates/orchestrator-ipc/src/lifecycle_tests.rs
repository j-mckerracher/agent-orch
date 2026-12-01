use crate::{Client, Server, ServerConfig};
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn wait_for_socket(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !dir.join("ipc/daemon.sock").exists() {
        assert!(Instant::now() < deadline, "daemon socket not created");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        dir.join("daemon.token").is_file(),
        "socket appeared before authentication token"
    );
}

fn wait_for_ready(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !dir.join("daemon.token").exists() || !dir.join("ipc/daemon.sock").exists() {
        assert!(Instant::now() < deadline, "daemon IPC resources not ready");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn an_external_stop_flag_set_while_serving_ends_serve() {
    let dir = TempDir::new().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let config = ServerConfig::new(dir.path().to_path_buf(), "test").with_stop_flag(stop.clone());
    let (done, served) = mpsc::channel();
    thread::spawn(move || done.send(Server::serve(config)).unwrap());
    wait_for_ready(dir.path());
    let mut client = Client::connect(dir.path()).unwrap();
    assert_eq!(client.health().unwrap().package_version, "test");

    stop.store(true, Ordering::SeqCst);

    let result = served
        .recv_timeout(Duration::from_secs(10))
        .expect("serve returned after the stop flag was set");
    assert!(result.is_ok());
}

#[test]
fn a_stop_flag_already_set_makes_serve_return_at_once() {
    let dir = TempDir::new().unwrap();
    let config = ServerConfig::new(dir.path().to_path_buf(), "test")
        .with_stop_flag(Arc::new(AtomicBool::new(true)));

    assert!(Server::serve(config).is_ok());
}

#[test]
fn stale_socket_is_reclaimed_after_refused_probe() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("ipc")).unwrap();
    let stale = dir.path().join("ipc/daemon.sock");
    drop(UnixListener::bind(&stale).unwrap());
    let daemon_dir = dir.path().to_path_buf();
    let daemon =
        thread::spawn(move || Server::serve(ServerConfig::new(daemon_dir, "test")).unwrap());
    wait_for_ready(dir.path());
    let mut client = Client::connect(dir.path()).unwrap();
    assert_eq!(client.health().unwrap().package_version, "test");
    client.shutdown().unwrap();
    daemon.join().unwrap();
}

#[test]
fn live_server_rejects_competing_start_and_idle_cleanup_removes_files() {
    let dir = TempDir::new().unwrap();
    let daemon_dir = dir.path().to_path_buf();
    let daemon =
        thread::spawn(move || Server::serve(ServerConfig::new(daemon_dir, "test")).unwrap());
    wait_for_socket(dir.path());
    assert!(matches!(
        Server::serve(ServerConfig::new(dir.path().to_path_buf(), "second")),
        Err(crate::IpcError::AlreadyRunning)
    ));
    let mut client = Client::connect(dir.path()).unwrap();
    assert_eq!(client.health().unwrap().package_version, "test");
    client.shutdown().unwrap();
    daemon.join().unwrap();

    let idle = TempDir::new().unwrap();
    let idle_dir = idle.path().to_path_buf();
    let daemon = thread::spawn(move || {
        Server::serve(
            ServerConfig::new(idle_dir, "idle").with_idle_timeout(Duration::from_millis(100)),
        )
        .unwrap()
    });
    wait_for_socket(idle.path());
    daemon.join().unwrap();
    assert!(!idle.path().join("daemon.token").exists());
    assert!(!idle.path().join("ipc/daemon.sock").exists());
}

#[test]
fn authenticated_request_resets_idle_deadline() {
    let dir = TempDir::new().unwrap();
    let daemon_dir = dir.path().to_path_buf();
    let daemon = thread::spawn(move || {
        Server::serve(
            ServerConfig::new(daemon_dir, "active").with_idle_timeout(Duration::from_millis(500)),
        )
        .unwrap()
    });
    wait_for_socket(dir.path());
    let mut client = Client::connect(dir.path()).unwrap();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(client.health().unwrap().package_version, "active");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(client.health().unwrap().package_version, "active");
    client.shutdown().unwrap();
    daemon.join().unwrap();
}
