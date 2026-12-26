//! Join reviewed delivery parts into one long film.
//!
//! A long film is rendered and reviewed in parts, because every render has a deadline. The parts
//! are H.264 masters made by `av.mux`. Their video packets are copied, never encoded again, and one
//! 48 kHz stereo WAV becomes the audio of the whole film, so there is no audio seam between parts.
//! Nothing is published until every packet of the result has been compared with its part.
use crate::{
    Error, Result,
    fs::{Artifact, PrivateDir, Root},
    hash::{Sha256, valid_digest},
    jobs::{MAX_ARTIFACT_BYTES, State},
    json::{Value, array, obj},
    runtime::{MediaInfo, Runtime},
    time::FrameRate,
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{Read, Write},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};

pub const START: &str = "driver.mlt-video.av.join.start";
pub const STATUS: &str = "driver.mlt-video.av.join.status";
pub const CANCEL: &str = "driver.mlt-video.av.join.cancel";
/// Wall time of one join, for slow computers and heavy pictures.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(3600);
/// Largest joined film, and largest sum of its parts. The Host file-size limit still applies.
pub const MAX_JOIN_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// One hour of 48 kHz stereo audio takes 691 MB with 16-bit samples and 1.4 GB with 32-bit samples.
pub const MAX_AUDIO_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_PARTS: usize = 240;
pub const MAX_PART_FRAMES: u64 = 36_000;
pub const MAX_SECONDS: u64 = 3600;
pub const MAX_FRAMES: u64 = 216_000;

const SAMPLE_RATE: u32 = 48_000;
const AAC_FRAME: u64 = 1024;
const PARTS_PER_PROCESS: usize = 10;
const PROCESS_RECORD_LIMIT: usize = 2 * 1024 * 1024;
/// Bytes of one packet line, with room for longer numbers.
const PACKET_LINE: u64 = 160;
/// Leave time to publish and to report before the Host ends the job.
const PUBLISH_RESERVE: Duration = Duration::from_secs(300);
const JOINED: &str = "joined.mp4";
const LIST: &str = "parts.ffconcat";
const AUDIO: &str = "audio.wav";

#[derive(Clone, Debug)]
pub struct Part {
    root: String,
    path: String,
    sha256: String,
    frames: u64,
}

#[derive(Clone, Debug)]
pub struct JoinRequest {
    parts: Vec<Part>,
    audio_root: String,
    audio_path: String,
    audio_sha256: String,
    width: u32,
    height: u32,
    rate: FrameRate,
    frames: u64,
    pub output_path: String,
    max_bytes: u64,
}

fn source(value: &Value, what: &str) -> Result<(String, String, String)> {
    let (root, path, sha256) = (value.str("root")?, value.str("path")?, value.str("sha256")?);
    if !matches!(root, "project" | "media" | "output") {
        return Err(Error::new(
            "PermissionDenied",
            format!("{what} root is not owner-granted"),
        ));
    }
    crate::fs::validate_relative(path)?;
    if !valid_digest(sha256) {
        return Err(Error::invalid(format!("{what} SHA-256 is malformed")));
    }
    Ok((root.into(), path.into(), sha256.into()))
}

fn u32_field(value: &Value, key: &str) -> Result<u32> {
    u32::try_from(value.uint(key)?).map_err(|_| Error::limit(format!("Join {key}")))
}

impl JoinRequest {
    pub fn parse(value: &Value) -> Result<Self> {
        const FIELDS: [&str; 9] = [
            "parts",
            "audio",
            "width",
            "height",
            "fps_num",
            "fps_den",
            "profile",
            "output_path",
            "max_bytes",
        ];
        value.strict(&FIELDS, &FIELDS)?;
        let rate = FrameRate::new(u32_field(value, "fps_num")?, u32_field(value, "fps_den")?)?;
        if u64::from(rate.num) > 240 * u64::from(rate.den) {
            return Err(Error::limit(
                "Joined films have at most 240 frames per second",
            ));
        }
        let values = value.get("parts")?.as_array()?;
        if !(2..=MAX_PARTS).contains(&values.len()) {
            return Err(Error::limit(format!("A join takes 2 to {MAX_PARTS} parts")));
        }
        let mut parts = Vec::with_capacity(values.len());
        let mut frames = 0u64;
        for part in values {
            const FIELDS: [&str; 4] = ["root", "path", "sha256", "frame_count"];
            part.strict(&FIELDS, &FIELDS)?;
            let (root, path, sha256) = source(part, "Part")?;
            let count = part.uint("frame_count")?;
            if !(1..=MAX_PART_FRAMES).contains(&count) {
                return Err(Error::limit("Part frame count"));
            }
            frames += count;
            parts.push(Part {
                root,
                path,
                sha256,
                frames: count,
            });
        }
        if frames > MAX_FRAMES || frames * u64::from(rate.den) > MAX_SECONDS * u64::from(rate.num) {
            return Err(Error::limit(format!(
                "A joined film lasts at most one hour and {MAX_FRAMES} frames"
            )));
        }
        let audio = value.get("audio")?;
        audio.strict(&["root", "path", "sha256"], &["root", "path", "sha256"])?;
        let (audio_root, audio_path, audio_sha256) = source(audio, "Audio")?;
        if value.str("profile")? != "h264-aac-mp4" {
            return Err(Error::unsupported(
                "Joined films use only the h264-aac-mp4 profile",
            ));
        }
        let output_path = value.str("output_path")?;
        crate::fs::validate_relative(output_path)?;
        if !output_path.ends_with(".mp4") {
            return Err(Error::invalid("A joined film must use .mp4"));
        }
        let max_bytes = value.uint("max_bytes")?;
        if !(1..=MAX_JOIN_BYTES).contains(&max_bytes) {
            return Err(Error::limit("Joined film byte budget"));
        }
        Ok(Self {
            parts,
            audio_root,
            audio_path,
            audio_sha256,
            width: u32_field(value, "width")?,
            height: u32_field(value, "height")?,
            rate,
            frames,
            output_path: output_path.into(),
            max_bytes,
        })
    }

    pub fn parts(&self) -> usize {
        self.parts.len()
    }
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The same rule as `av.mux`: the audio ends inside the last frame of the film.
    fn audio_matches(&self, samples: u64) -> bool {
        let scaled = u128::from(samples) * u128::from(self.rate.num);
        scaled.div_ceil(u128::from(SAMPLE_RATE) * u128::from(self.rate.den))
            == u128::from(self.frames)
    }

