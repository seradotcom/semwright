#![cfg(target_os = "linux")]
use semwright_backend_api::Provider;
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_driver_host::DriverProvider;
use semwright_driver_sdk::{
    ApplicationMatch, DriverInterfaces, DriverMount, DriverResources, DriverToolMount, Manifest,
    Transport,
};
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig};
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, unique_id};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;
fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(fs::read(path).unwrap()))
}
fn required_path(name: &str) -> PathBuf {
    let path = PathBuf::from(
        std::env::var_os(name).unwrap_or_else(|| panic!("required native prerequisite: {name}")),
    );
    assert!(path.is_file(), "native prerequisite is not a file: {name}");
    path.canonicalize().unwrap()
}
fn wav(path: &Path, frames: u32, sample_rate: u32) {
    let channels = 1u16;
    let bits = 16u16;
    let data_bytes = frames * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for frame in 0..frames {
        let phase = 2.0 * std::f64::consts::PI * 997.0 * frame as f64 / sample_rate as f64;
        let sample = (phase.sin() * 0.25 * 32767.0).round() as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(path, out).unwrap();
}
fn stereo_impulse_wav(path: &Path, frames: u32, sample_rate: u32, impulse_frame: u32) {
    let channels = 2u16;
    let bits = 16u16;
    let block_align = channels * (bits / 8);
    let data_bytes = frames * u32::from(block_align);
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for frame in 0..frames {
        let sample = if frame == impulse_frame { i16::MAX } else { 0 };
        out.extend_from_slice(&sample.to_le_bytes());
        out.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(path, out).unwrap();
}
async fn call(broker: &Arc<Broker>, command: &str, args: Value) -> Envelope {
    broker
        .clone()
        .execute(
            "audio-analysis-host".into(),
            unique_id(),
            ExecuteRequest {
                command: format!("driver.audio-analysis.{command}"),
                args,
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await
}
#[tokio::test]
#[ignore = "requires real libebur128 helper and Driver Host sandbox on a disposable Linux runner"]
async fn replacement_profile_uses_host_owned_meter_snapshots() {
    let sandbox = required_path("SEMWRIGHT_TEST_SANDBOX_HELPER");
    let meter_source = required_path("SEMWRIGHT_TEST_AUDIO_METER");
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    for dir in ["binary", "state", "input"] {
        fs::create_dir(root.path().join(dir)).unwrap();
        fs::set_permissions(root.path().join(dir), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let executable = root.path().join("binary/alignment-driver");
    let meter = root.path().join("binary/audio-meter");
    let snapshot = root.path().join("binary/audio-meter-snapshot");
    fs::copy(
        env!("CARGO_BIN_EXE_semwright-audio-alignment-driver"),
        &executable,
    )
    .unwrap();
    fs::copy(
        env!("CARGO_BIN_EXE_semwright-audio-meter-snapshot"),
        &snapshot,
    )
    .unwrap();
    fs::copy(meter_source, &meter).unwrap();
    for file in [&executable, &meter, &snapshot] {
        fs::set_permissions(file, fs::Permissions::from_mode(0o500)).unwrap();
    }
    let input = root.path().join("input");
    let signal = input.join("tone.wav");
    wav(&signal, 192_000, 48_000);
    fs::set_permissions(&signal, fs::Permissions::from_mode(0o400)).unwrap();
    let expected = digest(&signal);
    // This fixture grants the two meter tools only. It does not admit alignment.
    let manifest = Manifest {
        manifest_version: 1,
        protocol: 7,
        id: "audio-analysis".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        publisher: "semwright-native-tests".into(),
        executable: executable.clone(),
        sha256: digest(&executable),
        application: ApplicationMatch {
            desktop_id: None,
            process_names: vec!["audio-meter".into()],
            supported_versions: vec!["libebur128-1.2.6".into()],
        },
        transport: Transport::StdioV1,
        mounts: vec![DriverMount {
            root: "analysis-input".into(),
            read_only: true,
            execute: false,
        }],
        system_config: vec![],
        secrets: vec![],
        tools: vec![
            DriverToolMount {
                root: "audio-meter-tool".into(),
                name: "audio-meter".into(),
                sha256: digest(&meter),
                mounts: vec![],
                system_config: vec![],
                dependencies: vec![],
                nvidia_gpu: false,
                resources: None,
                windows_capabilities: vec![],
            },
            DriverToolMount {
                root: "audio-meter-snapshot-tool".into(),
                name: "audio-meter-snapshot".into(),
                sha256: digest(&snapshot),
                mounts: vec!["analysis-input".into()],
                system_config: vec![],
                dependencies: vec!["audio-meter".into()],
                nvidia_gpu: false,
                resources: None,
                windows_capabilities: vec![],
            },
        ],
        network: false,
        nvidia_gpu: false,
        loopback_port: None,
        resources: DriverResources {
            open_files: 256,
            processes: 16,
            cpu_seconds: 300,
            operation_cpu_seconds: 0,
            address_space_bytes: 4_294_967_296,
            file_size_bytes: 536_870_912,
        },
        request_timeout_ms: 185_000,
        interfaces: DriverInterfaces {
            cooperative_cancellation: true,
            health: true,
            host_tools: true,
            ..Default::default()
        },
    };
    let grants = vec![
        FilesystemGrant {
            name: "analysis-input".into(),
            path: input.clone(),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "audio-meter-tool".into(),
            path: meter,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "audio-meter-snapshot-tool".into(),
            path: snapshot,
            read: true,
            write: false,
        },
    ];
    let provider = DriverProvider::connect(
        manifest,
        &root.path().join("state"),
        &sandbox,
        &grants,
        false,
    )
    .await
    .unwrap();
    let audit = Audit::open(&root.path().join("audit"), 65536, 2).unwrap();
    let broker = Broker::new(
        Policy::new(PolicyConfig {
            allow: ["driver:audio-analysis".into()].into(),
            ..Default::default()
        })
        .unwrap(),
        vec![],
        audit,
        Arc::new(NoApprover),
        None,
        json!({}),
        false,
    )
    .unwrap();
    broker.mount_provider(provider.clone()).await.unwrap();
    let doctor = call(&broker, "doctor", json!({})).await;
    assert!(doctor.ok, "{doctor:?}");
    let doctor_value = doctor.data.unwrap();
    assert_eq!(doctor_value["runtime_available"], true);
    assert_eq!(doctor_value["meter_version"], "1.2.6");
    let measured = call(
        &broker,
        "artifact.measure",
        json!({"file_name":"tone.wav","expected_sha256":expected,"layout":"mono"}),
    )
    .await;
    assert!(measured.ok, "{measured:?}");
    let value = measured.data.unwrap();
    assert_eq!(value["artifact"]["sha256"], digest(&signal));
    assert_eq!(value["loudness"]["method"], "libebur128");
    assert_eq!(value["loudness"]["version"], "1.2.6");
    assert_eq!(value["loudness"]["frames"], 192_000);
    assert_eq!(value["loudness"]["sample_rate"], 48_000);
    assert_eq!(value["loudness"]["channels"], 1);
    assert_eq!(value["pcm_statistics"]["frames"], 192_000);
    assert_eq!(digest(&signal), expected);
    let sample_peak = value["pcm_statistics"]["peak_millidbfs"].as_i64().unwrap();
    assert!((-12_200..=-11_800).contains(&sample_peak), "{sample_peak}");
    let integrated = value["loudness"]["integrated_lufs_milli"].as_i64().unwrap();
    assert!((-16_500..=-14_500).contains(&integrated), "{integrated}");
    let substituted = call(
        &broker,
        "artifact.measure",
        json!({"file_name":"tone.wav","expected_sha256":"0".repeat(64),"layout":"mono"}),
    )
    .await;
    assert!(!substituted.ok);
    assert_eq!(substituted.error.unwrap().code, ErrorCode::Conflict);
    // A second real tool call must get a fresh sealed dependency and private snapshot.
    let impulse = input.join("impulse-stereo.wav");
    stereo_impulse_wav(&impulse, 96_000, 48_000, 48_000);
    fs::set_permissions(&impulse, fs::Permissions::from_mode(0o400)).unwrap();
    let impulse_sha = digest(&impulse);
    let impulse_measured = call(
        &broker,
        "artifact.measure",
        json!({
            "file_name":"impulse-stereo.wav", "expected_sha256":impulse_sha, "layout":"stereo"
        }),
    )
    .await;
    assert!(impulse_measured.ok, "{impulse_measured:?}");
    let impulse_value = impulse_measured.data.unwrap();
    assert_eq!(impulse_value["artifact"]["sha256"], digest(&impulse));
    assert_eq!(impulse_value["loudness"]["frames"], 96_000);
    assert_eq!(impulse_value["loudness"]["sample_rate"], 48_000);
    assert_eq!(impulse_value["loudness"]["channels"], 2);
    assert_eq!(impulse_value["loudness"]["layout"], "stereo");
    assert!(impulse_value["loudness"]["momentary_lufs_milli"].is_null());
    assert_eq!(
        impulse_value["loudness"]["unknown_reason"],
        "one_or_more_windows_have_insufficient_frames"
    );
    assert_eq!(impulse_value["pcm_statistics"]["frames"], 96_000);
    assert_eq!(
        impulse_value["pcm_statistics"]["channels"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    // No shared writable mount or private driver path was delegated to either tool.
    let mut input_names = fs::read_dir(&input)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    input_names.sort();
    assert_eq!(
        input_names,
        ["impulse-stereo.wav".to_owned(), "tone.wav".to_owned()]
    );
    Provider::shutdown(provider.as_ref()).await.unwrap();
    let evidence = PathBuf::from("verification/audio/analysis-host-snapshot.json");
    fs::create_dir_all(evidence.parent().unwrap()).unwrap();
    fs::write(
        evidence,
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "route": "broker-driver-host-fixed-snapshot-exec-sealed-libebur128",
            "source_sha256": expected, "impulse_sha256": impulse_sha,
            "native_measurements": [value, impulse_value],
            "digest_substitution_denied": true, "shared_writable_mounts": 0,
            "profile_operation_cpu_seconds": 0,
            "legacy_aggregate_operation_cpu_equivalence": false,
            "alignment_executed": false, "profile_admitted": false, "human_acceptance": false
        }))
        .unwrap(),
    )
    .unwrap();
}
