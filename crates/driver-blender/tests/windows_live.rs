#![cfg(target_os = "windows")]
//! Real Blender session through the Windows Driver Host sandbox (AppContainer/LPAC + Job).
//! Mirrors the start of the Linux `live.rs` case: sealed driver, Host-mediated persistent
//! session runner, Host-sealed `blender.exe` from a pinned official release, then a small
//! scene that is rendered with Cycles and saved inside the workspace grant.
use semwright_backend_api::{Context, ProvidedCapability, Provider};
use semwright_driver_host::{DriverProvider, DriverStartupStderrCustody};
use semwright_driver_sdk::{
    ApplicationMatch, DriverInterfaces, DriverMount, DriverResources, DriverToolMount, Manifest,
    Transport, WindowsLpacCapability,
};
use semwright_policy::FilesystemGrant;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

fn harden(path: &Path) {
    restrict_to_owner(path, "(F)");
}

/// Directory variant: the owner ACE is inherited by everything below `path`.
fn harden_tree(path: &Path) {
    restrict_to_owner(path, "(OI)(CI)(F)");
}

fn restrict_to_owner(path: &Path, rights: &str) {
    let user = std::env::var("USERNAME").expect("Windows USERNAME");
    let principal = match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!(r"{domain}\{user}"),
        _ => user,
    };
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(format!("{principal}:{rights}"))
        .status()
        .expect("run icacls");
    assert!(status.success(), "DACL hardening must succeed");
}

// The Host rejects \\?\ extended paths; 8.3 temp spellings are expanded.
fn canonical(path: &Path) -> PathBuf {
    semwright_driver_motion_canvas::security::canonical_path(path).unwrap()
}

fn grant(name: &str, path: &Path, write: bool) -> FilesystemGrant {
    FilesystemGrant {
        name: name.into(),
        path: canonical(path),
        read: true,
        write,
    }
}

fn mount(root: &str, read_only: bool, execute: bool) -> DriverMount {
    DriverMount {
        root: root.into(),
        read_only,
        execute,
    }
}

fn tool(
    root: &str,
    name: &str,
    sha256: String,
    mounts: &[&str],
    dependencies: &[&str],
) -> DriverToolMount {
    DriverToolMount {
        root: root.into(),
        name: name.into(),
        sha256,
        mounts: mounts.iter().map(|value| (*value).into()).collect(),
        system_config: vec![],
        dependencies: dependencies.iter().map(|value| (*value).into()).collect(),
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }
}

fn manifest(executable: PathBuf, runner: &Path, blender: &Path, series: &str) -> Manifest {
    Manifest {
        manifest_version: 1,
        protocol: 8,
        id: "blender".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        publisher: "semwright-tests".into(),
        executable: executable.clone(),
        sha256: digest(&executable),
        application: ApplicationMatch {
            desktop_id: Some("org.blender.Blender".into()),
            process_names: vec!["blender".into()],
            supported_versions: vec![series.into()],
        },
        transport: Transport::StdioV1,
        mounts: vec![
            mount("workspace", false, false),
            // Blender loads its DLLs and bundled Python from the release directory itself.
            mount("blender-runtime", true, true),
            mount("scratch", false, false),
            mount("font-config", true, false),
        ],
        system_config: vec![],
        secrets: vec![],
        tools: vec![
            {
                // Blender runs under the runner's token. Only registryRead is declared: the MLT
                // runner, which starts its tools the same way, fails without it, and Blender
                // parses untrusted files, so it gets no COM activation.
                let mut runner = tool(
                    "blender-session-runner",
                    "blender-session-runner",
                    digest(runner),
                    &["workspace", "blender-runtime", "scratch", "font-config"],
                    &["blender"],
                );
                runner.windows_lpac = vec![WindowsLpacCapability::RegistryRead];
                runner
            },
            tool("blender-executable", "blender", digest(blender), &[], &[]),
        ],
        network: false,
        nvidia_gpu: false,
        loopback_port: None,
        resources: DriverResources {
            open_files: 512,
            processes: 64,
            cpu_seconds: 300,
            operation_cpu_seconds: 0,
            address_space_bytes: 4_294_967_296,
            file_size_bytes: 1_073_741_824,
        },
        request_timeout_ms: 300_000,
        interfaces: DriverInterfaces {
            cooperative_cancellation: true,
            progress: true,
            health: true,
            host_tools: true,
            ..DriverInterfaces::default()
        },
    }
}

async fn call(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    name: &str,
    args: Value,
) -> semwright_types::Result<Value> {
    let capability = caps
        .iter()
        .find(|cap| cap.descriptor.name == name)
        .unwrap_or_else(|| panic!("missing capability {name}"));
    Provider::execute(
        provider,
        &Context {
            session: "blender-windows-live".into(),
            request_id: semwright_types::unique_id(),
            cancellation: CancellationToken::new(),
        },
        &capability.descriptor,
        &args,
    )
    .await
}

async fn must(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    name: &str,
    args: Value,
) -> Value {
    match call(provider, caps, name, args).await {
        Ok(value) => value,
        Err(error) => panic!("{name} failed: {error:?}"),
    }
}

