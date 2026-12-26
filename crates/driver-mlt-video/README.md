# Semwright MLT video driver

This persistent Driver SDK provider for Linux and Windows exposes 76 bounded capabilities for offline
video-project inspection, semantic timeline editing, safe save-as publication, render planning
and owned render jobs. It uses the normal `driver:mlt-video` policy scope and never accepts an
executable, shell command, environment or raw XML operation from capability arguments.

Deep mutation is supported only for the normalized MLT representation generated and validated
by this driver. Arbitrary Kdenlive and Shotcut documents are parsed conservatively and remain
read-only except for the explicitly documented metadata-risk surface. The original document is
never overwritten.

Timeline semantics are shared through `semwright-video-domain`, not defined by MLT XML. Before
a supported mutation is serialized, this driver projects the native project into the shared
model and runs the same edit through the backend-neutral engine. The projected MLT result,
created/affected identities and durations must match exactly or the operation fails closed.
Native XML bindings, service metadata and Kdenlive/Shotcut round-trip state remain private to
this driver.

Render planning follows the same boundary. Native encoder/runtime details such as `libx264`,
`melt`, service discovery, process supervision and output publication stay here, while the
driver projects each curated native render profile into the shared `RenderPreset` contract
(for example `libx264` becomes semantic `h264`). `render.plan` validates a shared
`RenderIntent` against the projected project before native preflight, so a future video backend
can share export intent without emulating MLT.

The production binary uses `semwright-driver-sdk`; `fake-melt` is compiled only with the
`test-tools` feature. Production runtime execution is protocol-v7 Host-managed: the manifest
declares a read-only executable `mlt-runtime` bundle, writable `scratch`, the SHA-pinned
`mlt-runner` tool, and separately pinned `melt`/`ffprobe`/`ffmpeg` dependencies. The driver does not
discover installation paths or read a private runtime manifest. Project/media roots stay
read-only, scratch is disposable, and the output root is the only published writable surface.

When launched by `DriverProvider`, discovery, media probing and curated renders execute through
the generic Host runtime-tool boundary. Driver Host owns the nested Bubblewrap + Landlock child,
tool dependency materialization, session-bound detached render jobs, cancellation, timeout and
process-tree containment. The MLT runner accepts only fixed `discover`, `probe`, `render` and `av-operation`
operations; it verifies runtime entrypoints remain inside the delegated bundle and match the exact
Host-sealed tool bytes before execution. Legacy `Runtime` construction remains available only to
internal library fixtures/direct-mode tests, not to the production driver entrypoint.

Render staging bounds each `avformat` decoder to one thread in the disposable
native XML, including independent clip clones and audio producers. This avoids
decoder thread proliferation under the existing memory limit. Saved project XML,
timeline clocks, consumer codec settings and strict output validation stay
unchanged. `render.start` allows up to 120 seconds for synchronous staging before
returning the owned render job; native render deadlines remain separate.

The outer render tool has a 300-second budget matching the driver's declared
300 CPU seconds. Host also derives the inherited CPU ceiling from that tool
deadline: a shorter 150-second outer budget could kill a two-thread render
before its independent native wall deadline. The native media operation has a
180-second wall deadline so a full two-thread 1080p master has time to finish
without exceeding the declared 300 CPU seconds. The CPU ceiling,
native wall deadline, filesystem grants and output validation remain bounded.

The runner retains a bounded local render receipt binding the staged XML digest,
argv, exit status and captured log bytes. A media-validation failure can publish
a unique `.native-failure-<job>.json` sibling inside the existing output grant,
with the expected and observed frame clocks. These receipts are limited to
64 KiB, created exclusively, and never turn a failed output into a video artifact.
Raw logs remain outside public job snapshots and audit messages.

```sh
cargo test -p semwright-mlt-video-driver --all-features
cargo clippy -p semwright-mlt-video-driver --all-targets --all-features -- -D warnings
```

The repository test suite covers unit, property, differential-domain, round-trip, process,
protocol and security cases. Hosted native CI also launches the binary through the real Semwright
DriverProvider and sandbox. Those gates do not certify native round trips through real Kdenlive or
Shotcut, which remain explicit release evidence gaps.

## Shared video-domain contract

The driver now implements the shared backend projection contract in `src/domain.rs`.
Mutation preflight and format-level support reporting consume the resulting `BackendContract`;
the older adapter support methods remain the single native source of truth used to construct that
contract.

Native/application warnings no longer enter the portable semantic `Project`. They are emitted as
structured `ProjectionReport` losses, alongside read-only losses for opaque native assets,
tracks, effects, sequences and transitions. This keeps MLT round-trip metadata in the MLT layer
while preserving an adapter-neutral semantic core for future video backends.

