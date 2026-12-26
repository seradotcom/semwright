//! A second Blender that opens and plays one file, to see whether anybody still could.
//!
//! The bridge cannot start programs. It answers a request with [`WANTED`] after leaving the path of
//! the file in [`REQUEST`]. The runner tries that file, tells the bridge what happened, and the
//! answer to that is the answer to the request.
use std::{
    io,
    path::Path,
    process::Child,
    thread,
    time::{Duration, Instant},
};

pub const SCRIPT: &str = include_str!("../../opens_again.py");
pub const SCRIPT_NAME: &str = "opens_again.py";
pub const REQUEST: &str = "opens-again.json";
/// Its own folder inside the private folder of the session.
pub const FOLDER: &str = "second-blender";

const WANTED: &[u8] = br#"{"ok":true,"data":{"second_blender":true}}"#;
/// How long it has to open and play the file once it runs.
const OPENS_WITHIN: Duration = Duration::from_secs(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tried {
    Opened,
    /// It closed, or was not done in time.
    Failed,
    /// It never got to open the file.
    Unknown,
}

impl Tried {
    /// Only the runner sends these. The driver has no such command.
    const fn message(self) -> &'static [u8] {
        match self {
            Self::Opened => {
                br#"{"command":"driver.blender._session.opened","args":{"result":"opened"}}"#
            }
            Self::Failed => {
                br#"{"command":"driver.blender._session.opened","args":{"result":"failed"}}"#
            }
            Self::Unknown => {
                br#"{"command":"driver.blender._session.opened","args":{"result":"unknown"}}"#
            }
        }
    }
}

/// Try files for as long as the bridge wants one, and return its answer to the request.
pub fn settle(
    mut response: Vec<u8>,
    mut try_file: impl FnMut() -> Tried,
    mut send: impl FnMut(&[u8]) -> io::Result<Vec<u8>>,
) -> io::Result<Vec<u8>> {
    while response == WANTED {
        response = send(try_file().message())?;
    }
    Ok(response)
}

/// Wait until the script has said how far it got in `folder`.
pub fn watch(blender: &mut Child, folder: &Path, startup: Duration) -> Tried {
    watch_for(blender, folder, startup, OPENS_WITHIN)
}

fn watch_for(blender: &mut Child, folder: &Path, startup: Duration, within: Duration) -> Tried {
    let mut deadline = Instant::now() + startup;
    let mut started = false;
    loop {
        // Look at the process first: what it left before it ended is still found below.
        let running = matches!(blender.try_wait(), Ok(None));
        if !started && folder.join("started").exists() {
            started = true;
            deadline = Instant::now() + within;
        }
        if folder.join("opened").exists() {
            return Tried::Opened;
        }
        if !running || Instant::now() >= deadline {
            return if started {
                Tried::Failed
            } else {
                Tried::Unknown
            };
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn tried(script: &str) -> Tried {
        let folder = tempfile::tempdir().unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(folder.path())
            .spawn()
            .unwrap();
        let limit = Duration::from_millis(400);
        let tried = watch_for(&mut child, folder.path(), limit, limit);
        let _ = child.kill();
        let _ = child.wait();
        tried
    }

    #[test]
    fn only_a_file_that_was_played_to_the_end_opened() {
        // It does not matter how that Blender ends afterwards, or that it does not end.
        assert_eq!(tried(": >started; : >opened; exit 11"), Tried::Opened);
        assert_eq!(tried(": >started; : >opened; exec sleep 9"), Tried::Opened);
        assert_eq!(tried(": >started; exit 11"), Tried::Failed);
        assert_eq!(tried(": >started; exec sleep 9"), Tried::Failed);
        assert_eq!(tried("exit 1"), Tried::Unknown);
        assert_eq!(tried("exec sleep 9"), Tried::Unknown);
    }

    #[test]
    fn the_bridge_gets_what_it_asked_for_and_the_request_gets_its_answer() {
        let mut sent = Vec::new();
        let mut results = [Tried::Failed, Tried::Opened].into_iter();
        let mut answers = [WANTED.to_vec(), b"done".to_vec()].into_iter();
        let answer = settle(
            WANTED.to_vec(),
            || results.next().unwrap(),
            |message| {
                sent.push(message.to_vec());
                Ok(answers.next().unwrap())
            },
        )
        .unwrap();
        assert_eq!(answer, b"done");
        assert_eq!(sent, [Tried::Failed.message(), Tried::Opened.message()]);
        let other = settle(b"other".to_vec(), || unreachable!(), |_| unreachable!()).unwrap();
        assert_eq!(other, b"other");
    }
}