    /// Upper estimate of the joined size: the parts, 192 kbit/s of audio and the MP4 index.
    fn estimated_bytes(&self, parts: u64) -> u64 {
        let seconds = (self.frames * u64::from(self.rate.den)).div_ceil(u64::from(self.rate.num));
        parts + seconds * 30_000 + self.frames * 64 + 65_536
    }
}

/// State of one join, in the shape its three commands share.
#[derive(Clone, Debug)]
pub struct JoinSnapshot {
    pub job: String,
    pub output: String,
    pub parts: usize,
    pub frames: u64,
    pub state: State,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    pub result: Option<JoinResult>,
    pub error: Option<Error>,
    pub cancellation_requested: bool,
}
#[derive(Clone, Debug)]
pub struct JoinResult {
    pub artifact: Value,
    pub report: Value,
    pub media: Value,
    pub audio_sample_frames: Value,
}
impl JoinResult {
    /// Take the result out of the document that the runner returned.
    pub fn from_document(value: &Value) -> Result<Self> {
        if value.str("state")? != State::Succeeded.name() {
            return Err(Error::invalid("Join runner returned an unfinished result"));
        }
        Ok(Self {
            artifact: value.get("artifact")?.clone(),
            report: value.get("report")?.clone(),
            media: value.get("media")?.clone(),
            audio_sample_frames: value.get("audio_sample_frames")?.clone(),
        })
    }
}
impl JoinSnapshot {
    pub fn json(&self) -> Value {
        let result = |pick: fn(&JoinResult) -> &Value| {
            self.result
                .as_ref()
                .map_or(Value::Null, |result| pick(result).clone())
        };
        obj([
            ("job", self.job.clone().into()),
            ("output", self.output.clone().into()),
            ("part_count", (self.parts as u64).into()),
            ("frame_count", self.frames.into()),
            ("state", self.state.name().into()),
            ("created_at_ms", self.created_at.into()),
            (
                "completed_at_ms",
                self.completed_at.map_or(Value::Null, Into::into),
            ),
            ("artifact", result(|value| &value.artifact)),
            ("report", result(|value| &value.report)),
            ("media", result(|value| &value.media)),
            (
                "audio_sample_frames",
                result(|value| &value.audio_sample_frames),
            ),
            (
                "error",
                self.error.as_ref().map_or(Value::Null, Error::json),
            ),
            ("cancellation_requested", self.cancellation_requested.into()),
        ])
    }
}

/// The two temporary directories of a join, beside its output.
pub fn workspace_paths(output_path: &str) -> [String; 2] {
    [
        format!("{output_path}.join-inputs"),
        format!("{output_path}.join-work"),
    ]
}

/// Refuse a join whose temporary directories exist before it starts. Cleaning up after a stopped
/// join removes them, so they must not be somebody else's.
pub fn require_vacant_workspaces(output: &Root, output_path: &str) -> Result<()> {
    for path in workspace_paths(output_path) {
        output.require_vacant(&path)?;
    }
    Ok(())
}

/// Remove what a stopped join left behind. The caller knows that its process has ended and that
/// `require_vacant_workspaces` passed before it started.
pub fn discard_workspaces(output: &Root, output_path: &str) -> Result<()> {
    for path in workspace_paths(output_path) {
        output.discard_private_directory(&path)?;
    }
    Ok(())
}

/// One packet, as FFmpeg's `framehash` muxer writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Packet {
    dts: i64,
    pts: i64,
    bytes: u64,
    sha256: String,
}
/// The packets of one H.264 stream and the stream facts that must be equal in every part.
#[derive(Debug)]
struct PacketTable {
    /// Codec, picture size, pixel shape and the digest of the decoder configuration. That
    /// configuration holds the H.264 profile, pixel format and colors.
    stream: BTreeMap<String, String>,
    packets: Vec<Packet>,
}

impl PacketTable {
    fn parse(text: &str) -> Result<Self> {
        let bad = || Error::new("BackendFailed", "FFmpeg returned an unreadable packet list");
        let mut stream = BTreeMap::new();
        let mut packets = Vec::new();
        for line in text.lines() {
            if let Some(header) = line.strip_prefix('#') {
                let Some((name, value)) = header.split_once(':') else {
                    // `#extradata 0,  <bytes>, <digest>`
                    if let Some(value) = header.strip_prefix("extradata 0,") {
                        stream.insert("extradata 0".into(), value.trim().into());
                    }
                    continue;
                };
                if matches!(
                    name,
                    "hash" | "extradata 0" | "tb 0" | "codec_id 0" | "dimensions 0" | "sar 0"
                ) {
                    stream.insert(name.into(), value.trim().into());
                }
                continue;
            }
            let mut fields = line.split(',').map(str::trim);
            let mut next = || fields.next().ok_or_else(bad);
            if next()? != "0" {
                return Err(bad());
            }
            let dts = next()?.parse().map_err(|_| bad())?;
            let pts = next()?.parse().map_err(|_| bad())?;
            next()?;
            let bytes = next()?.parse().map_err(|_| bad())?;
            let sha256 = next()?;
            if !valid_digest(sha256) {
                return Err(bad());
            }
            packets.push(Packet {
                dts,
                pts,
                bytes,
                sha256: sha256.into(),
            });
        }
        if stream.get("hash").map(String::as_str) != Some("SHA256") {
            return Err(bad());
        }
        Ok(Self { stream, packets })
    }

    /// Clock ticks per second and per frame.
    fn clock(&self, rate: FrameRate) -> Result<(u64, u64)> {
        let mismatch = || Error::new("Conflict", "the clock does not hold the frame rate exactly");
        let ticks: u64 = self
            .stream
            .get("tb 0")
            .and_then(|value| value.strip_prefix("1/"))
            .and_then(|value| value.parse().ok())
            .filter(|ticks| (1..=1_000_000_000u64).contains(ticks))
            .ok_or_else(mismatch)?;
        let scaled = ticks * u64::from(rate.den);
        if !scaled.is_multiple_of(u64::from(rate.num)) {
            return Err(mismatch());
        }
        Ok((ticks, scaled / u64::from(rate.num)))
    }