The closed AV operation implements `frames.encode`, `av.mux` and `sync.probe`
through the Host. It retains the composition owner's frame/media digests,
bounded staging, native decoder checks and safe output publication. The runner
receives project/media roots read-only and the output root writable through typed
Host arguments. It never accepts arbitrary executables, environment or shell
commands. Compatibility fixture `Runtime` paths do not select production tools.

The typed `av.mux` final-master path consumes exactly two original SHA-pinned,
sealed sources (video-only FFV1 and 48 kHz stereo WAV) directly through the
existing Host-pinned FFmpeg process supervisor. MLT's `avformat` audio timeline
previously lost the right-channel tail on a 52,800-sample original WAV.
The source is encoded without `-shortest`, silence insertion, cropping,
or caller-selected filters. The original native MLT project XML is retained
as an audited plan, NOT claimed as the executable input. The actually
consumed FFV1 is the visual source binding, and the original-process receipt
captures effective FFmpeg argv, stdout, stderr, exit and one-shot custody.
Complete observed color/PTS/decoded RGBA, input hashes, process/Host limits,
cancellation and no-clobber publication remain mandatory. All other MLT
renders still execute their native MLT graphs. Downstream owner-native
acceptance on original distinct-channel media is separate from Host CI.



## Long films in parts

A single render has a deadline, so a long film is made in parts. Render, review and `av.mux` each
part, then join them:

1. `av.join.start` takes 2 to 240 parts in order, one 48 kHz stereo WAV for the whole film and the
   output path. It returns a job at once.
2. `av.join.status` reads the job. `av.join.cancel` stops it and removes its temporary files.

The joined film can last one hour, with at most 216,000 frames (60 per second), and can take 16 GiB.
The parts must have the same size, frame rate and encoder settings, which is true for masters that
`av.mux` made with the same request values and program version. The WAV must end inside the last
frame, the same rule as `av.mux`.

The video is not encoded again, so the time to join does not depend on how detailed the pictures
are, only on their bytes. The audio of the parts is left out and the WAV is encoded once, so there is
no audio seam between parts. Before the film is published, the driver compares the digest, order and
time of every video packet with its part and decodes all of the audio. If anything differs, nothing
is published. `<output>.join-report.json` lists the parts, where each one starts and what was checked.
The report does not repeat the review of the pictures: that belongs to each part.

A join works in the background for up to one hour, one at a time. It copies its sources beside the
output first, so the output folder needs free space for the sources and twice the film; the request
fails before copying when there is less. The example manifest gives `mlt-runner` a larger file size
and more CPU time for this. With the smaller limits of an older manifest, joins still work up to
1 GiB for the film and for its audio. These are the Host's outer limits for every command that runs
through `mlt-runner`; the programs that the other commands start keep their own smaller limits.

The temporary directories are `<output>.join-inputs` and `<output>.join-work`. A join is refused when
one of them already exists. If the driver itself stops during a join they stay there, with up to two
copies of the film: delete them by hand and join again with another output path. A job can be read
only by the session that started it. If that session is gone, the next join can start when the time
limit of the old one has passed.

## Explicit video-only lossless FFV1 for downstream native A/V mux

The existing `lossless` render profile remains **FFV1 + PCM s16le audio**.
The separate, opt-in `lossless-video-only` profile produces Matroska FFV1
**without any audio stream**, even if the semantic MLT timeline has an audio
track. This supports the separately authorized `driver.mlt-video.av.mux`,
which demands video-only material plus a distinct measured 48 kHz stereo WAV.

This is not a generic encoder override. The profile is selectable only
through the existing typed `render.plan` → `render.start` →
`render.status` → `render.result` Broker/Driver Host path. The pinned
MLT `avformat` consumer receives `an=1` rather than a silent PCM track;
capabilities cannot supply an executable, shell command, arbitrary filter,
encoder flags or external output root.

The confined native render validates that exactly one FFV1 video stream and
**no audio** is present, matches source geometry and bounded duration, and
then **independently decodes and counts every frame** using a pinned FFprobe
`-count_frames` operation inside the existing Host sandbox. A missing
Matroska header `nb_frames` is not treated as success. The exact counted
value must equal the project plan (1–36,000 frames). This check runs
*before* existing exclusive/no-overwrite owner-root publication, preserving
artifact SHA-256, cancellation limits and source revision authority.

The original `lossless`, H.264/AAC and `audio-wav` profiles are unchanged.
A video-only intermediate is not an H.264/AAC master, voice quality verdict
or human acceptance.

Linux Host/MLT E2E exercises both the original lossless and the new
video-only profile on the **same 50-frame semantic timeline** (which includes
an audio source). It also runs independent host FFprobe on the new output,
requiring exactly one FFV1 video stream and 50 decoded frames. Rust unit
tests reject forged profiles, unexpected PCM/audio, wrong frame counts,
codec substitutions, malformed decoder output and out-of-budget metadata.
