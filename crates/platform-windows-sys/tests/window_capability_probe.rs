#![cfg(target_os = "windows")]
//! Measures which launch conditions let an official window program start and record a movie.
//! It launches Godot directly, outside the Driver Host, and adds the Host's own launch conditions
//! one at a time and all but one, reporting each exit code and movie size. It asserts only the baseline, because its output is the measurement.
use semwright_platform_windows_sys::job::ProcessJob;
use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0},
        Security::{
            Authorization::ConvertSidToStringSidW,
            DeriveCapabilitySidsFromName, FreeSid,
            Isolation::{
                CreateAppContainerProfile, DeleteAppContainerProfile,
                DeriveAppContainerSidFromAppContainerName,
            },
            PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
        },
        System::{
            Pipes::CreatePipe,
            SystemServices::SE_GROUP_ENABLED,
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
                EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                PROCESS_INFORMATION, ResumeThread, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES,
                STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
            },
            WindowsProgramming::PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT,
        },
    },
    core::{PCWSTR, PWSTR},
};

const WINDOW: &str = "lpacAppExperience";

/// How the Driver Host starts a tool, beyond its identity. Each one is measured on its own and also
/// left out alone, so one log names every condition that keeps the window from opening.
const HOST_CONDITIONS: [&str; 7] = [
    "private-grants",
    "unreadable-image",
    "minimal-environment",
    "no-console",
    "piped-stdio",
    "shown-behind",
    "job-limits",
];

enum Identity {
    User,
    LeastPrivilege(Vec<&'static str>),
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

fn capability(name: &str) -> PSID {
    let name = wide(OsStr::new(name));
    let (mut groups, mut group_count) = (std::ptr::null_mut(), 0);
    let (mut sids, mut count) = (std::ptr::null_mut(), 0);
    // SAFETY: the name is NUL-terminated and every output points to a live local. The returned
    // arrays are kept for the short life of this measurement.
    unsafe {
        DeriveCapabilitySidsFromName(
            PCWSTR(name.as_ptr()),
            &mut groups,
            &mut group_count,
            &mut sids,
            &mut count,
        )
        .unwrap();
        assert_eq!(count, 1);
        *sids
    }
}

/// Start `command` with this identity and return its exit code, or `None` after the time limit.
fn run(identity: &Identity, conditions: &[&str], command: &str, directory: &Path) -> Option<u32> {
    let applies = |condition: &str| conditions.contains(&condition);
    let environment = applies("minimal-environment").then(|| minimal_environment(directory));
    let job = applies("job-limits")
        .then(|| ProcessJob::new(Some(64), Some(4_294_967_296), Some(300)).unwrap());
    let name = wide(OsStr::new("Semwright.Capability.Probe"));
    let mut capabilities: Vec<SID_AND_ATTRIBUTES> = match identity {
        Identity::LeastPrivilege(names) => names.iter().map(|name| capability(name)).collect(),
        _ => Vec::new(),
    }
    .into_iter()
    .map(|sid| SID_AND_ATTRIBUTES {
        Sid: sid,
        Attributes: SE_GROUP_ENABLED as u32,
    })
    .collect();
    let mut command = wide(OsStr::new(command));
    let directory = wide(directory.as_os_str());
    let contained = !matches!(identity, Identity::User);
    // SAFETY: every buffer, SID and attribute value below outlives the process creation, and the
    // handles come from that same call and are closed once.
    unsafe {
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        let mut size = 0;
        let _ = InitializeProcThreadAttributeList(None, 3, None, &mut size);
        let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 3, None, &mut size).unwrap();
        startup.lpAttributeList = list;
        let mut security = SECURITY_CAPABILITIES::default();
        let opt_out = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
        if contained {
            let _ = DeleteAppContainerProfile(PCWSTR(name.as_ptr()));
            security.AppContainerSid = CreateAppContainerProfile(
                PCWSTR(name.as_ptr()),
                PCWSTR(name.as_ptr()),
                PCWSTR(name.as_ptr()),
                None,
            )
            .unwrap();
            security.Capabilities = capabilities.as_mut_ptr();
            security.CapabilityCount = capabilities.len() as u32;
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                Some((&raw const security).cast()),
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
                None,
                None,
            )
            .unwrap();
        }
        if matches!(identity, Identity::LeastPrivilege(_)) {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY as usize,
                Some((&raw const opt_out).cast()),
                std::mem::size_of_val(&opt_out),
                None,
                None,
            )
            .unwrap();
        }
        let mut pipes = [HANDLE::default(); 6];
        if applies("piped-stdio") {
            let inherit = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: std::ptr::null_mut(),
                bInheritHandle: true.into(),
            };
            for [read, write] in pipes.as_chunks_mut::<2>().0 {
                CreatePipe(read, write, Some(&inherit), 0).unwrap();
            }
        }
        // The child reads the first pipe and writes the other two.
        let child_ends = [pipes[0], pipes[3], pipes[5]];
        if applies("piped-stdio") {
            startup.StartupInfo.dwFlags |= STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = child_ends[0];
            startup.StartupInfo.hStdOutput = child_ends[1];
            startup.StartupInfo.hStdError = child_ends[2];
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(child_ends.as_ptr().cast()),
                std::mem::size_of_val(&child_ends),
                None,
                None,
            )
            .unwrap();
        }
        if applies("shown-behind") {
            startup.StartupInfo.dwFlags |= STARTF_USESHOWWINDOW;
            startup.StartupInfo.wShowWindow = 4;
        }
        let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
        if applies("no-console") {
            flags |= CREATE_NO_WINDOW;
        }
        if job.is_some() {
            flags |= CREATE_SUSPENDED;
        }
        let mut process = PROCESS_INFORMATION::default();
        let created = CreateProcessW(
            None,
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            applies("piped-stdio"),
            flags,
            environment.as_ref().map(|block| block.as_ptr().cast()),
            PCWSTR(directory.as_ptr()),
            (&raw const startup).cast(),
            &mut process,
        );
        if let Err(error) = created {
            println!("window-probe process creation failed: {error}");
            return None;
        }
        if let Some(job) = &job {
            job.assign_suspended_process(process.hProcess).unwrap();
            ResumeThread(process.hThread);
        }
        let code = finish(process.hProcess);
        for pipe in pipes.into_iter().filter(|pipe| !pipe.is_invalid()) {
            let _ = CloseHandle(pipe);
        }
        let _ = CloseHandle(process.hThread);
        let _ = CloseHandle(process.hProcess);
        if contained {
            let _ = FreeSid(security.AppContainerSid);
            let _ = DeleteAppContainerProfile(PCWSTR(name.as_ptr()));
        }
        code
    }
}