    /// Require exactly one packet per frame, with the first frame first. Return how many frames
    /// decoding runs ahead of display.
    fn check_part(&self, part: &Part, request: &JoinRequest, step: u64) -> Result<u64> {
        let conflict = |message: &str| Err(Error::new("Conflict", message));
        if self.stream.get("codec_id 0").map(String::as_str) != Some("h264") {
            return conflict("the video is not H.264");
        }
        if !self
            .stream
            .get("extradata 0")
            .is_some_and(|value| value.len() > 64)
        {
            return conflict("the H.264 configuration is missing");
        }
        if self.stream.get("dimensions 0") != Some(&format!("{}x{}", request.width, request.height))
        {
            return conflict("the picture size differs from the request");
        }
        if self.packets.len() as u64 != part.frames {
            return conflict("the frame count differs from the request");
        }
        let step = step as i64;
        let mut seen = vec![false; self.packets.len()];
        for packet in &self.packets {
            let frame = packet.pts / step;
            let slot = usize::try_from(frame)
                .ok()
                .filter(|_| packet.pts % step == 0)
                .and_then(|index| seen.get_mut(index));
            match slot {
                Some(slot) if !*slot => *slot = true,
                _ => return conflict("the frame times are not continuous"),
            }
        }
        let Some(first) = self.packets.first() else {
            return conflict("the video is empty");
        };
        if first.pts != 0 || first.dts > 0 || first.dts % step != 0 {
            return conflict("the video does not start with its first frame");
        }
        if self
            .packets
            .iter()
            .enumerate()
            .any(|(index, packet)| packet.dts != first.dts + index as i64 * step)
        {
            return conflict("the decode times are not continuous");
        }
        Ok(first.dts.unsigned_abs() / step as u64)
    }
}

fn text_args<const N: usize>(args: [&str; N]) -> impl Iterator<Item = OsString> {
    args.map(OsString::from).into_iter()
}
fn base_args() -> Vec<OsString> {
    text_args(["-hide_banner", "-loglevel", "error", "-nostdin", "-n"]).collect()
}

/// Digest every video packet of a few parts. `framehash` uses SHA-256 unless told otherwise, and
/// the reader requires it.
fn part_packets_argv(parts: &[(OsString, OsString)]) -> Vec<OsString> {
    let mut args = base_args();
    for (input, _) in parts {
        // Never let FFmpeg guess: a playlist could bring in files that no digest covers.
        args.extend(["-f".into(), "mov".into(), "-i".into(), input.clone()]);
    }
    for (index, (_, table)) in parts.iter().enumerate() {
        args.extend(["-map".into(), format!("{index}:v:0").into()]);
        args.extend(text_args(["-c", "copy", "-f", "framehash"]));
        args.push(table.clone());
    }
    args
}

/// Copy the packets of every part in order and encode the one audio file. The timestamps are
/// rewritten to whole frames, because the list holds durations only to the microsecond.
fn join_argv(
    list: OsString,
    audio: OsString,
    output: OsString,
    ticks: u64,
    step: u64,
    delay: u64,
) -> Vec<OsString> {
    let mut args = base_args();
    // The first part has its own audio, whose encoder delay starts before zero. Without `-copyts`
    // FFmpeg would move the picture later by that delay.
    args.extend(text_args([
        "-copyts",
        "-f",
        "concat",
        "-safe",
        "1",
        "-auto_convert",
        "0",
        "-i",
    ]));
    args.push(list);
    args.extend(text_args(["-f", "wav", "-i"]));
    args.push(audio);
    args.extend(text_args([
        "-map",
        "0:v:0",
        "-map",
        "1:a:0",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
        "-c:v",
        "copy",
        "-bsf:v",
    ]));
    args.push(
        format!("setts=pts=round(PTS/{step})*{step}:dts=(N-{delay})*{step}:duration={step}").into(),
    );
    args.extend(text_args([
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-ar:a",
        "48000",
        "-ac:a",
        "2",
        "-movie_timescale",
        "48000",
        "-video_track_timescale",
    ]));
    args.push(ticks.to_string().into());
    args.extend(text_args(["-movflags", "+faststart", "-f", "mp4"]));
    args.push(output);
    args
}

/// Digest the packets of the joined film and decode all of its audio.
fn verify_argv(input: OsString, video: OsString, audio: OsString) -> Vec<OsString> {
    let mut args = base_args();
    args.extend(["-xerror".into(), "-i".into(), input]);
    args.extend(text_args([
        "-map",
        "0:v:0",
        "-c",
        "copy",
        "-f",
        "framehash",
    ]));
    args.push(video);
    args.extend(text_args([
        "-map",
        "0:a:0",
        "-c:a",
        "pcm_s16le",
        "-f",
        "framecrc",
    ]));
    args.push(audio);
    args
}

fn concat_list(parts: &[Part], rate: FrameRate) -> String {
    let mut list = String::from("ffconcat version 1.0\n");
    for (index, part) in parts.iter().enumerate() {
        let num = u128::from(rate.num);
        let micros = (u128::from(part.frames) * u128::from(rate.den) * 1_000_000 + num / 2) / num;
        list.push_str(&format!(
            "file {}\nduration {}.{:06}\n",
            part_name(index),
            micros / 1_000_000,
            micros % 1_000_000
        ));
    }
    list
}
fn part_name(index: usize) -> String {
    format!("part-{index:04}.mp4")
}

/// Sample frames in the decoded audio, which must have no gap.
fn decoded_samples(text: &str) -> Result<u64> {
    let bad = || {
        Error::new(
            "BackendFailed",
            "The joined audio does not decode without gaps",
        )
    };
    let mut total = 0u64;
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let fields: Vec<_> = line.split(',').map(str::trim).collect();
        let number = |index: usize| {
            fields
                .get(index)
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(bad)
        };
        if number(2)? != total {
            return Err(bad());
        }
        total += number(3)?;
    }
    Ok(total)
}

