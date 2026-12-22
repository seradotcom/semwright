//! Start an owner-configured desktop application without taking the person's focus.
//!
//! `std::process::Command` cannot set `STARTUPINFO.wShowWindow` on stable Rust, so the
//! launcher calls `CreateProcessW` itself. With `STARTF_USESHOWWINDOW` the first
//! `ShowWindow` of the new process uses the value given here instead of its own, which is
//! how Explorer starts programs minimized or in the background. A later
//! `SetForegroundWindow` from the new process is normally refused too while the person is
//! using the computer, because the broker that started it is not the foreground process;
//! after the foreground lock timeout (about 200 seconds without input) Windows allows it.
use semwright_types::{Error, ErrorCode, Result};

/// `SW_SHOWNOACTIVATE`: show the first window at its normal size without activating it.
pub const SHOW_WITHOUT_ACTIVATING: u16 = 4;
/// `SW_SHOWNORMAL`: what an ordinary double click does.
pub const SHOW_NORMAL: u16 = 1;

/// Longest command line `CreateProcessW` accepts, in UTF-16 units with the final NUL.
const COMMAND_LINE_BUDGET: usize = 32_767;

/// Append one argument in the quoting `CommandLineToArgvW` and the C runtime parse back.
pub(crate) fn push_quoted_units(out: &mut Vec<u16>, units: &[u16]) {
    let quote = units.is_empty()
        || units
            .iter()
            .any(|unit| matches!(*unit, 9 | 10 | 13 | 32 | 34));
    if !quote {
        out.extend_from_slice(units);
        return;
    }
    out.push(34);
    let mut slashes = 0usize;
    for &unit in units {
        if unit == 92 {
            slashes += 1;
            continue;
        }
        if unit == 34 {
            out.extend(std::iter::repeat_n(92, slashes * 2 + 1));
            out.push(34);
        } else {
            out.extend(std::iter::repeat_n(92, slashes));
            out.push(unit);
        }
        slashes = 0;
    }
    out.extend(std::iter::repeat_n(92, slashes * 2));
    out.push(34);
}

/// The NUL-terminated command line for `executable` (as UTF-16) and `args`.
pub fn command_line(executable: &[u16], args: &[String]) -> Result<Vec<u16>> {
    let mut out = Vec::new();
    push_quoted_units(&mut out, executable);
    for arg in args {
        if arg.contains('\0') {
            return Err(Error::invalid("Application argument contains NUL"));
        }
        out.push(32);
        let units: Vec<u16> = arg.encode_utf16().collect();
        push_quoted_units(&mut out, &units);
    }
    if out.len() >= COMMAND_LINE_BUDGET {
        return Err(Error::invalid(
            "Application command line exceeds the CreateProcess budget",
        ));
    }
    out.push(0);
    Ok(out)
}

/// A `CREATE_UNICODE_ENVIRONMENT` block: `NAME=value` entries sorted case-insensitively,
/// each NUL-terminated, followed by one more NUL.
pub fn environment_block(entries: &[(Vec<u16>, Vec<u16>)]) -> Result<Vec<u16>> {
    let mut sorted: Vec<&(Vec<u16>, Vec<u16>)> = entries.iter().collect();
    sorted.sort_by_key(|(name, _)| upper(name));
    let mut out = Vec::new();
    for (name, value) in sorted {
        if name.is_empty() || name.contains(&0) || name.contains(&61) || value.contains(&0) {
            return Err(Error::invalid(
                "Application environment entry is empty or contains NUL or '='",
            ));
        }
        out.extend_from_slice(name);
        out.push(61);
        out.extend_from_slice(value);
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    Ok(out)
}

fn upper(name: &[u16]) -> Vec<u16> {
    name.iter()
        .map(|&unit| {
            if (97..=122).contains(&unit) {
                unit - 32
            } else {
                unit
            }
        })
        .collect()
}

/// What to start.
pub struct DesktopLaunch<'a> {
    pub executable: &'a std::path::Path,
    pub args: &'a [String],
    pub environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    pub cwd: Option<&'a std::path::Path>,
    /// Activate the first window (`true`) or show it behind the person's current window.
    pub foreground: bool,
}

