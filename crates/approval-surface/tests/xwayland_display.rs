//! The card on a Wayland desktop without a layer shell, as on GNOME, where it is shown through
//! an X server. Run with weston, Xvfb and Xwayland installed:
//! `cargo test -p semwright-approval-surface --test xwayland_display -- --ignored`
#![cfg(target_os = "linux")]
use semwright_approval_surface::{ClickProof, Desktop, Display};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(program: &str, arguments: &[&str], folder: &Path) -> Running {
    let child = Command::new(program)
        .args(arguments)
        .env("XDG_RUNTIME_DIR", folder)
        .env("WAYLAND_DISPLAY", "desktop")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    Running(child.unwrap())
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Some(found) = ready() {
            return found;
        }
        sleep(Duration::from_millis(50));
    }
    panic!("{what} did not start");
}

fn proves_nothing(desktop: &Desktop) {
    assert_eq!(desktop.click_proof(), ClickProof::None);
    assert!(!desktop.shortcut_registered());
    assert!(!desktop.reports_person_input());
}

#[test]
#[ignore = "needs weston, Xvfb and Xwayland"]
fn an_x_server_in_a_wayland_session_proves_nothing_about_a_click() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path();
    let _desktop = run(
        "weston",
        &["--backend=headless", "--socket=desktop", "--idle-time=0"],
        folder,
    );
    wait_for("the desktop", || {
        folder.join("desktop").exists().then_some(())
    });
    // Numbers high enough to be free on a test machine.
    let (plain, nested) = (":971", ":972");
    let _plain = run("Xvfb", &[plain], folder);
    let _nested = run("Xwayland", &[nested], folder);
    let on = |name: &str| Desktop::start_on(Display::X11(name.into()), |_| {}).ok();

    // This server looks like any other, which is what an old Xwayland can look like too.
    let desktop = wait_for("the plain X server", || on(plain));
    assert_eq!(desktop.click_proof(), ClickProof::Device);
    drop(desktop);
    // This one says what it is.
    proves_nothing(&wait_for("the nested X server", || on(nested)));

    // SAFETY: this is the only test in this program, and no other thread is running now.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", folder);
        std::env::set_var("WAYLAND_DISPLAY", "desktop");
        std::env::set_var("DISPLAY", plain);
    }
    // The session is Wayland, so the plain-looking server is not trusted either.
    proves_nothing(&Desktop::start(|_| {}).unwrap());
}