/// Compare the joined film with its parts, packet by packet.
fn check_joined(
    joined: &PacketTable,
    parts: &[PacketTable],
    ticks: u64,
    step: u64,
    delay: u64,
) -> Result<()> {
    let first = &parts[0];
    let expected = parts.iter().map(|part| part.packets.len()).sum::<usize>();
    let mut stream = first.stream.clone();
    stream.insert("tb 0".into(), format!("1/{ticks}"));
    if joined.stream != stream || joined.packets.len() != expected {
        return Err(Error::new(
            "BackendFailed",
            "The joined film does not have the stream of its parts",
        ));
    }
    let mut packets = joined.packets.iter().enumerate();
    let mut start = 0i64;
    for (part, table) in parts.iter().enumerate() {
        for original in &table.packets {
            let Some((index, packet)) = packets.next() else {
                return Err(Error::new("Internal", "Joined packet count changed"));
            };
            if packet.sha256 != original.sha256
                || packet.bytes != original.bytes
                || packet.pts != start + original.pts
                || packet.dts != (index as i64 - delay as i64) * step as i64
            {
                return Err(Error::new(
                    "BackendFailed",
                    format!("The joined film differs from part {}", part + 1),
                ));
            }
        }
        start += table.packets.len() as i64 * step as i64;
    }
    Ok(())
}

fn in_part(index: usize, mut error: Error) -> Error {
    error.message = format!("Part {}: {}", index + 1, error.message);
    error
}

/// Copy a source into the private inputs while checking its digest. Return its size.
fn stage(
    roots: &BTreeMap<String, Arc<Root>>,
    (root, path, sha256): (&str, &str, &str),
    limit: u64,
    inputs: &PrivateDir,
    name: &str,
) -> Result<u64> {
    let mount = roots
        .get(root)
        .ok_or_else(|| Error::new("PermissionDenied", "Join source root is absent"))?;
    let mut source = mount.read_file(path, limit)?;
    let mut staged = inputs.create(name)?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > limit {
            return Err(Error::limit("Join source grew past its limit"));
        }
        hash.update(&buffer[..count]);
        staged.write_all(&buffer[..count])?;
    }
    staged.sync_all()?;
    drop(staged);
    inputs.seal(name)?;
    if hash.finish() != sha256 {
        return Err(Error::new(
            "StaleReference",
            "the file differs from the digest in the request",
        ));
    }
    Ok(total)
}

fn source_bytes(
    roots: &BTreeMap<String, Arc<Root>>,
    root: &str,
    path: &str,
    limit: u64,
) -> Result<u64> {
    let mount = roots
        .get(root)
        .ok_or_else(|| Error::new("PermissionDenied", "Join source root is absent"))?;
    Ok(mount.read_file(path, limit)?.metadata()?.len())
}

struct Joiner<'a> {
    request: &'a JoinRequest,
    runtime: &'a Runtime,
    inputs: &'a PrivateDir,
    work: &'a PrivateDir,
    work_root: &'a Root,
    deadline: Instant,
    processes: Vec<serde_json::Value>,
}
impl Joiner<'_> {
    fn input(&self, name: &str) -> OsString {
        self.runtime.input_path(self.inputs.path(), name).into()
    }
    fn output(&self, name: &str) -> OsString {
        self.runtime.work_path(self.work.path(), name).into()
    }

    /// Run FFmpeg once and keep what it was asked and what it answered.
    fn ffmpeg(&mut self, stage: &str, args: Vec<OsString>, file_limit: u64) -> Result<()> {
        let left = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| Error::new("Timeout", "The join ran out of time"))?;
        let (record, result) = self.runtime.join_process(
            stage,
            args,
            (self.inputs.path(), self.work.path()),
            left,
            file_limit,
        );
        self.processes.push(record);
        result
    }

    fn table(&self, name: &str) -> Result<String> {
        let limit = (self.request.frames + 1000) * PACKET_LINE;
        let bytes = self.work_root.read(name, limit as usize)?;
        String::from_utf8(bytes)
            .map_err(|_| Error::new("BackendFailed", "FFmpeg returned an unreadable packet list"))
    }

    fn part_tables(&mut self) -> Result<Vec<PacketTable>> {
        let names: Vec<_> = (0..self.request.parts.len())
            .map(|index| (part_name(index), format!("part-{index:04}.packets")))
            .collect();
        let mut tables = Vec::with_capacity(names.len());
        for batch in names.chunks(PARTS_PER_PROCESS) {
            let files: Vec<_> = batch
                .iter()
                .map(|(part, table)| (self.input(part), self.output(table)))
                .collect();
            self.ffmpeg(
                "part-packets",
                part_packets_argv(&files),
                MAX_ARTIFACT_BYTES,
            )?;
            for (_, table) in batch {
                let index = tables.len();
                tables
                    .push(PacketTable::parse(&self.table(table)?).map_err(|e| in_part(index, e))?);
            }
        }
        Ok(tables)
    }

    /// Join and check. Leave the film in the work directory.
    fn run(&mut self, samples: u64) -> Result<(MediaInfo, u64, String)> {
        let request = self.request;
        let tables = self.part_tables()?;
        let (ticks, step) = tables[0]
            .clock(request.rate)
            .map_err(|error| in_part(0, error))?;
        let mut delay = 0;
        for (index, (table, part)) in tables.iter().zip(&request.parts).enumerate() {
            if table.stream != tables[0].stream {
                return Err(in_part(
                    index,
                    Error::new(
                        "Conflict",
                        "the video settings differ from the first part; make every part with the \
                         same size, frame rate and program version",
                    ),
                ));
            }
            delay = delay.max(
                table
                    .check_part(part, request, step)
                    .map_err(|error| in_part(index, error))?,
            );
        }
        let args = join_argv(
            self.input(LIST),
            self.input(AUDIO),
            self.output(JOINED),
            ticks,
            step,
            delay,
        );
        self.ffmpeg("join", args, request.max_bytes)?;
        let args = verify_argv(
            self.output(JOINED),
            self.output("joined.packets"),
            self.output("joined.samples"),
        );
        self.ffmpeg("verify", args, MAX_ARTIFACT_BYTES)?;
        let joined = PacketTable::parse(&self.table("joined.packets")?)?;
        check_joined(&joined, &tables, ticks, step, delay)?;
        let decoded = decoded_samples(&self.table("joined.samples")?)?;
        // AAC works in blocks of 1024 samples, so a decoder may add silence up to a whole block.
        if !(samples..samples + AAC_FRAME).contains(&decoded) {
            return Err(Error::new(
                "BackendFailed",
                "The joined audio does not have the length of its source",
            ));
        }
        // The film is in the work directory, so the two private directories change places here.
        let media = self.runtime.probe(
            self.work.path(),
            self.inputs.path(),
            JOINED,
            &AtomicBool::new(false),
        )?;
        if media.width != Some(request.width)
            || media.height != Some(request.height)
            || media.frames.is_some_and(|frames| frames != request.frames)
            || media.sample_rate != Some(SAMPLE_RATE)
            || media.channels != Some(2)
            || media.codecs != ["h264", "aac"]
        {
            return Err(Error::new(
                "BackendFailed",
                "The joined film does not have the requested streams",
            ));
        }
        let configuration = tables[0].stream["extradata 0"]
            .rsplit([',', ' '])
            .next()
            .unwrap_or_default()
            .to_owned();
        Ok((media, decoded, configuration))
    }
}