/// The few variables the Driver Host gives a tool, sorted as Windows requires.
fn minimal_environment(directory: &Path) -> Vec<u16> {
    let home = directory.join("home");
    let (roaming, temp) = (home.join("AppData").join("Roaming"), home.join("Temp"));
    std::fs::create_dir_all(&roaming).unwrap();
    std::fs::create_dir_all(&temp).unwrap();
    let mut block = Vec::new();
    for (name, value) in [
        ("APPDATA", roaming.into_os_string()),
        ("LOCALAPPDATA", std::env::var_os("LOCALAPPDATA").unwrap()),
        ("SystemRoot", std::env::var_os("SystemRoot").unwrap()),
        ("TEMP", temp.clone().into_os_string()),
        ("TMP", temp.into_os_string()),
        ("USERPROFILE", home.into_os_string()),
    ] {
        block.extend(OsStr::new(name).encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// # Safety
/// `process` must be a live process handle with wait, query and terminate rights.
unsafe fn finish(process: HANDLE) -> Option<u32> {
    // SAFETY: the caller owns this live handle, and the exit code points to a live local.
    unsafe {
        if WaitForSingleObject(process, 45_000) != WAIT_OBJECT_0 {
            let _ = TerminateProcess(process, 1);
            WaitForSingleObject(process, 5_000);
            return None;
        }
        let mut code = 0;
        GetExitCodeProcess(process, &mut code).unwrap();
        Some(code)
    }
}

/// Grant one folder the way the Host does: only the tool's own container, with the traverse right
/// on folders alone.
fn allow_probe_container(path: &Path) {
    let name = wide(OsStr::new("Semwright.Capability.Probe"));
    // SAFETY: the name is NUL-terminated, the SID and its text are live until they are released
    // below, and each is released once.
    let sid = unsafe {
        let sid = DeriveAppContainerSidFromAppContainerName(PCWSTR(name.as_ptr())).unwrap();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(sid, &mut text).unwrap();
        let owned = text.to_string().unwrap();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        let _ = FreeSid(sid);
        owned
    };
    for rights in ["(OI)(CI)(R,W)", "(CI)(X)"] {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", &format!("*{sid}:{rights}"), "/Q"])
            .status()
            .unwrap();
        assert!(status.success());
    }
}

fn allow_packages(path: &Path, rights: &str) {
    for sid in ["*S-1-15-2-1", "*S-1-15-2-2"] {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", &format!("{sid}:(OI)(CI)({rights})"), "/Q"])
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
#[ignore = "measures the official Windows Godot under several sandbox identities"]
fn window_program_starts_under_these_identities() {
    let release = PathBuf::from(std::env::var_os("SEMWRIGHT_TEST_GODOT_BIN").unwrap());
    let root = tempfile::tempdir().unwrap();
    let (program, work) = (root.path().join("program"), root.path().join("work"));
    std::fs::create_dir(&program).unwrap();
    std::fs::create_dir(&work).unwrap();
    allow_packages(&program, "RX");
    allow_packages(&work, "M");
    let godot = program.join("godot.exe");
    std::fs::copy(&release, &godot).unwrap();
    // The Host starts a tool from a staging folder that the tool itself has no rights in.
    let sealed = root.path().join("sealed");
    std::fs::create_dir(&sealed).unwrap();
    let sealed_godot = sealed.join("godot.exe");
    std::fs::copy(&release, &sealed_godot).unwrap();
    let private = root.path().join("private");
    std::fs::create_dir(&private).unwrap();
    allow_probe_container(&private);
    for work in [&work, &private] {
        std::fs::write(
        work.join("project.godot"),
        "config_version=5\n\n[application]\nconfig/name=\"Probe\"\nrun/main_scene=\"res://main.tscn\"\n\n\
         [display]\nwindow/size/viewport_width=320\nwindow/size/viewport_height=180\n\n\
         [rendering]\nrenderer/rendering_method=\"gl_compatibility\"\ngl_compatibility/driver.windows=\"opengl3_angle\"\n",
    )
    .unwrap();
        std::fs::write(
            work.join("main.tscn"),
            "[gd_scene format=3]\n\n[node name=\"Main\" type=\"Node2D\"]\n",
        )
        .unwrap();
    }

    let window_tool = || Identity::LeastPrivilege(vec!["registryRead", "lpacCom", WINDOW]);
    let mut launches = vec![
        ("user".to_owned(), Identity::User, vec![]),
        ("window-tool".to_owned(), window_tool(), vec![]),
        (
            "window-tool+all-conditions".to_owned(),
            window_tool(),
            HOST_CONDITIONS.to_vec(),
        ),
    ];
    for condition in HOST_CONDITIONS {
        launches.push((
            format!("window-tool+{condition}"),
            window_tool(),
            vec![condition],
        ));
        launches.push((
            format!("window-tool+all-except-{condition}"),
            window_tool(),
            HOST_CONDITIONS
                .into_iter()
                .filter(|other| *other != condition)
                .collect(),
        ));
    }
    let mut baseline = None;
    for (label, identity, conditions) in &launches {
        let work = if conditions.contains(&"private-grants") {
            &private
        } else {
            &work
        };
        let movie = work.join("movie.avi");
        let _ = std::fs::remove_file(&movie);
        let image = if conditions.contains(&"unreadable-image") {
            &sealed_godot
        } else {
            &godot
        };
        let command = format!(
            "\"{}\" --display-driver windows --audio-driver Dummy --path \"{}\" --write-movie \"{}\" --fixed-fps 30 --quit-after 10",
            image.display(),
            work.display(),
            movie.display()
        );
        let code = run(identity, conditions, &command, work);
        let bytes = std::fs::metadata(&movie).map_or(0, |metadata| metadata.len());
        let exit = code.map_or("timeout".to_owned(), |code| format!("{code:#010x}"));
        println!("window-probe launch={label} exit={exit} movie_bytes={bytes}");
        baseline.get_or_insert((code, bytes));
    }
    let (code, bytes) = baseline.unwrap();
    assert!(
        code == Some(0) && bytes > 0,
        "Godot records a movie without a sandbox"
    );
}
