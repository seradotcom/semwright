//! Two masters made by `av.mux` become one film, through the sandboxed Host. Shared by the Linux
//! and Windows live tests.
use semwright_backend_api::{Context, ProvidedCapability, Provider};
use semwright_driver_host::DriverProvider;
use serde_json::{Value, json};
use std::{path::Path, process::Command, time::Duration};
use tokio_util::sync::CancellationToken;

/// Parts of `frames` pictures each; both are used `repeat` times.
pub struct Film {
    pub width: u64,
    pub height: u64,
    pub frames: u64,
    pub repeat: u64,
}

fn digest(path: &Path) -> String {
    let file = std::fs::File::open(path).unwrap();
    semwright_mlt_video::hash::reader_hash(file, u64::MAX)
        .unwrap()
        .0
}

fn ffmpeg(tool: &Path, args: &[&str], output: &Path) {
    let status = Command::new(tool)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-n"])
        .args(args)
        .arg(output)
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

/// Decoded picture digests in display order.
fn pictures(tool: &Path, file: &Path) -> Vec<String> {
    let output = Command::new(tool)
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(file)
        .args(["-map", "0:v:0", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.rsplit(',').next().unwrap().trim().to_owned())
        .collect()
}

async fn call(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    name: &str,
    args: &Value,
) -> semwright_types::Result<Value> {
    call_as("mlt-video-join-live", provider, caps, name, args).await
}

async fn call_as(
    session: &str,
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    name: &str,
    args: &Value,
) -> semwright_types::Result<Value> {
    let name = format!("driver.mlt-video.{name}");
    let capability = caps
        .iter()
        .find(|cap| cap.descriptor.name == name)
        .unwrap_or_else(|| panic!("missing capability {name}"));
    Provider::execute(
        provider,
        &Context {
            session: session.into(),
            request_id: semwright_types::unique_id(),
            cancellation: CancellationToken::new(),
        },
        &capability.descriptor,
        args,
    )
    .await
}

async fn finish(provider: &DriverProvider, caps: &[ProvidedCapability], job: &Value) -> Value {
    let job = json!({"job": job["job"]});
    loop {
        let status = call(provider, caps, "av.join.status", &job).await.unwrap();
        if status["state"] != "running" {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Start a join as soon as the one before it has ended, without reading that one.
async fn start_when_free(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    request: &Value,
) -> semwright_types::Result<Value> {
    let began = std::time::Instant::now();
    loop {
        match call(provider, caps, "av.join.start", request).await {
            Err(error)
                if error.code == semwright_types::ErrorCode::ResourceExhausted
                    && began.elapsed() < Duration::from_secs(60) =>
            {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            result => return result,
        }
    }
}

pub async fn check(
    provider: &DriverProvider,
    caps: &[ProvidedCapability],
    tool: &Path,
    (media, output): (&Path, &Path),
    film: &Film,
) {
    let samples = film.frames * 1600;
    let mut parts = Vec::new();
    let mut expected = Vec::new();
    for (index, hue) in [0, 120].into_iter().enumerate() {
        let (video, audio) = (format!("join-{index}.mkv"), format!("join-{index}.wav"));
        ffmpeg(
            tool,
            &[
                "-f",
                "lavfi",
                "-i",
                &format!(
                    "testsrc2=s={}x{}:r=30,hue=h={hue},format=yuv420p,setparams=range=tv:\
                     color_primaries=bt709:color_trc=bt709:colorspace=bt709",
                    film.width, film.height
                ),
                "-frames:v",
                &film.frames.to_string(),
                "-c:v",
                "ffv1",
                "-g",
                "1",
            ],
            &media.join(&video),
        );
        wav(tool, 300 + 100 * index as u64, samples, &media.join(&audio));
        let part = format!("join-part-{index}.mp4");
        let muxed = call(
            provider,
            caps,
            "av.mux",
            &json!({
                "video_root":"media","video_path":video,"video_sha256":digest(&media.join(&video)),
                "audio_root":"media","audio_path":audio,"audio_sha256":digest(&media.join(&audio)),
                "width":film.width,"height":film.height,"fps_num":30,"fps_den":1,
                "frame_count":film.frames,"sample_rate":48000,"channels":2,
                "profile":"h264-aac-mp4","output_path":part,"max_bytes":268_435_456
            }),
        )
        .await
        .unwrap_or_else(|error| panic!("av.mux of {part}: {error:?}"));
        expected.push(pictures(tool, &output.join(&part)));
        parts.push(
            json!({"root":"output","path":part,"sha256":muxed["artifact"]["sha256"],
            "frame_count":film.frames}),
        );
    }
    let parts = (0..film.repeat)
        .flat_map(|_| parts.clone())
        .collect::<Vec<_>>();
    let frames = film.frames * parts.len() as u64;
    let audio = media.join("join-film.wav");
    wav(tool, 440, frames * 1600, &audio);
    let request = json!({
        "parts":parts,"audio":{"root":"media","path":"join-film.wav","sha256":digest(&audio)},
        "width":film.width,"height":film.height,"fps_num":30,"fps_den":1,
        "profile":"h264-aac-mp4","output_path":"join-film.mp4","max_bytes":17_179_869_184u64
    });
    let with = |key: &str, value: Value| {
        let mut request = request.clone();
        request[key] = value;
        request
    };

    let began = std::time::Instant::now();
    let started = call(provider, caps, "av.join.start", &request)
        .await
        .unwrap();
    assert_eq!(started["state"], "running");
    assert_eq!(started["frame_count"], frames);
    assert!(started["artifact"].is_null());
    // One join at a time, also for another session.
    for session in ["mlt-video-join-live", "mlt-video-join-other"] {
        let second = call_as(
            session,
            provider,
            caps,
            "av.join.start",
            &with("output_path", json!("join-second.mp4")),
        )
        .await
        .unwrap_err();
        assert_eq!(second.code, semwright_types::ErrorCode::ResourceExhausted);
    }
    let done = finish(provider, caps, &started).await;
    println!(
        "join of {frames} frames took {:?}: {done:#}",
        began.elapsed()
    );
    assert_eq!(done["state"], "succeeded", "{done:#}");
    let joined = output.join("join-film.mp4");
    assert_eq!(done["artifact"]["sha256"], digest(&joined));
    assert_eq!(done["audio_sample_frames"], frames * 1600);
    assert_eq!(done["media"]["frames"], frames);
    if frames < 2000 {
        let expected = vec![expected.concat(); film.repeat as usize].concat();
        assert_eq!(pictures(tool, &joined), expected);
    }
    let report: Value = serde_json::from_slice(
        &std::fs::read(output.join("join-film.mp4.join-report.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["video_packets_equal_to_parts"], true);
    assert_eq!(report["parts"][1]["first_frame"], film.frames);

    // The film exists now, so a second attempt fails and leaves it as it was.
    let again = call(provider, caps, "av.join.start", &request).await;
    assert_eq!(
        again.unwrap_err().code,
        semwright_types::ErrorCode::Conflict
    );
    let stale = with(
        "audio",
        json!({"root":"media","path":"join-film.wav","sha256":"0".repeat(64)}),
    );
    let mut stale = stale;
    stale["output_path"] = json!("join-stale.mp4");
    let unread = call(provider, caps, "av.join.start", &stale).await.unwrap();

    // A directory that was there before is refused at the start and keeps its contents.
    for (index, directory) in ["join-inputs", "join-work"].into_iter().enumerate() {
        let name = format!("join-taken-{index}.mp4");
        let taken = output.join(format!("{name}.{directory}"));
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("notes.txt"), "keep").unwrap();
        let refused = start_when_free(provider, caps, &with("output_path", json!(name)))
            .await
            .unwrap_err();
        assert_eq!(refused.code, semwright_types::ErrorCode::Conflict);
        assert_eq!(
            std::fs::read_to_string(taken.join("notes.txt")).unwrap(),
            "keep"
        );
        assert!(
            !output
                .join(format!("{name}.join-host.stdin.original.bin"))
                .exists()
        );
    }

    // Nobody read the failed join above, and it did not block the next one.
    let started = start_when_free(
        provider,
        caps,
        &with("output_path", json!("join-stopped.mp4")),
    )
    .await
    .unwrap();
    let failed = finish(provider, caps, &unread).await;
    assert_eq!(failed["state"], "failed", "{failed:#}");
    assert_eq!(failed["error"]["code"], "StaleReference");
    call(
        provider,
        caps,
        "av.join.cancel",
        &json!({"job":started["job"]}),
    )
    .await
    .unwrap();
    let stopped = finish(provider, caps, &started).await;
    assert_eq!(stopped["state"], "cancelled", "{stopped:#}");
    for name in ["join-film", "join-stale", "join-stopped"] {
        for directory in ["join-inputs", "join-work"] {
            let path = output.join(format!("{name}.mp4.{directory}"));
            assert!(!path.exists(), "{} was left behind", path.display());
        }
    }
    assert!(!output.join("join-stale.mp4").exists());
    assert!(!output.join("join-stopped.mp4").exists());
    assert_eq!(done["artifact"]["sha256"], digest(&joined));
}

fn wav(tool: &Path, tone: u64, samples: u64, path: &Path) {
    ffmpeg(
        tool,
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency={tone}:sample_rate=48000"),
            "-af",
            &format!("aformat=channel_layouts=stereo,atrim=end_sample={samples}"),
            "-c:a",
            "pcm_s16le",
        ],
        path,
    );
}
