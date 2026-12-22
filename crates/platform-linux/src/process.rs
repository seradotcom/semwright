//! Which running app a process id names.
use semwright_types::{AppIdentity, Error, ErrorCode, Result};

/// The running app behind a process id: executable and start time (`/proc/<pid>/stat` field
/// 22, clock ticks since boot). `StaleReference` if the process is gone, `PermissionDenied` if
/// its executable cannot be read (another user's process).
pub fn app_identity(pid: u32) -> Result<AppIdentity> {
    let started = start_ticks(pid)?;
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            Error::new(
                ErrorCode::PermissionDenied,
                "Process executable cannot be read",
            )
        } else {
            gone()
        }
    })?;
    // A reused process id between the two reads shows up as a different start time.
    if start_ticks(pid)? != started {
        return Err(gone());
    }
    Ok(AppIdentity {
        executable: executable.to_string_lossy().into_owned(),
        package: None,
        pid,
        started,
    })
}

fn gone() -> Error {
    Error::new(ErrorCode::StaleReference, "Process no longer exists")
}

fn start_ticks(pid: u32) -> Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| gone())?;
    parse_start_ticks(&stat).ok_or_else(|| {
        Error::new(
            ErrorCode::BackendFailed,
            "Process start time could not be read",
        )
    })
}

/// Field 22 of `/proc/<pid>/stat`. The command name (field 2) may contain spaces and
/// parentheses, so fields are counted after its last `)`.
fn parse_start_ticks(stat: &str) -> Option<u64> {
    let (_, rest) = stat.rsplit_once(") ")?;
    // `rest` starts at field 3 (state); field 22 is the 20th after it.
    rest.split(' ').nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_process_is_identified_by_its_executable_and_start_time() {
        let pid = std::process::id();
        let identity = app_identity(pid).unwrap();
        assert_eq!(
            std::path::Path::new(&identity.executable),
            std::env::current_exe().unwrap()
        );
        assert!(identity.package.is_none());
        assert!(identity.same_process(&app_identity(pid).unwrap()));
    }

    #[test]
    fn a_command_name_with_spaces_and_parentheses_does_not_shift_the_fields() {
        let stat =
            "42 (my (odd) app) S 1 42 42 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 10";
        assert_eq!(parse_start_ticks(stat), Some(98765));
        assert_eq!(parse_start_ticks("garbage"), None);
    }

    #[test]
    fn a_process_that_does_not_exist_has_no_identity() {
        let error = app_identity(u32::MAX - 2).unwrap_err();
        assert_eq!(error.code, ErrorCode::StaleReference);
    }
}