/// Start the application detached from the broker's console and return its PID. The
/// process outlives the request: its handles are closed, never waited on.
#[cfg(target_os = "windows")]
pub fn spawn(launch: &DesktopLaunch<'_>) -> Result<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS,
            PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
        },
    };
    use windows::core::{PCWSTR, PWSTR};

    fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
        value.encode_wide().collect()
    }
    fn nul(mut units: Vec<u16>) -> Result<Vec<u16>> {
        if units.is_empty() || units.len() >= COMMAND_LINE_BUDGET || units.contains(&0) {
            return Err(Error::invalid(
                "Application path is empty, oversized or contains NUL",
            ));
        }
        units.push(0);
        Ok(units)
    }

    let executable_units = wide(launch.executable.as_os_str());
    let application = nul(executable_units.clone())?;
    let mut command = command_line(&executable_units, launch.args)?;
    let environment = environment_block(
        &launch
            .environment
            .iter()
            .map(|(name, value)| (wide(name), wide(value)))
            .collect::<Vec<_>>(),
    )?;
    let cwd = launch
        .cwd
        .map(|cwd| nul(wide(cwd.as_os_str())))
        .transpose()?;
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: if launch.foreground {
            SHOW_NORMAL
        } else {
            SHOW_WITHOUT_ACTIVATING
        },
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // A launched application must not share the broker's console: in foreground approval
    // mode that console carries the operator prompt. No handle is inherited.
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
    // SAFETY: every buffer is NUL-terminated and outlives the call; the startup and
    // process structures are local and correctly sized.
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            Some(environment.as_ptr().cast()),
            cwd.as_ref()
                .map_or(PCWSTR::null(), |cwd| PCWSTR(cwd.as_ptr())),
            &startup,
            &mut process,
        )
    }
    .map_err(|error| {
        Error::new(
            ErrorCode::BackendFailed,
            format!("Application could not be started ({:#x})", error.code().0),
        )
    })?;
    // SAFETY: CreateProcessW succeeded, so both handles are owned by this call.
    unsafe {
        let _ = CloseHandle(process.hThread);
        let _ = CloseHandle(process.hProcess);
    }
    if process.dwProcessId == 0 {
        return Err(
            Error::new(ErrorCode::BackendFailed, "Launched process has no PID").uncertain(),
        );
    }
    Ok(process.dwProcessId)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(value: &str) -> Vec<u16> {
        value.encode_utf16().collect()
    }
    fn text(units: &[u16]) -> String {
        String::from_utf16(units).unwrap()
    }

    #[test]
    fn command_line_quotes_like_the_c_runtime() {
        let line = command_line(
            &units(r"C:\Program Files\Blender Foundation\blender.exe"),
            &[
                "--factory-startup".into(),
                "two words".into(),
                r#"say "hi""#.into(),
                r"C:\dir with space\".into(),
                String::new(),
            ],
        )
        .unwrap();
        assert_eq!(line.last(), Some(&0));
        assert_eq!(
            text(&line[..line.len() - 1]),
            r#""C:\Program Files\Blender Foundation\blender.exe" --factory-startup "two words" "say \"hi\"" "C:\dir with space\\" """#
        );
    }

    #[test]
    fn command_line_refuses_nul_and_oversized_input() {
        assert!(command_line(&units("a.exe"), &["a\0b".into()]).is_err());
        assert!(command_line(&units("a.exe"), &["x".repeat(40_000)]).is_err());
    }

    #[test]
    fn environment_block_is_sorted_and_double_terminated() {
        let block = environment_block(&[
            (units("windir"), units(r"C:\Windows")),
            (units("APPDATA"), units(r"C:\Users\user\AppData\Roaming")),
            (units("Path"), units(r"C:\Windows\system32")),
        ])
        .unwrap();
        assert_eq!(
            text(&block),
            "APPDATA=C:\\Users\\user\\AppData\\Roaming\0Path=C:\\Windows\\system32\0windir=C:\\Windows\0\0"
        );
        assert_eq!(text(&environment_block(&[]).unwrap()), "\0\0");
        assert!(environment_block(&[(units("A=B"), units("c"))]).is_err());
        assert!(environment_block(&[(units("A"), units("c\0d"))]).is_err());
    }
}