/// Prints the private failure audit the runner keeps in the workspace, if any.
fn native_failures(workspace: &Path) -> String {
    let Ok(entries) = std::fs::read_dir(workspace.join(".semwright-native-failures")) else {
        return "no native failure audit".into();
    };
    let mut report = String::new();
    for entry in entries.flatten() {
        let bytes = std::fs::read(entry.path()).unwrap_or_default();
        report.push_str(&format!(
            "--- {}\n{}\n",
            entry.file_name().to_string_lossy(),
            String::from_utf8_lossy(&bytes)
        ));
    }
    report
}

/// Blender 5.3 compresses the files it saves unless told otherwise.
fn is_blend(bytes: &[u8]) -> bool {
    bytes.starts_with(b"BLENDER") || bytes.starts_with(b"\x28\xb5\x2f\xfd")
}

#[tokio::test]
#[ignore = "requires an official Windows Blender release and the Windows Driver Host sandbox"]
async fn real_blender_session_renders_and_saves_inside_windows_sandbox() {
    if std::env::var_os("SEMWRIGHT_TEST_BLENDER").is_none() {
        return;
    }
    let blender_runtime = PathBuf::from(
        std::env::var_os("SEMWRIGHT_TEST_BLENDER_ROOT")
            .expect("SEMWRIGHT_TEST_BLENDER_ROOT must point to an official Blender release"),
    );
    let blender = blender_runtime.join("blender.exe");
    assert!(blender.is_file(), "the release has blender.exe");
    let series = std::fs::read_dir(&blender_runtime)
        .unwrap()
        .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
        .find(|name| {
            name.split_once('.').is_some_and(|(major, minor)| {
                major.parse::<u64>().is_ok() && minor.parse::<u64>().is_ok()
            })
        })
        .expect("Blender release has a MAJOR.MINOR resource directory");
    let (major, minor) = series.split_once('.').unwrap();
    let (major, minor): (u64, u64) = (major.parse().unwrap(), minor.parse().unwrap());

    let binary = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let fonts = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();

    let executable = binary.path().join("semwright-blender-driver.exe");
    std::fs::copy(
        PathBuf::from(env!("CARGO_BIN_EXE_semwright-blender-driver")),
        &executable,
    )
    .unwrap();
    harden(&executable);
    let runner = binary.path().join("semwright-blender-session-runner.exe");
    std::fs::copy(
        PathBuf::from(env!("CARGO_BIN_EXE_semwright-blender-session-runner")),
        &runner,
    )
    .unwrap();
    harden(&runner);
    // The Host seals typed tools only from executables whose DACL trusts no one else.
    // blender.exe keeps inheriting from the release root, so the sandbox's grant on the
    // runtime mount still reaches it and every DLL the runner's Blender loads.
    harden_tree(&blender_runtime);

    let grants = vec![
        grant("workspace", workspace.path(), true),
        grant("blender-runtime", &blender_runtime, false),
        grant("scratch", scratch.path(), true),
        grant("font-config", fonts.path(), false),
        grant("blender-session-runner", &runner, false),
        grant("blender-executable", &blender, false),
    ];
    let helper = std::env::current_exe().expect("current test executable");
    let selected = manifest(executable.clone(), &runner, &blender, &series);
    let original: std::sync::Arc<[u8]> = serde_json::to_vec(&selected).unwrap().into();
    let startup = DriverStartupStderrCustody::for_manifest(&selected).unwrap();
    let connected = DriverProvider::connect_with_gpu_and_retained_manifest_observed(
        (selected, original),
        state.path(),
        &helper,
        &grants,
        false,
        false,
        (None, startup.clone()),
    )
    .await;
    let provider = match connected {
        Ok(provider) => provider,
        Err(error) => {
            let snapshot = startup.snapshot();
            panic!(
                "Windows Driver Host connection: {error:?}\ndriver stderr: {}\n{:#}",
                String::from_utf8_lossy(snapshot.prefix()),
                snapshot.metadata()
            );
        }
    };
    let caps = Provider::capabilities(provider.as_ref()).await.unwrap();
    assert!(caps.len() >= 80);

    // The first call starts the persistent session; on failure show the runner's private audit.
    let status = match call(&provider, &caps, "driver.blender.status", json!({})).await {
        Ok(status) => status,
        Err(error) => panic!(
            "Blender session did not start: {error:?}\n{}",
            native_failures(workspace.path())
        ),
    };
    println!("status: {status:#}");
    assert_eq!(status["arbitrary_python"], false);

    let summary = match call(
        &provider,
        &caps,
        "driver.blender.introspect.summary",
        json!({}),
    )
    .await
    {
        Ok(summary) => summary,
        Err(error) => panic!(
            "Blender session did not start: {error:?}\n{}",
            native_failures(workspace.path())
        ),
    };
    assert_eq!(summary["version"][0], major);
    assert_eq!(summary["version"][1], minor);
    assert_eq!(summary["arbitrary_python"], false);
    assert!(summary["rna_types"].as_u64().unwrap() > 100);

    must(
        &provider,
        &caps,
        "driver.blender.object.create",
        json!({"name":"SemwrightCube","primitive":"cube","location":[0.0,0.0,0.0]}),
    )
    .await;
    must(
        &provider,
        &caps,
        "driver.blender.render.settings",
        json!({"width":320,"height":180,"engine":"CYCLES","samples":4}),
    )
    .await;
    must(
        &provider,
        &caps,
        "driver.blender.render",
        json!({"path":"windows-preview.png"}),
    )
    .await;
    let still = std::fs::read(workspace.path().join("windows-preview.png")).unwrap();
    assert!(
        still.starts_with(b"\x89PNG\r\n\x1a\n"),
        "render wrote a PNG"
    );
    // Asset loads check the workspace path without following links, which the sandbox cannot
    // resolve; load the render back to prove that path works inside it.
    let image = must(
        &provider,
        &caps,
        "driver.blender.asset.load",
        json!({"root":"images","path":"windows-preview.png","name":"SemwrightWindowsPreview"}),
    )
    .await;
    assert_eq!(image["root"], "images");
    assert_eq!(image["bytes"].as_u64(), Some(still.len() as u64));
    must(
        &provider,
        &caps,
        "driver.blender.file.save",
        json!({"path":"windows-scene.blend"}),
    )
    .await;
    let blend = std::fs::read(workspace.path().join("windows-scene.blend")).unwrap();
    assert!(is_blend(&blend), "save wrote a .blend file");

    // A model read from a private folder, a sequence in a folder of its own, and a video.
    std::fs::write(
        workspace.path().join("plate.obj"),
        "o Plate\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n",
    )
    .unwrap();
    let plate = json!({"path":"plate.obj","collection":"Plate"});
    let plate = must(&provider, &caps, "driver.blender.model.import", plate).await;
    assert_eq!(plate["counts"]["vertices"], 4);
    let film = json!({"folder":"film","frame_start":1,"frame_end":2});
    let film = must(&provider, &caps, "driver.blender.render.animation", film).await;
    assert_eq!(film["pictures"], 2);
    let video = json!({"folder":"film","path":"film.mp4","frame_start":1,"frame_end":2,"fps":24});
    let video = must(&provider, &caps, "driver.blender.render.video", video).await;
    assert_eq!(video["pictures"], 2);

    // Two of these save in no time, and no Blender has the memory to open the file again.
    let still_opens = "driver.blender.file.still_opens";
    let project = json!({"path":"windows-scene.blend"});
    let before = std::fs::read(workspace.path().join("windows-scene.blend")).unwrap();
    let answer = must(&provider, &caps, still_opens, project.clone()).await;
    assert_eq!(answer["still_opens"], "yes");
    must(
        &provider,
        &caps,
        "driver.blender.object.create",
        json!({"name":"SemwrightHeavy","primitive":"cube"}),
    )
    .await;
    for name in ["First", "Second"] {
        let found = must(
            &provider,
            &caps,
            "driver.blender.semantic.objects",
            json!({"root":"objects","query":"SemwrightHeavy"}),
        )
        .await;
        let modifier = must(
            &provider,
            &caps,
            "driver.blender.modifier.add",
            json!({"object_ref":found["items"][0]["ref"],"name":name,"type":"SUBSURF"}),
        )
        .await;
        must(
            &provider,
            &caps,
            "driver.blender.semantic.property.set",
            json!({"ref":modifier["ref"],"property":"levels","value":11}),
        )
        .await;
    }
    let answer = must(&provider, &caps, still_opens, project.clone()).await;
    assert_eq!(answer["still_opens"], "no");
    // Trying it wrote nothing, and this Blender goes on without the heavy part.
    assert_eq!(
        std::fs::read(workspace.path().join("windows-scene.blend")).unwrap(),
        before
    );
    must(
        &provider,
        &caps,
        "driver.blender.object.delete",
        json!({"name":"SemwrightHeavy"}),
    )
    .await;
    let answer = must(&provider, &caps, still_opens, project).await;
    assert_eq!(answer["still_opens"], "yes");

    // Nobody saved these changes, so the session leaves a copy of them when it ends.
    provider.end_user_session("blender-windows-live");
    let recovery = workspace.path().join("semwright-recovery");
    let mut copies = Vec::new();
    for _ in 0..600 {
        copies = std::fs::read_dir(&recovery)
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            // While it is written, the copy has another name.
            .filter(|path| path.to_string_lossy().contains("windows-scene-"))
            .collect();
        if !copies.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let failures = native_failures(workspace.path());
    assert_eq!(copies.len(), 1, "{copies:?}\n{failures}");
    assert!(is_blend(&std::fs::read(&copies[0]).unwrap()));

    if let Some(evidence) = std::env::var_os("SEMWRIGHT_TEST_BLENDER_EVIDENCE") {
        let evidence = PathBuf::from(evidence);
        std::fs::create_dir_all(&evidence).unwrap();
        for name in ["windows-preview.png", "windows-scene.blend"] {
            std::fs::copy(workspace.path().join(name), evidence.join(name)).unwrap();
        }
    }
}
