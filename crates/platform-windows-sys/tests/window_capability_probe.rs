#![cfg(target_os = "windows")]
//! Measures which sandbox identity lets an official window program start and record a movie.
//! It launches Godot directly, outside the Driver Host, once per identity, and reports each exit
//! code and movie size. It asserts only the baseline, because its output is the measurement.
use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        Security::{
            DeriveCapabilitySidsFromName, FreeSid,
            Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
            PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
        },
        System::{
            SystemServices::SE_GROUP_ENABLED,
            Threading::{
                CreateProcessW, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, STARTUPINFOEXW,
                TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
            },
            WindowsProgramming::PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT,
        },
    },
    core::{PCWSTR, PWSTR},
};

const HOST_TOOL: [&str; 2] = ["registryRead", "lpacCom"];
const EXTRA: [&str; 17] = [
    "lpacAppExperience",
    "lpacAppServices",
    "lpacClipboard",
    "lpacCryptoServices",
    "lpacDeviceAccess",
    "lpacEnterprisePolicyChangeNotifications",
    "lpacIdentityServices",
    "lpacIME",
    "lpacInstrumentation",
    "lpacMedia",
    "lpacPackageManagerOperations",
    "lpacPayments",
    "lpacPnPNotifications",
    "lpacPrinting",
    "lpacServicesManagement",
    "lpacSessionManagement",
    "lpacWebPlatform",
];

enum Identity {
    User,
    AppContainer,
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
fn run(identity: &Identity, command: &str, directory: &Path) -> Option<u32> {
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
        let _ = InitializeProcThreadAttributeList(None, 2, None, &mut size);
        let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 2, None, &mut size).unwrap();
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
        let mut process = PROCESS_INFORMATION::default();
        CreateProcessW(
            None,
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            EXTENDED_STARTUPINFO_PRESENT,
            None,
            PCWSTR(directory.as_ptr()),
            (&raw const startup).cast(),
            &mut process,
        )
        .unwrap();
        let code = finish(process.hProcess);
        let _ = CloseHandle(process.hThread);
        let _ = CloseHandle(process.hProcess);
        if contained {
            let _ = FreeSid(security.AppContainerSid);
            let _ = DeleteAppContainerProfile(PCWSTR(name.as_ptr()));
        }
        code
    }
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
    std::fs::copy(release, &godot).unwrap();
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

    let mut identities = vec![
        ("user".to_owned(), Identity::User),
        ("appcontainer".to_owned(), Identity::AppContainer),
        (
            "host-tool".to_owned(),
            Identity::LeastPrivilege(HOST_TOOL.to_vec()),
        ),
        (
            "host-tool+all".to_owned(),
            Identity::LeastPrivilege(HOST_TOOL.iter().chain(&EXTRA).copied().collect()),
        ),
    ];
    for extra in EXTRA {
        let names = HOST_TOOL.into_iter().chain([extra]).collect();
        identities.push((
            format!("host-tool+{extra}"),
            Identity::LeastPrivilege(names),
        ));
    }
    let mut baseline = None;
    for (label, identity) in &identities {
        let movie = work.join("movie.avi");
        let _ = std::fs::remove_file(&movie);
        let command = format!(
            "\"{}\" --display-driver windows --audio-driver Dummy --path \"{}\" --write-movie \"{}\" --fixed-fps 30 --quit-after 10",
            godot.display(),
            work.display(),
            movie.display()
        );
        let code = run(identity, &command, &work);
        let bytes = std::fs::metadata(&movie).map_or(0, |metadata| metadata.len());
        let exit = code.map_or("timeout".to_owned(), |code| format!("{code:#010x}"));
        println!("window-probe identity={label} exit={exit} movie_bytes={bytes}");
        baseline.get_or_insert((code, bytes));
    }
    let (code, bytes) = baseline.unwrap();
    assert!(
        code == Some(0) && bytes > 0,
        "Godot records a movie without a sandbox"
    );
}