fn check_audio(path: &Root, request: &JoinRequest) -> Result<u64> {
    let file = path.read_file(AUDIO, MAX_AUDIO_BYTES)?;
    let reader = semwright_audio_domain::wav::WaveReader::open(
        std::io::BufReader::new(file),
        MAX_AUDIO_BYTES,
    )
    .map_err(|error| Error::invalid(format!("Join audio is not a readable WAV: {error}")))?;
    let info = reader.info();
    if info.sample_rate.0 != SAMPLE_RATE || info.channels != 2 {
        return Err(Error::unsupported("Join audio must be 48 kHz stereo"));
    }
    if !request.audio_matches(info.frames) {
        return Err(Error::new(
            "Conflict",
            format!(
                "Join audio has {} samples, but the parts together have {} frames; the audio must \
                 end inside the last frame",
                info.frames, request.frames
            ),
        ));
    }
    Ok(info.frames)
}

/// The whole operation, in the process that owns FFmpeg.
pub fn join(
    roots: &BTreeMap<String, Arc<Root>>,
    runtime: &Runtime,
    request: &JoinRequest,
) -> Result<JoinResult> {
    let deadline = Instant::now() + JOB_TIMEOUT - PUBLISH_RESERVE;
    let output = roots
        .get("output")
        .ok_or_else(|| Error::new("PermissionDenied", "Join output root is absent"))?;
    let output_path = &request.output_path;
    let report_path = format!("{output_path}.join-report.json");
    let record_path = format!("{output_path}.join-processes.original.json");
    for path in [output_path, &report_path, &record_path] {
        if output.exists(path)? {
            return Err(Error::new(
                "Conflict",
                "The joined film or its records already exist; choose a new output path",
            ));
        }
    }

    // Every size is known before the first byte is copied.
    let mut part_bytes = Vec::with_capacity(request.parts.len());
    let mut total = 0u64;
    for (index, part) in request.parts.iter().enumerate() {
        let bytes = source_bytes(roots, &part.root, &part.path, MAX_ARTIFACT_BYTES)
            .map_err(|error| in_part(index, error))?;
        total += bytes;
        part_bytes.push(bytes);
    }
    let audio_bytes = source_bytes(
        roots,
        &request.audio_root,
        &request.audio_path,
        MAX_AUDIO_BYTES,
    )?;
    let estimate = request.estimated_bytes(total);
    if total > request.max_bytes {
        return Err(Error::limit(format!(
            "The parts take {total} bytes, more than max_bytes"
        )));
    }
    if estimate.max(audio_bytes) > crate::runtime::file_size_ceiling() {
        return Err(Error::limit(
            "The film or its audio is larger than the file size this computer grants to \
             mlt-runner; the owner can raise file_size_bytes in the resources of that tool",
        ));
    }
    let needed = total + audio_bytes + 2 * estimate;
    if output.available_bytes_for(output_path)? < needed {
        return Err(Error::limit(format!(
            "The join needs {needed} free bytes in the output folder while it works"
        )));
    }

    let [inputs_path, work_path] = workspace_paths(output_path);
    let inputs = output.create_private_directory(&inputs_path)?;
    let work = output.create_private_directory(&work_path)?;
    let inputs_root = inputs.owned_root(true, false)?;
    let work_root = work.owned_root(true, false)?;
    for (index, part) in request.parts.iter().enumerate() {
        stage(
            roots,
            (&part.root, &part.path, &part.sha256),
            part_bytes[index],
            &inputs,
            &part_name(index),
        )
        .map_err(|error| in_part(index, error))?;
    }
    stage(
        roots,
        (
            &request.audio_root,
            &request.audio_path,
            &request.audio_sha256,
        ),
        audio_bytes,
        &inputs,
        AUDIO,
    )
    .map_err(|mut error| {
        error.message = format!("Audio: {}", error.message);
        error
    })?;
    let samples = check_audio(&inputs_root, request)?;
    let mut list = inputs.create(LIST)?;
    list.write_all(concat_list(&request.parts, request.rate).as_bytes())?;
    list.sync_all()?;
    drop(list);
    inputs.seal(LIST)?;

    let mut joiner = Joiner {
        request,
        runtime,
        inputs: &inputs,
        work: &work,
        work_root: &work_root,
        deadline,
        processes: Vec::new(),
    };
    let joined = joiner.run(samples);
    let record = serde_json::to_vec(&serde_json::json!({
        "schema": "semwright.video-join-processes/1",
        "output_path": output_path,
        "ffmpeg_sha256": runtime.ffmpeg_sha256(),
        "processes": joiner.processes,
        "error": joined.as_ref().err().map(|error| serde_json::json!({
            "code": error.code, "message": error.message
        })),
    }))
    .map_err(|_| Error::new("Internal", "Join process record is not serializable"))?;
    let recorded = if record.len() > PROCESS_RECORD_LIMIT {
        Err(Error::limit("Join process record exceeds its limit"))
    } else {
        output.write_new("output", &record_path, &record)
    };
    // What stopped the join matters more than a record that could not be kept.
    let (media, decoded, configuration) = joined?;
    let record = recorded?;

    let artifact = output.publish(
        "output",
        output_path,
        work_root.read_file(JOINED, request.max_bytes)?,
        request.max_bytes,
    )?;
    let report = write_report(
        output,
        &report_path,
        request,
        &part_bytes,
        (audio_bytes, samples, decoded),
        (&artifact, &record),
        (runtime.ffmpeg_sha256(), &configuration),
    )
    .map_err(|mut error| {
        error.outcome_known = false;
        error
    })?;
    Ok(JoinResult {
        artifact: artifact.json(),
        report: report.json(),
        media: media.json(),
        audio_sample_frames: samples.into(),
    })
}

