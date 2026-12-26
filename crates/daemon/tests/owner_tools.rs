//! What an owner tool such as `semwright godot connect` relies on: one application that cannot
//! start leaves the others running, and the broker stops when it is asked to.
#![cfg(target_os = "linux")]

use semwright_protocol::broker_control::{self, BrokerRecord};
use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Broker(Child);
impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn private(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o700)).unwrap();
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_broken_driver_is_left_off_and_the_broker_stops_on_request() {
    // The broker refuses to run as root.
    if semwright_protocol::current_uid() == 0 {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (home, runtime) = (base.join("home"), base.join("runtime"));
    for folder in [&home, &runtime, &base.join("program"), &base.join("config")] {
        private(folder);
    }
    let program = base.join("program/driver");
    std::fs::write(&program, "not a program").unwrap();
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700)).unwrap();
    // One driver whose folder is gone, and one whose program cannot run.
    let mut drivers = Vec::new();
    for (id, mount) in [("moved", "project"), ("broken", "config")] {
        let manifest = serde_json::json!({
            "manifest_version": 1, "protocol": 5, "id": id, "version": "1.0.0",
            "publisher": "tests", "executable": program, "sha256": "0".repeat(64),
            "application": {"process_names": [id]}, "transport": "stdio_v1",
            "mounts": [{"root": mount, "read_only": true}],
        });
        let path = base.join(format!("{id}.json"));
        std::fs::write(&path, manifest.to_string()).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
        drivers.push(path);
    }
    let config = base.join("daemon.toml");
    std::fs::write(
        &config,
        format!(
            "drivers = {drivers:?}\n[policy]\ndriver_only = [\"project\", \"config\"]\n\
             [[policy.filesystem]]\nname = \"project\"\npath = {:?}\nread = true\n\
             [[policy.filesystem]]\nname = \"config\"\npath = {:?}\nread = true\n",
            base.join("no-longer-here"),
            base.join("config"),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&config, PermissionsExt::from_mode(0o600)).unwrap();

    let log = base.join("log");
    let mut broker = Broker(
        Command::new(env!("CARGO_BIN_EXE_semwrightd"))
            .args(["--approval-dialog", "--config"])
            .arg(&config)
            .env_clear()
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let runtime = runtime.join("semwright");
    let record: BrokerRecord = wait_for("the broker did not start", || {
        if let Some(status) = broker.0.try_wait().unwrap() {
            panic!("{status}: {}", std::fs::read_to_string(&log).unwrap());
        }
        broker_control::published(&runtime).unwrap()
    });
    assert_eq!(record.pid, broker.0.id());
    assert_eq!(record.config, Some(config));
    assert!(record.respawnable);
    let off: Vec<_> = record.drivers_off.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(off, ["moved", "broken"]);
    assert!(record.drivers_off[0].reason.contains("project"));

    // A request for another process is not for this one.
    broker_control::request_stop(&runtime, record.pid + 1).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    assert!(broker.0.try_wait().unwrap().is_none());
    broker_control::request_stop(&runtime, record.pid).unwrap();
    let status = wait_for("the broker did not stop", || broker.0.try_wait().unwrap());
    assert!(status.success(), "{status}");
    assert_eq!(broker_control::published(&runtime).unwrap(), None);
}

#[test]
fn a_broker_that_refuses_its_grants_names_them_and_the_file() {
    if semwright_protocol::current_uid() == 0 {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let game = base.join("games/game");
    for folder in ["home", "runtime", "games", "games/game"] {
        private(&base.join(folder));
    }
    let config = base.join("daemon.toml");
    std::fs::write(
        &config,
        format!(
            "[policy]\ndriver_only = [\"game\"]\n\
             [[policy.filesystem]]\nname = \"game\"\npath = {game:?}\nread = true\n\
             [[policy.filesystem]]\nname = \"work\"\npath = {:?}\nread = true\n",
            base.join("games"),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&config, PermissionsExt::from_mode(0o600)).unwrap();
    let log = base.join("log");
    let mut broker = Broker(
        Command::new(env!("CARGO_BIN_EXE_semwrightd"))
            .args(["--approval-dialog", "--config"])
            .arg(&config)
            .env_clear()
            .env("HOME", base.join("home"))
            .env("XDG_RUNTIME_DIR", base.join("runtime"))
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let status = wait_for("the broker did not exit", || broker.0.try_wait().unwrap());
    assert!(!status.success());
    // What every client shows.
    let reason = broker_control::last_words(&log).unwrap();
    let remedy = format!("narrow or remove \"work\" in {}", config.display());
    assert!(
        reason.contains("\"game\"") && reason.ends_with(&remedy),
        "{reason}"
    );
}