fn write_report(
    output: &Root,
    path: &str,
    request: &JoinRequest,
    part_bytes: &[u64],
    (audio_bytes, samples, decoded): (u64, u64, u64),
    (artifact, record): (&Artifact, &Artifact),
    (ffmpeg, configuration): (&str, &str),
) -> Result<Artifact> {
    let mut first_frame = 0u64;
    let parts = request.parts.iter().zip(part_bytes).map(|(part, bytes)| {
        let value = obj([
            ("root", part.root.clone().into()),
            ("path", part.path.clone().into()),
            ("sha256", part.sha256.clone().into()),
            ("bytes", (*bytes).into()),
            ("first_frame", first_frame.into()),
            ("frame_count", part.frames.into()),
        ]);
        first_frame += part.frames;
        value
    });
    let report = obj([
        ("schema", "semwright.video-join-report/1".into()),
        ("profile", "h264-aac-mp4".into()),
        ("artifact", artifact.json()),
        ("process_record", record.json()),
        ("ffmpeg_sha256", ffmpeg.into()),
        ("width", u64::from(request.width).into()),
        ("height", u64::from(request.height).into()),
        ("fps_num", u64::from(request.rate.num).into()),
        ("fps_den", u64::from(request.rate.den).into()),
        ("frame_count", request.frames.into()),
        ("parts", array(parts)),
        ("video_configuration_sha256", configuration.into()),
        ("video_packets_equal_to_parts", true.into()),
        ("video_encoded_again", false.into()),
        (
            "audio",
            obj([
                ("root", request.audio_root.clone().into()),
                ("path", request.audio_path.clone().into()),
                ("sha256", request.audio_sha256.clone().into()),
                ("bytes", audio_bytes.into()),
                ("sample_frames", samples.into()),
                ("decoded_sample_frames", decoded.into()),
            ]),
        ),
    ]);
    output.write_new("output", path, report.encode().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(parts: &[u64], fps: (u64, u64)) -> Value {
        obj([
            (
                "parts",
                array(parts.iter().enumerate().map(|(index, frames)| {
                    obj([
                        ("root", "media".into()),
                        ("path", format!("part-{index}.mp4").into()),
                        ("sha256", "a".repeat(64).into()),
                        ("frame_count", (*frames).into()),
                    ])
                })),
            ),
            (
                "audio",
                obj([
                    ("root", "media".into()),
                    ("path", "audio.wav".into()),
                    ("sha256", "b".repeat(64).into()),
                ]),
            ),
            ("width", 320u64.into()),
            ("height", 180u64.into()),
            ("fps_num", fps.0.into()),
            ("fps_den", fps.1.into()),
            ("profile", "h264-aac-mp4".into()),
            ("output_path", "film.mp4".into()),
            ("max_bytes", MAX_JOIN_BYTES.into()),
        ])
    }
    fn with(mut value: Value, key: &str, field: Value) -> Value {
        if let Value::Object(fields) = &mut value {
            fields.insert(key.into(), field);
        }
        value
    }

    #[test]
    fn requests_reach_one_hour_and_stop_there() {
        let hour = JoinRequest::parse(&request(&[540; 200], (30, 1))).unwrap();
        assert_eq!(hour.frames(), 108_000);
        assert!(hour.audio_matches(172_800_000));
        assert!(!hour.audio_matches(172_800_001));
        assert!(hour.audio_matches(172_800_000 - 1_599));
        assert!(!hour.audio_matches(172_800_000 - 1_600));
        assert!(JoinRequest::parse(&request(&[36_000; 6], (60, 1))).is_ok());
        for (parts, fps) in [
            (vec![540; 201], (30, 1)),
            (vec![36_000, 36_000, 36_001], (60, 1)),
            (vec![540], (30, 1)),
            (vec![1; MAX_PARTS + 1], (30, 1)),
            (vec![0, 540], (30, 1)),
            (vec![540, 540], (241, 1)),
        ] {
            assert!(
                JoinRequest::parse(&request(&parts, fps)).is_err(),
                "{fps:?}"
            );
        }
        // 29.97 frames per second does not give a whole number of samples per frame.
        let film = JoinRequest::parse(&request(&[60, 9], (30_000, 1001))).unwrap();
        assert!(film.audio_matches(69 * 48_000 * 1001 / 30_000));
    }

    #[test]
    fn requests_stay_inside_their_roots_and_their_profile() {
        let valid = request(&[10, 10], (30, 1));
        assert!(JoinRequest::parse(&valid).is_ok());
        for (key, field) in [
            ("output_path", Value::from("film.mkv")),
            ("output_path", "../film.mp4".into()),
            ("profile", "copy".into()),
            ("max_bytes", (MAX_JOIN_BYTES + 1).into()),
            ("filter", "scale".into()),
            (
                "audio",
                obj([
                    ("root", "home".into()),
                    ("path", "audio.wav".into()),
                    ("sha256", "b".repeat(64).into()),
                ]),
            ),
        ] {
            assert!(
                JoinRequest::parse(&with(valid.clone(), key, field)).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn part_lists_name_only_staged_files() {
        let film = JoinRequest::parse(&request(&[61, 7], (30_000, 1001))).unwrap();
        assert_eq!(
            concat_list(&film.parts, film.rate),
            "ffconcat version 1.0\nfile part-0000.mp4\nduration 2.035367\n\
             file part-0001.mp4\nduration 0.233567\n"
        );
    }

    /// Packets as x264 orders them: `frames` in decode order, `delay` frames ahead of display.
    fn table(seed: char, frames: &[i64], start: i64, first_dts: i64) -> String {
        let mut text = format!(
            "#format: frame checksums\n#version: 2\n#hash: SHA256\n\
             #extradata 0,                              47, {}\n#software: Lavf60\n\
             #tb 0: 1/15360\n#media_type 0: video\n#codec_id 0: h264\n#dimensions 0: 320x180\n\
             #sar 0: 1/1\n#stream#, dts,        pts, duration,     size, hash\n",
            "e".repeat(64)
        );
        for (index, frame) in frames.iter().enumerate() {
            text.push_str(&format!(
                "0, {:10}, {:10},      512, {:8}, {}\n",
                (first_dts + index as i64) * 512,
                (start + frame) * 512,
                100 + index,
                seed.to_string().repeat(64)
            ));
        }
        text
    }

    #[test]
    fn parts_must_have_every_frame_once() {
        let request = JoinRequest::parse(&request(&[4, 1], (30, 1))).unwrap();
        let part = &request.parts[0];
        let good = PacketTable::parse(&table('a', &[0, 2, 1, 3], 0, -1)).unwrap();
        let (ticks, step) = good.clock(request.rate).unwrap();
        assert_eq!((ticks, step), (15_360, 512));
        assert_eq!(good.check_part(part, &request, step).unwrap(), 1);
        for frames in [
            &[0, 2, 1][..],
            &[0, 2, 1, 1],
            &[0, 2, 1, 4],
            &[1, 0, 2, 3],
            &[0, 2, 1, -1],
        ] {
            let table = PacketTable::parse(&table('a', frames, 0, -1)).unwrap();
            assert!(
                table.check_part(part, &request, step).is_err(),
                "{frames:?}"
            );
        }
        let text = table('a', &[0, 2, 1, 3], 0, -1);
        for (from, to) in [
            ("codec_id 0: h264", "codec_id 0: hevc"),
            ("0: 320x180", "0: 320x240"),
            ("#extradata 0,", "#other 0,"),
        ] {
            let table = PacketTable::parse(&text.replace(from, to)).unwrap();
            assert!(table.check_part(part, &request, step).is_err(), "{from}");
        }
        assert!(PacketTable::parse(&text.replace("SHA256", "MD5")).is_err());
        assert!(good.clock(FrameRate::new(29, 1).unwrap()).is_err());
    }

    #[test]
    fn a_changed_missing_or_moved_packet_is_found() {
        let parse = |text: &str| PacketTable::parse(text).unwrap();
        // The second part has no reordered frames, so its packets run closer to their display.
        let parts = [
            parse(&table('a', &[0, 2, 1, 3], 0, -1)),
            parse(&table('b', &[0], 0, 0)),
        ];
        let first = table('a', &[0, 2, 1, 3], 0, -1);
        let second = table('b', &[0], 4, 3);
        let last = second.lines().last().unwrap();
        let film = format!("{first}{last}\n");
        check_joined(&parse(&film), &parts, 15_360, 512, 1).unwrap();
        for broken in [
            first.clone(),
            film.replace(&"b".repeat(64), &"c".repeat(64)),
            film.replace("       2048,", "       2560,"),
            film.replace("     103,", "     104,"),
            film.replace("#sar 0: 1/1", "#sar 0: 4/3"),
        ] {
            assert_ne!(broken, film);
            assert!(check_joined(&parse(&broken), &parts, 15_360, 512, 1).is_err());
        }
    }

    #[test]
    fn decoded_audio_is_counted_only_without_gaps() {
        let text = "#tb 0: 1/48000\n0, 0, 0, 1024, 4096, 0x1\n0, 1024, 1024, 576, 2304, 0x2\n";
        assert_eq!(decoded_samples(text).unwrap(), 1600);
        assert!(decoded_samples(&text.replace("1024, 1024,", "2048, 2048,")).is_err());
        assert!(decoded_samples("0, 0, 0\n").is_err());
    }

    #[test]
    fn process_arguments_fit_the_largest_batch() {
        let files = vec![("in".into(), "out".into()); PARTS_PER_PROCESS];
        assert!(part_packets_argv(&files).len() <= 128);
        let args = join_argv("l".into(), "a".into(), "o".into(), 30_000, 1001, 2);
        assert!(
            args.contains(&"setts=pts=round(PTS/1001)*1001:dts=(N-2)*1001:duration=1001".into())
        );
        assert!(!args.iter().any(|arg| arg == "libx264"));
    }

    #[cfg(all(target_os = "linux", feature = "test-tools"))]
    mod real_ffmpeg {
        use super::*;
        use crate::hash::reader_hash;
        use std::process::Command;

        struct Lab {
            directory: tempfile::TempDir,
            roots: BTreeMap<String, Arc<Root>>,
            runtime: Runtime,
            _tools: PrivateDir,
        }
        impl Lab {
            fn new() -> Self {
                let (runtime, tools) =
                    crate::runtime::native_closure_test_tools::real_decoder_runtime();
                let directory = tempfile::tempdir().unwrap();
                let root = Root::open(
                    &std::fs::canonicalize(directory.path()).unwrap(),
                    true,
                    true,
                )
                .unwrap();
                Self {
                    directory,
                    roots: BTreeMap::from([("output".to_owned(), Arc::new(root))]),
                    runtime,
                    _tools: tools,
                }
            }
            fn ffmpeg(&self, args: &[&str]) {
                let status = Command::new(std::env::var_os("SEMWRIGHT_TEST_FFMPEG").unwrap())
                    .args(["-v", "error", "-nostdin", "-n"])
                    .args(args)
                    .current_dir(self.directory.path())
                    .status()
                    .unwrap();
                assert!(status.success(), "{args:?}");
            }
            fn audio(&self, name: &str, samples: u64) {
                self.ffmpeg(&[
                    "-f",
                    "lavfi",
                    "-i",
                    "aevalsrc=0.3*sin(440*2*PI*t)|0.2*sin(660*2*PI*t):s=48000",
                    "-af",
                    &format!("atrim=end_sample={samples}"),
                    "-c:a",
                    "pcm_s16le",
                    name,
                ]);
            }
            /// A part made with the encoder settings of `av.mux`, with audio of its own.
            fn part(&self, name: &str, size: &str, fps: (u32, u32), frames: u64, hue: usize) {
                let samples = frames * 48_000 * u64::from(fps.1) / u64::from(fps.0);
                let audio = format!("{name}.wav");
                self.audio(&audio, samples);
                self.ffmpeg(&[
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("testsrc2=s={size}:r={}/{},hue=h={hue}", fps.0, fps.1),
                    "-i",
                    &audio,
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a:0",
                    "-frames:v",
                    &frames.to_string(),
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-crf",
                    "18",
                    "-pix_fmt",
                    "yuv420p",
                    "-threads:v",
                    "2",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "192k",
                    "-movie_timescale",
                    "48000",
                    "-movflags",
                    "+faststart",
                    name,
                ]);
            }
            fn source(&self, path: &str) -> Vec<(&'static str, Value)> {
                let file = std::fs::File::open(self.directory.path().join(path)).unwrap();
                vec![
                    ("root", "output".into()),
                    ("path", path.into()),
                    ("sha256", reader_hash(file, u64::MAX).unwrap().0.into()),
                ]
            }
            fn request(
                &self,
                parts: &[(&str, u64)],
                audio: &str,
                size: (u64, u64),
                fps: (u32, u32),
                output: &str,
            ) -> Value {
                let object = |fields: Vec<(&'static str, Value)>| {
                    Value::Object(
                        fields
                            .into_iter()
                            .map(|(key, value)| (key.to_owned(), value))
                            .collect(),
                    )
                };
                obj([
                    (
                        "parts",
                        array(parts.iter().map(|(path, frames)| {
                            let mut fields = self.source(path);
                            fields.push(("frame_count", (*frames).into()));
                            object(fields)
                        })),
                    ),
                    ("audio", object(self.source(audio))),
                    ("width", size.0.into()),
                    ("height", size.1.into()),
                    ("fps_num", u64::from(fps.0).into()),
                    ("fps_den", u64::from(fps.1).into()),
                    ("profile", "h264-aac-mp4".into()),
                    ("output_path", output.into()),
                    ("max_bytes", MAX_JOIN_BYTES.into()),
                ])
            }
            fn join(&self, request: &Value) -> Result<JoinResult> {
                join(
                    &self.roots,
                    &self.runtime,
                    &JoinRequest::parse(request).unwrap(),
                )
            }
            /// Decoded pictures of a file, in display order.
            fn pictures(&self, name: &str) -> Vec<String> {
                let output = Command::new(std::env::var_os("SEMWRIGHT_TEST_FFMPEG").unwrap())
                    .args(["-v", "error", "-nostdin", "-i", name, "-map", "0:v:0"])
                    .args(["-f", "framemd5", "-"])
                    .current_dir(self.directory.path())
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
            fn leftovers(&self, output: &str) -> Vec<String> {
                let mut names = std::fs::read_dir(self.directory.path())
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .filter(|name| name.starts_with(output))
                    .collect::<Vec<_>>();
                names.sort();
                names
            }
        }

        #[test]
        #[ignore = "requires FFmpeg from SEMWRIGHT_TEST_FFMPEG/SEMWRIGHT_TEST_FFPROBE"]
        fn real_parts_keep_every_picture_and_get_one_audio_track() {
            let lab = Lab::new();
            // 29.97 frames per second has no exact length in microseconds, and a part of one frame
            // has no reordered frames.
            for (name, fps) in [
                ("film", (30, 1)),
                ("ntsc", (30_000, 1001)),
                ("fast", (60, 1)),
            ] {
                let parts = [61u64, 7, 1, 100, 1, 1, 30, 9, 45, 2, 3, 4, 50, 8];
                let mut names = Vec::new();
                let mut pictures = Vec::new();
                for (index, frames) in parts.iter().enumerate() {
                    let part = format!("{name}-{index}.mp4");
                    lab.part(&part, "320x180", fps, *frames, index * 20);
                    pictures.extend(lab.pictures(&part));
                    names.push((part, *frames));
                }
                let parts: Vec<_> = names.iter().map(|(name, n)| (name.as_str(), *n)).collect();
                let frames = parts.iter().map(|part| part.1).sum::<u64>();
                let samples = frames * 48_000 * u64::from(fps.1) / u64::from(fps.0);
                let audio = format!("{name}.wav");
                lab.audio(&audio, samples);
                let output = format!("joined-{name}.mp4");
                let request = lab.request(&parts, &audio, (320, 180), fps, &output);
                let result = lab.join(&request).unwrap();
                assert_eq!(result.audio_sample_frames, samples.into());
                assert_eq!(result.media.uint("frames").unwrap(), frames);
                assert_eq!(lab.pictures(&output), pictures, "{name}");
                assert_eq!(
                    lab.leftovers(&output),
                    [
                        output.clone(),
                        format!("{output}.join-processes.original.json"),
                        format!("{output}.join-report.json"),
                    ]
                );
                // An existing film is never replaced.
                assert_eq!(lab.join(&request).unwrap_err().code, "Conflict");
            }
        }

        #[test]
        #[ignore = "requires FFmpeg from SEMWRIGHT_TEST_FFMPEG/SEMWRIGHT_TEST_FFPROBE"]
        fn real_parts_that_do_not_fit_are_refused_without_a_film() {
            let lab = Lab::new();
            let fps = (30, 1);
            lab.part("a.mp4", "320x180", fps, 30, 0);
            lab.part("b.mp4", "320x180", fps, 30, 90);
            lab.part("small.mp4", "160x90", fps, 30, 0);
            lab.part("slow.mp4", "320x180", (25, 1), 30, 0);
            lab.audio("sixty.wav", 96_000);
            lab.audio("short.wav", 94_000);
            let cases = [
                (("small.mp4", 30), "sixty.wav", "Conflict", "Part 2"),
                (("slow.mp4", 30), "sixty.wav", "Conflict", "Part 2"),
                (("b.mp4", 29), "short.wav", "Conflict", "Part 2"),
                (("b.mp4", 30), "short.wav", "Conflict", "audio"),
                (("sixty.wav", 30), "sixty.wav", "BackendFailed", ""),
                (("b.mp4", 30), "b.mp4", "InvalidArgument", "WAV"),
            ];
            for (index, (part, audio, code, text)) in cases.into_iter().enumerate() {
                let output = format!("refused-{index}.mp4");
                let request = lab.request(&[("a.mp4", 30), part], audio, (320, 180), fps, &output);
                let error = lab.join(&request).unwrap_err();
                assert_eq!(error.code, code, "{index}: {error}");
                assert!(error.message.contains(text), "{index}: {error}");
                assert!(!lab.directory.path().join(&output).exists());
                assert!(
                    lab.leftovers(&output)
                        .iter()
                        .all(|name| name.ends_with(".join-processes.original.json"))
                );
            }
            let mut request = lab.request(
                &[("a.mp4", 30), ("b.mp4", 30)],
                "sixty.wav",
                (320, 180),
                fps,
                "stale.mp4",
            );
            if let Value::Object(fields) = &mut request
                && let Some(Value::Object(audio)) = fields.get_mut("audio")
            {
                audio.insert("sha256".into(), "0".repeat(64).into());
            }
            assert_eq!(lab.join(&request).unwrap_err().code, "StaleReference");
            assert!(lab.leftovers("stale.mp4").is_empty());
        }
    }
}
