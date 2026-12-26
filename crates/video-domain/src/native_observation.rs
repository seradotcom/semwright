//! Portable, closed native-video observation data. No files, process, backend,
//! provider, Store or approval authority is available here. Consumers must bind
//! the original receipt and reopen every retained artifact independently.
use crate::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The report profile describes observed data, never source admission authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationProfile {
    MotionCanvasFfv1,
    MltVisualFfv1,
    MltH264AacMaster,
}
impl ObservationProfile {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::MotionCanvasFfv1 => "motion-canvas-ffv1-rec709-v1",
            Self::MltVisualFfv1 => "mlt-ffv1-visual-rec709-v1",
            Self::MltH264AacMaster => "mlt-h264-aac-master-rec709-v1",
        }
    }
    pub fn codec(self) -> &'static str {
        if self == Self::MltH264AacMaster {
            "h264"
        } else {
            "ffv1"
        }
    }
    pub fn audio_streams(self) -> u64 {
        u64::from(self == Self::MltH264AacMaster)
    }
    pub fn is_native_mlt(self) -> bool {
        self != Self::MotionCanvasFfv1
    }
}
pub const MLT_SOURCE_POLICY: &str = "mlt-render-project-bytes-v1";
pub const MLT_RECIPE: &str = "mlt-native-processing-no-additional-transfer-conversion-v1";
/// Only the direct, typed H264/AAC master may name the actual FFV1 source
/// rather than misrepresent an audited but unexecuted MLT plan as its input.
pub const MLT_DIRECT_AV_SOURCE_POLICY: &str = "mlt-direct-ffv1-stereo-wav-owner-pins-v1";
pub const MLT_DIRECT_AV_RECIPE: &str = "pinned-confined-ffmpeg-h264-aac-bt709-v1";
const MLT_DIRECT_AV_SOURCE_KIND: &str = "verified_ffv1_video_source_bytes";
// zscale negotiates planar RGB; packed RGBA is selected only afterward.
// Keep the reviewed matrix, transfer, range and chroma-site options intact.
pub const READBACK_FILTER_LEFT: &str = "zscale=pin=709:tin=709:min=709:rin=limited:p=709:t=709:m=gbr:r=full:dither=none:agamma=0:chromalin=left,format=gbrp,format=rgba";

/// The source pix_fmt and chroma location must come from the actual decoder.
/// 4:4:4 has no chroma subsampling. Other admitted 8-bit formats require an
/// observed left chroma site and set that input location explicitly in zscale.
pub fn readback_filter(
    profile: ObservationProfile,
    pixel_format: &str,
    chroma_location: Option<&str>,
) -> Result<&'static str> {
    match (profile, pixel_format) {
        (ObservationProfile::MotionCanvasFfv1, "yuv444p")
        | (ObservationProfile::MltVisualFfv1, "yuv444p") => Ok(READBACK_FILTER),
        (ObservationProfile::MltVisualFfv1, "yuv420p" | "yuv422p")
        | (ObservationProfile::MltH264AacMaster, "yuv420p")
            if chroma_location == Some("left") =>
        {
            Ok(READBACK_FILTER_LEFT)
        }
        _ => Err(Error::unsupported(
            "Observed pixel format or chroma location is outside this readback profile",
        )),
    }
}
fn closed_extended(v: &Value, base: &[&str], extra: &[&str], extended: bool) -> Result<()> {
    if extended {
        let mut fields = base.to_vec();
        fields.extend_from_slice(extra);
        closed(v, &fields)
    } else {
        closed(v, base)
    }
}
fn optional_chroma(v: &Value) -> Result<Option<&str>> {
    match v.get("chroma_location") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() && value.len() <= 32 => Ok(Some(value)),
        _ => Err(Error::invalid(
            "Observed chroma location must be string or null",
        )),
    }
}
/// This is the sole known non-color H.264 frame side datum admitted here.
/// Its presence is retained in the report, never silently discarded.
pub fn validate_side_data_types(
    value: &Value,
    profile: ObservationProfile,
    stream: bool,
) -> Result<()> {
    let values = value
        .as_array()
        .filter(|v| v.len() <= 4)
        .ok_or_else(|| Error::invalid("Observed side-data type array required"))?;
    for item in values {
        if stream
            || profile != ObservationProfile::MltH264AacMaster
            || item.as_str() != Some("H.26[45] User Data Unregistered SEI message")
        {
            return Err(Error::unsupported(
                "Unreviewed color/presentation side data",
            ));
        }
    }
    Ok(())
}
fn validate_native_input_sources(value: &Value) -> Result<()> {
    let sources = value
        .as_array()
        .filter(|v| v.len() <= 4096)
        .ok_or_else(|| Error::invalid("Original staged source descriptor list required"))?;
    let mut total = 0u64;
    for source in sources {
        closed(source, &["root", "path", "sha256", "bytes"])?;
        if !matches!(text(source, "root")?, "project" | "media" | "output") {
            return Err(Error::invalid("Original staged source root"));
        }
        relative(source, "path")?;
        digest_field(source, "sha256")?;
        let bytes = uint(source, "bytes")?;
        if bytes == 0 || bytes > 256 * 1024 * 1024 {
            return Err(Error::limit("Original staged source size"));
        }
        total = total
            .checked_add(bytes)
            .filter(|v| *v <= MAX_STAGED_SOURCE_BYTES)
            .ok_or_else(|| Error::limit("Original staged source aggregate"))?;
    }
    Ok(())
}
/// The directly consumed FFV1 must be EXACTLY one of two recorded
/// source-pinned original assets. Its SHA/root/path/bytes must all match;
/// a forged or stale source cannot be accepted merely by declaring a kind.
/// The original XML plan remains a separately retained Host artifact.
fn verify_direct_av_source_pin(source: &Value, native_sources: &Value) -> Result<()> {
    let rows = native_sources
        .as_array()
        .filter(|rows| rows.len() == 2)
        .ok_or_else(|| Error::invalid("Direct AV requires exactly two original source pins"))?;
    if uint(source, "source_first_frame")? != 0 {
        return Err(Error::invalid(
            "Direct AV visual source must start at original frame zero",
        ));
    }
    let count = rows
        .iter()
        .filter(|row| {
            ["root", "path", "sha256", "bytes"]
                .iter()
                .all(|field| row.get(*field) == source.get(*field))
        })
        .count();
    if count != 1 {
        return Err(Error::invalid(
            "Direct AV visual original differs from its source pin",
        ));
    }
    Ok(())
}

fn validate_audio_stream(audio: &Value, video_stream: u64) -> Result<()> {
    closed(
        audio,
        &[
            "index",
            "codec",
            "sample_format",
            "sample_rate",
            "channels",
            "channel_layout",
            "time_base_num",
            "time_base_den",
            "start_pts",
            "duration_ts",
            "frame_count",
            "decoded_sample_count",
            "frames",
        ],
    )?;
    let index = uint(audio, "index")?;
    if index > 15
        || index == video_stream
        || text(audio, "codec")? != "aac"
        || text(audio, "sample_format")? != "fltp"
        || uint(audio, "sample_rate")? != 48_000
        || uint(audio, "channels")? != 2
        || text(audio, "channel_layout")? != "stereo"
        || uint(audio, "time_base_num")? != 1
        || uint(audio, "time_base_den")? != 48_000
    {
        return Err(Error::unsupported(
            "Observed master audio is not AAC 48 kHz stereo",
        ));
    }
    for field in ["start_pts", "duration_ts"] {
        if !audio[field].is_null() && audio[field].as_i64().is_none() {
            return Err(Error::invalid(
                "Audio stream clock is not observed integer/null",
            ));
        }
    }
    if audio["duration_ts"].as_i64().is_some_and(|v| v <= 0) {
        return Err(Error::invalid("Observed audio duration"));
    }
    let frames = audio["frames"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 36_000)
        .ok_or_else(|| Error::invalid("Complete audio-frame roster missing"))?;
    if uint(audio, "frame_count")? != frames.len() as u64 {
        return Err(Error::invalid("Audio frame count"));
    }
    let mut total = 0u64;
    let mut previous = None;
    for (i, frame) in frames.iter().enumerate() {
        closed(
            frame,
            &[
                "index",
                "pts",
                "duration",
                "nb_samples",
                "sample_format",
                "channels",
                "channel_layout",
            ],
        )?;
        let pts = frame["pts"]
            .as_i64()
            .ok_or_else(|| Error::invalid("Audio PTS not observed"))?;
        if uint(frame, "index")? != i as u64
            || previous.is_some_and(|p| pts <= p)
            || frame["duration"].as_i64().is_none_or(|v| v <= 0)
            || text(frame, "sample_format")? != "fltp"
            || uint(frame, "channels")? != 2
            || text(frame, "channel_layout")? != "stereo"
        {
            return Err(Error::invalid("Observed audio frame differs"));
        }
        let samples = uint(frame, "nb_samples")?;
        if samples == 0 || samples > 4096 {
            return Err(Error::limit("Decoded AAC frame sample count"));
        }
        total = total
            .checked_add(samples)
            .ok_or_else(|| Error::limit("Audio sample count overflow"))?;
        previous = Some(pts);
    }
    if uint(audio, "decoded_sample_count")? != total {
        return Err(Error::invalid(
            "Decoded audio sample aggregate was replaced",
        ));
    }
    Ok(())
}

pub const SOURCE_POLICY: &str = "motion-canvas-srgb-rgb8-opaque-v1";
pub const RECIPE: &str = "srgb-to-rec709-relative-linear-v1";
pub const ENCODE_FILTER: &str = "format=gbrp,zscale=pin=709:tin=iec61966-2-1:min=gbr:rin=full:p=709:t=709:m=709:r=limited:dither=none:agamma=0,format=yuv444p";
pub const READBACK_FILTER: &str = "zscale=pin=709:tin=709:min=709:rin=limited:p=709:t=709:m=gbr:r=full:dither=none:agamma=0,format=gbrp,format=rgba";
pub const REPORT_LIMIT: usize = 8 * 1024 * 1024;
pub const PNG_LIMIT: usize = 32 * 1024 * 1024;
// Wire limit inherited from the selected complete PNG decoder; the driver
// tests equality against its real decoder. This module never decodes images.
pub const PNG_DECODE_LIMIT: usize = 16 * 1024 * 1024;
pub const MAX_JSON: usize = 1_048_576;
pub const MAX_STAGED_SOURCE_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_VIDEO_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;
// Upper bound for the decoded PNGs a complete observation retains. Since
// schema 3 this covers only the sampled frames, never the whole film.
pub const RETAINED_PNG_LIMIT: u64 = 2 * 1024 * 1024 * 1024;
/// Complete observations decode and digest every frame but retain at most this
/// many decoded PNGs: the first, the last and evenly spaced frames between.
pub const SAMPLED_PNG_FRAMES: u64 = 16;
/// Closed upper bound of one serialized schema-3 frame record.
pub const FRAME_RECORD_BOUND: u64 = 192;
/// Up to two serialized AAC frame records per video frame (>= 24 fps masters).
pub const AUDIO_RECORD_BOUND: u64 = 320;
/// Bound of the complete ffprobe JSON per video frame, including its audio.
pub const PROBE_FRAME_BOUND: u64 = 1024;
/// Frame-side-data records are sparse; real streams carry them on few frames.
pub const MAX_SIDE_DATA_FRAMES: usize = 64;
pub const COMPLETE_SCHEMA: &str = "semwright.complete-frame-observation/3";
pub const FRAME_DIGEST_SOURCE: &str =
    "ffmpeg-framehash-sha256-packed-rgba-rawvideo-same-filter-graph-as-sampled-png";
pub const FRAME_RETENTION: &str = "sampled-decoded-png-first-last-evenly-spaced-v1";
const STRUCTURE_NODE_LIMIT_V3: usize = 400_000;

/// True when the closed schema-1/2 profile still fits: every decoded PNG is
/// retained and the report stays within the one-MiB wire. Such observations
/// keep that exact format; longer films use the sampled schema 3.
pub fn retains_every_frame(width: u32, height: u32, count: u64) -> bool {
    if width == 0 || height == 0 || width > 4096 || height > 4096 || count == 0 {
        return false;
    }
    let row = u64::from(width) * 4 + 1;
    let png = (row + row.div_ceil(4) + 64) * u64::from(height) + 65_536;
    png.checked_mul(count)
        .is_some_and(|retained| retained <= RETAINED_PNG_LIMIT)
        && count * 2048 + 65_536 <= MAX_JSON as u64
}

/// Frames whose decoded PNG is retained: all of them when the schema-1/2
/// profile fits, otherwise the schema-3 sample roster.
pub fn retained_frame_indices(width: u32, height: u32, count: u64) -> Vec<u64> {
    if retains_every_frame(width, height, count) {
        (0..count).collect()
    } else {
        sampled_frame_indices(count)
    }
}

/// Deterministic sample roster: strictly increasing, starts at frame 0 and
/// ends at the last frame. Every frame is sampled when the film is short.
pub fn sampled_frame_indices(count: u64) -> Vec<u64> {
    let samples = count.min(SAMPLED_PNG_FRAMES);
    if samples <= 1 {
        return (0..samples).collect();
    }
    (0..samples)
        .map(|i| i * (count - 1) / (samples - 1))
        .collect()
}

#[derive(Debug)]
pub struct ObservationBudget {
    pub rgba_bytes_per_frame: u64,
    pub png_bytes_upper_bound: u64,
    pub sampled_frames: u64,
    pub retained_png_bytes_upper_bound: u64,
    pub peak_free_bytes: u64,
}
pub fn observation_budget(width: u32, height: u32, count: u64) -> Result<ObservationBudget> {
    if width == 0
        || height == 0
        || width > 4096
        || height > 4096
        || u64::from(width) * u64::from(height) > 8_847_360
        || count == 0
        || count > 36_000
    {
        return Err(Error::invalid(
            "Complete frame observation profile is outside bounds",
        ));
    }
    // RGBA8, one filter byte/row, generous deflate expansion plus per-row IDAT
    // overhead and 64KiB fixed PNG headers. Reviewed FFmpeg PNG encoder + zlib
    // use only Z_NO_FLUSH/Z_FINISH. No ICC/EXIF/other frame side data admitted.
    let row = u64::from(width) * 4 + 1;
    let png = (row + row.div_ceil(4) + 64) * u64::from(height) + 65_536;
    let sampled = if retains_every_frame(width, height, count) {
        count
    } else {
        count.min(SAMPLED_PNG_FRAMES)
    };
    let retained = png
        .checked_mul(sampled)
        .ok_or_else(|| Error::limit("PNG bound overflow"))?;
    // Every frame is still decoded and digested; only its record, the complete
    // probe and the bounded samples are retained.
    let report = count * (FRAME_RECORD_BOUND + AUDIO_RECORD_BOUND)
        + sampled * 512
        + MAX_SIDE_DATA_FRAMES as u64 * 512
        + 131_072;
    let probe = count * PROBE_FRAME_BOUND + 65_536;
    if png > PNG_DECODE_LIMIT as u64
        || retained > RETAINED_PNG_LIMIT
        || report > REPORT_LIMIT as u64
        || probe > REPORT_LIMIT as u64
    {
        return Err(Error::limit(
            "Complete frame observation exceeds the closed report or probe bound",
        ));
    }
    // Spool and published copy may coexist. Include one extra detection frame,
    // full existing input and two existing artifact copies, reports and reserve.
    let peak = retained * 2
        + png
        + MAX_STAGED_SOURCE_BYTES
        + MAX_VIDEO_ARTIFACT_BYTES * 2
        + (REPORT_LIMIT as u64) * 2
        + 64 * 1024 * 1024;
    Ok(ObservationBudget {
        rgba_bytes_per_frame: u64::from(width) * u64::from(height) * 4,
        png_bytes_upper_bound: png,
        sampled_frames: sampled,
        retained_png_bytes_upper_bound: retained,
        peak_free_bytes: peak,
    })
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .ok_or_else(|| {
            Error::new(
                "BackendFailed",
                format!("Decoded observation omitted {key}"),
            )
        })
}
fn uint(v: &Value, key: &str) -> Result<u64> {
    v.get(key).and_then(Value::as_u64).ok_or_else(|| {
        Error::new(
            "BackendFailed",
            format!("Decoded observation omitted {key}"),
        )
    })
}
fn rational(value: &str) -> Result<(i64, i64)> {
    let (n, d) = value
        .split_once('/')
        .ok_or_else(|| Error::invalid("Observed rational format"))?;
    let n: i64 = n
        .parse()
        .map_err(|_| Error::invalid("Observed rational numerator"))?;
    let d: i64 = d
        .parse()
        .map_err(|_| Error::invalid("Observed rational denominator"))?;
    if n <= 0 || d <= 0 || n > 1_000_000_000 || d > 1_000_000_000 {
        return Err(Error::invalid("Observed rational bounds"));
    }
    Ok((n, d))
}
pub fn clock_observation(frames: &[Frame], fps_num: u32, fps_den: u32) -> Result<Value> {
    let first = frames
        .first()
        .ok_or_else(|| Error::invalid("Clock requires observed frames"))?;
    let tn = i128::from(first.time_base_num);
    let td = i128::from(first.time_base_den);
    let denominator = td * i128::from(fps_num);
    let mut endpoint = i64::MIN;
    let mut exact_pts = true;
    let mut exact_durations = true;
    for frame in frames {
        endpoint = endpoint.max(
            frame
                .pts
                .checked_add(frame.duration)
                .ok_or_else(|| Error::limit("Observed endpoint overflow"))?,
        );
        exact_pts &= frame.residual_num == 0;
        exact_durations &=
            i128::from(frame.duration) * tn * i128::from(fps_num) == i128::from(fps_den) * td;
    }
    let residual = i128::from(endpoint) * tn * i128::from(fps_num)
        - (frames.len() as i128) * i128::from(fps_den) * td;
    Ok(
        json!({"exact_pts":exact_pts,"exact_durations":exact_durations,"exact_endpoint":residual==0,
        "endpoint_pts":endpoint,"endpoint_basis":"max-observed-frame-pts-plus-duration",
        "canonical_endpoint_residual_num":residual.to_string(),
        "canonical_endpoint_residual_den":denominator.to_string()}),
    )
}
#[derive(Debug)]
pub struct Frame {
    pub index: u64,
    pub pts: i64,
    pub duration: i64,
    pub presentation: Value,
    pub time_base_num: i64,
    pub time_base_den: i64,
    pub residual_num: i128,
    pub residual_den: i128,
    pub color: Value,
}
#[derive(Debug)]
pub struct DecodedPng {
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
    pub rgba_sha256: String,
    pub alpha_min: u8,
    pub alpha_max: u8,
}
pub fn rgba_roster_digest(frames: &[DecodedPng]) -> Result<String> {
    rgba_sequence_digest(frames.iter().map(|frame| frame.rgba_sha256.as_str()))
}
/// Same sequence algorithm for retained PNGs (schema 1/2) and for streamed
/// per-frame digests (schema 3): NUL-terminated domain, then u64 index and the
/// 32 raw digest bytes of every frame in decode order.
pub fn rgba_sequence_digest<'a>(digests: impl IntoIterator<Item = &'a str>) -> Result<String> {
    let mut h = Sha256::new();
    h.update(b"motionwright.native-rgba-sequence/1\0");
    for (index, digest) in digests.into_iter().enumerate() {
        let raw = hex::decode(digest).map_err(|_| Error::invalid("RGBA digest"))?;
        if raw.len() != 32 {
            return Err(Error::invalid("RGBA digest length"));
        }
        h.update((index as u64).to_be_bytes());
        h.update(&raw);
    }
    Ok(hex::encode(h.finalize()))
}

/// Closed parsed data only. Construction is private, with no Deserialize or
/// authority constructor. A consumer still reopens artifacts through the
/// original Host/Store receipt and verifies every retained PNG.
#[derive(Debug)]
pub struct CompleteObservation {
    document: Value,
    exact_clock: bool,
    profile: ObservationProfile,
}
impl CompleteObservation {
    pub fn document(&self) -> &Value {
        &self.document
    }
    pub fn is_opaque_rec709_ffv1_without_audio_exact_clock(&self) -> bool {
        self.profile != ObservationProfile::MltH264AacMaster && self.exact_clock
    }
    pub fn is_opaque_rec709_h264_aac_with_exact_video_clock(&self) -> bool {
        self.profile == ObservationProfile::MltH264AacMaster && self.exact_clock
    }
    pub fn profile(&self) -> ObservationProfile {
        self.profile
    }
}
fn closed(v: &Value, fields: &[&str]) -> Result<()> {
    let object = v
        .as_object()
        .ok_or_else(|| Error::invalid("Observation object required"))?;
    if object.len() != fields.len() || fields.iter().any(|key| !object.contains_key(*key)) {
        return Err(Error::invalid(
            "Observation fields differ from the closed schema",
        ));
    }
    Ok(())
}
fn digest_field(v: &Value, key: &str) -> Result<()> {
    if !valid_digest(text(v, key)?) {
        return Err(Error::invalid("Observation digest malformed"));
    }
    Ok(())
}
fn relative(v: &Value, key: &str) -> Result<String> {
    let path = v
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::invalid("Observation path missing"))?;
    // Syntax validation only; opening through the authorized pinned Root remains
    // mandatory in the runtime/consumer. No filesystem authority is granted.
    if path.is_empty()
        || path.len() > 4096
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(Error::invalid(
            "Observation path is not bounded relative syntax",
        ));
    }
    Ok(path.to_owned())
}
fn expected_color(v: &Value) -> Result<()> {
    closed(v, &["matrix", "range", "primaries", "transfer"])?;
    if ["matrix", "range", "primaries", "transfer"]
        .iter()
        .any(|key| v.get(*key).and_then(Value::as_u64) != Some(1))
    {
        return Err(Error::new(
            "Unsupported",
            "Observed limited Rec.709 color required",
        ));
    }
    Ok(())
}
fn validate_presentation(v: &Value, stream: bool) -> Result<()> {
    if stream {
        closed(v, &["sample_aspect_ratio", "field_order"])?;
        if !v["field_order"].is_null()
            && !matches!(v["field_order"].as_str(), Some("unknown" | "progressive"))
        {
            return Err(Error::new("Unsupported", "Interlaced stream observation"));
        }
    } else {
        closed(
            v,
            &[
                "sample_aspect_ratio",
                "interlaced_frame",
                "top_field_first",
                "repeat_pict",
                "crop_top",
                "crop_bottom",
                "crop_left",
                "crop_right",
            ],
        )?;
        if uint(v, "interlaced_frame")? != 0
            || uint(v, "repeat_pict")? != 0
            || uint(v, "top_field_first")? > 1
            || ["crop_top", "crop_bottom", "crop_left", "crop_right"]
                .iter()
                .any(|key| v[*key].as_u64() != Some(0))
        {
            return Err(Error::new(
                "Unsupported",
                "Non-progressive or cropped frame observation",
            ));
        }
    }
    if text(v, "sample_aspect_ratio")? != "1:1" {
        return Err(Error::new(
            "Unsupported",
            "Non-square or unknown sample aspect ratio",
        ));
    }
    Ok(())
}
struct SampledContext<'a> {
    width: u32,
    height: u32,
    pixel_format: &'a str,
    chroma: Option<&'a str>,
    time_base: (i64, i64),
    fps: (u64, u64),
    count: u64,
    png_bound: u64,
}

/// Schema 3: every decoded frame has a clock record and an RGBA digest; the
/// per-frame invariants are stated once and the decoded PNGs are a fixed
/// sample whose RGBA digests must equal the streamed digests of those frames.
fn sampled_frame_roster(
    v: &Value,
    profile: ObservationProfile,
    ctx: &SampledContext<'_>,
) -> Result<(Vec<Frame>, u64, bool, String)> {
    let (tn, td) = ctx.time_base;
    let (fpsn, fpsd) = ctx.fps;
    if text(v, "frame_digest_source")? != FRAME_DIGEST_SOURCE
        || text(v, "frame_retention")? != FRAME_RETENTION
    {
        return Err(Error::unsupported(
            "Complete observation frame digest or retention differs",
        ));
    }
    let invariants = &v["frame_invariants"];
    closed(
        invariants,
        &[
            "width",
            "height",
            "pixel_format",
            "chroma_location",
            "time_base_num",
            "time_base_den",
            "color",
            "presentation",
            "alpha_min",
            "alpha_max",
        ],
    )?;
    if uint(invariants, "width")? != u64::from(ctx.width)
        || uint(invariants, "height")? != u64::from(ctx.height)
        || text(invariants, "pixel_format")? != ctx.pixel_format
        || optional_chroma(invariants)? != ctx.chroma
        || uint(invariants, "time_base_num")? != tn as u64
        || uint(invariants, "time_base_den")? != td as u64
        || uint(invariants, "alpha_min")? != 255
        || uint(invariants, "alpha_max")? != 255
    {
        return Err(Error::invalid(
            "Observed frame geometry/clock/opacity invariants differ",
        ));
    }
    expected_color(&invariants["color"])?;
    validate_presentation(&invariants["presentation"], false)?;
    let frames = v["frames"]
        .as_array()
        .filter(|a| a.len() as u64 == ctx.count)
        .ok_or_else(|| Error::invalid("Incomplete observed frame roster"))?;
    let mut clock_frames = Vec::with_capacity(frames.len());
    let mut digests = Vec::with_capacity(frames.len());
    let mut exact = true;
    let mut previous = None;
    for (index, f) in frames.iter().enumerate() {
        closed(f, &["index", "pts", "duration", "rgba_sha256"])?;
        let pts = f["pts"]
            .as_i64()
            .ok_or_else(|| Error::invalid("Actual integer PTS missing"))?;
        if uint(f, "index")? != index as u64 || previous.is_some_and(|p| pts <= p) {
            return Err(Error::invalid("Observed frame index or clock differs"));
        }
        previous = Some(pts);
        let duration = f["duration"]
            .as_i64()
            .filter(|v| *v > 0)
            .ok_or_else(|| Error::invalid("Actual frame duration missing"))?;
        digest_field(f, "rgba_sha256")?;
        let numerator = i128::from(pts) * i128::from(tn) * i128::from(fpsn)
            - (index as i128) * i128::from(fpsd) * i128::from(td);
        let denominator = i128::from(td) * i128::from(fpsn);
        exact &= numerator == 0;
        clock_frames.push(Frame {
            index: index as u64,
            pts,
            duration,
            presentation: Value::Null,
            time_base_num: tn,
            time_base_den: td,
            residual_num: numerator,
            residual_den: denominator,
            color: Value::Null,
        });
        digests.push(text(f, "rgba_sha256")?);
    }
    let side_data = v["frame_side_data"]
        .as_array()
        .filter(|a| a.len() <= MAX_SIDE_DATA_FRAMES)
        .ok_or_else(|| Error::limit("Observed frame side-data roster"))?;
    let mut previous = None;
    for record in side_data {
        closed(record, &["index", "side_data_types"])?;
        let index = uint(record, "index")?;
        if index >= ctx.count
            || previous.is_some_and(|p| index <= p)
            || record["side_data_types"]
                .as_array()
                .is_none_or(|types| types.is_empty())
        {
            return Err(Error::invalid("Observed frame side-data roster differs"));
        }
        validate_side_data_types(&record["side_data_types"], profile, false)?;
        previous = Some(index);
    }
    let samples = v["sampled_frames"]
        .as_array()
        .ok_or_else(|| Error::invalid("Sampled frame roster missing"))?;
    let expected = sampled_frame_indices(ctx.count);
    if samples.len() != expected.len() {
        return Err(Error::invalid("Sampled frame roster differs"));
    }
    let mut total = 0u64;
    for (sample, index) in samples.iter().zip(expected) {
        closed(
            sample,
            &["index", "file", "png_sha256", "png_bytes", "rgba_sha256"],
        )?;
        if uint(sample, "index")? != index
            || text(sample, "file")? != format!("decoded-{index:06}.png")
            || sample["rgba_sha256"].as_str() != Some(digests[index as usize])
        {
            return Err(Error::invalid(
                "Sampled frame does not match its streamed frame digest",
            ));
        }
        digest_field(sample, "png_sha256")?;
        let bytes = uint(sample, "png_bytes")?;
        if bytes <= 8 || bytes > ctx.png_bound || bytes > PNG_DECODE_LIMIT as u64 {
            return Err(Error::limit(
                "Retained PNG bytes outside complete-decoder bounds",
            ));
        }
        total = total
            .checked_add(bytes)
            .ok_or_else(|| Error::limit("Retained PNG sum"))?;
    }
    let roster = rgba_sequence_digest(digests)?;
    Ok((clock_frames, total, exact, roster))
}

fn profile_from_wire(value: &Value) -> Result<ObservationProfile> {
    match text(value, "observation_profile")? {
        "motion-canvas-ffv1-rec709-v1" => Ok(ObservationProfile::MotionCanvasFfv1),
        "mlt-ffv1-visual-rec709-v1" => Ok(ObservationProfile::MltVisualFfv1),
        "mlt-h264-aac-master-rec709-v1" => Ok(ObservationProfile::MltH264AacMaster),
        _ => Err(Error::unsupported("Unknown native observation profile")),
    }
}
/// Parses schema 1/2 (every decoded PNG retained) and schema 3 (every frame
/// digested while decoding, bounded PNG samples retained).
pub fn parse_complete_observation(bytes: &[u8]) -> Result<CompleteObservation> {
    if bytes.is_empty() || bytes.len() > REPORT_LIMIT {
        return Err(Error::limit("Closed observation parser byte budget"));
    }
    let sampled = validate_closed_wire(bytes)?;
    if !sampled && bytes.len() > MAX_JSON {
        return Err(Error::limit("Closed observation parser byte budget"));
    }
    let v: Value = serde_json::from_slice(bytes).map_err(|_| Error::invalid("Observation JSON"))?;
    validate_structure_budget(
        &v,
        if sampled {
            STRUCTURE_NODE_LIMIT_V3
        } else {
            16_384
        },
    )?;
    let profile = match text(&v, "schema")? {
        "semwright.mlt-complete-frame-observation/1" => ObservationProfile::MotionCanvasFfv1,
        "semwright.mlt-complete-frame-observation/2" => match profile_from_wire(&v)? {
            ObservationProfile::MotionCanvasFfv1 => {
                return Err(Error::unsupported("Unknown native observation profile"));
            }
            profile => profile,
        },
        COMPLETE_SCHEMA => profile_from_wire(&v)?,
        _ => return Err(Error::unsupported("Unknown observation schema")),
    };
    let extended = profile.is_native_mlt();
    let direct_av = profile == ObservationProfile::MltH264AacMaster
        && v["source_binding"]["source_kind"].as_str() == Some(MLT_DIRECT_AV_SOURCE_KIND);
    let sampled_fields: &[&str] = if sampled {
        &[
            "observation_profile",
            "clock_scope",
            "frame_invariants",
            "frame_side_data",
            "sampled_frames",
            "frame_digest_source",
            "frame_retention",
        ]
    } else {
        &[]
    };
    let extended_fields: &[&str] = match (sampled, extended) {
        (false, true) => &[
            "observation_profile",
            "native_input_sources",
            "audio_stream",
            "clock_scope",
        ],
        (true, true) => &["native_input_sources", "audio_stream"],
        (_, false) => &[],
    };
    let mut base_fields = vec![
        "schema",
        "source_binding",
        "artifact",
        "source_policy",
        "color_recipe",
        "encoder_filter",
        "decoder",
        "probe",
        "stream",
        "video_streams",
        "audio_streams",
        "canonical_fps_num",
        "canonical_fps_den",
        "frame_count",
        "first_frame",
        "end_frame_exclusive",
        "exact_clock",
        "clock_observation",
        "frames",
        "frame_path_prefix",
        "rgba_conversion",
        "rgba_filter",
        "rgba_transfer",
        "rgba_bytes_per_frame",
        "rgba_sequence_sha256",
        "rgba_sequence_algorithm",
        "retained_png_bytes",
        "alpha_min",
        "alpha_max",
        "all_pixels_opaque",
        "authority_scope",
    ];
    base_fields.extend_from_slice(sampled_fields);
    closed_extended(&v, &base_fields, extended_fields, true)?;
    if (!extended
        && (text(&v, "source_policy")? != SOURCE_POLICY
            || text(&v, "color_recipe")? != RECIPE
            || text(&v, "encoder_filter")? != ENCODE_FILTER))
        || (extended
            && (text(&v, "source_policy")?
                != if direct_av {
                    MLT_DIRECT_AV_SOURCE_POLICY
                } else {
                    MLT_SOURCE_POLICY
                }
                || text(&v, "color_recipe")?
                    != if direct_av {
                        MLT_DIRECT_AV_RECIPE
                    } else {
                        MLT_RECIPE
                    }
                || !v["encoder_filter"].is_null()))
        || text(&v, "rgba_conversion")?
            != "ffmpeg-explicit-bt709-limited-to-bt709-rgb-full-no-transfer-change"
        || text(&v, "rgba_transfer")? != "bt709-nonlinear"
        || text(&v, "rgba_sequence_algorithm")?
            != "motionwright.native-rgba-sequence/1-nul+index-u64be+rgba-sha256-bytes"
        || text(&v, "authority_scope")?
            != "observed data only; original Host/Store/provider-generation/job/source closure is required externally"
    {
        return Err(Error::new(
            "Unsupported",
            "Complete observation profile differs",
        ));
    }
    let source = &v["source_binding"];
    closed(
        source,
        &[
            "source_kind",
            "root",
            "path",
            "sha256",
            "bytes",
            "source_first_frame",
        ],
    )?;
    if text(source, "source_kind")?
        != if direct_av {
            MLT_DIRECT_AV_SOURCE_KIND
        } else if extended {
            "mlt_render_project_bytes"
        } else {
            "motion_canvas_frame_manifest_bytes"
        }
        || !matches!(text(source, "root")?, "project" | "media" | "output")
        || uint(source, "bytes")? == 0
        || uint(source, "bytes")?
            > if direct_av {
                256 * 1024 * 1024
            } else {
                8 * 1024 * 1024
            }
        || uint(source, "source_first_frame")? > 100_000_000
    {
        return Err(Error::invalid("Original source-manifest binding differs"));
    }
    relative(source, "path")?;
    digest_field(source, "sha256")?;
    if sampled && v["clock_scope"] != "decoded-video-frames" {
        return Err(Error::invalid(
            "Master clock scope must be explicit video-only",
        ));
    }
    if extended {
        if v["clock_scope"] != "decoded-video-frames" {
            return Err(Error::invalid(
                "Master clock scope must be explicit video-only",
            ));
        }
        if !direct_av
            && (text(source, "root")? != "output" || uint(source, "source_first_frame")? != 0)
        {
            return Err(Error::invalid("Native XML source binding differs"));
        }
        validate_native_input_sources(&v["native_input_sources"])?;
        if direct_av {
            verify_direct_av_source_pin(source, &v["native_input_sources"])?;
        }
    }
    let artifact = &v["artifact"];
    closed(artifact, &["root", "path", "sha256", "bytes"])?;
    let artifact_path = relative(artifact, "path")?;
    if text(artifact, "root")? != "output"
        || !artifact_path.ends_with(if profile == ObservationProfile::MltH264AacMaster {
            ".mp4"
        } else {
            ".mkv"
        })
        || uint(artifact, "bytes")? == 0
        || uint(artifact, "bytes")? > MAX_VIDEO_ARTIFACT_BYTES
        || v["frame_path_prefix"].as_str() != Some(format!("{artifact_path}.").as_str())
    {
        return Err(Error::invalid("Exact decoded-artifact binding differs"));
    }
    digest_field(artifact, "sha256")?;
    if extended
        && !direct_av
        && source["path"].as_str() != Some(format!("{artifact_path}.native-input.mlt").as_str())
    {
        return Err(Error::invalid(
            "Native input descriptor does not derive from the exact output",
        ));
    }
    let decoder = &v["decoder"];
    closed(decoder, &["name", "version", "executable_sha256"])?;
    if text(decoder, "name")? != "FFmpeg"
        || !text(decoder, "version")?.starts_with("ffmpeg version ")
    {
        return Err(Error::invalid("Decoder identity is not observed FFmpeg"));
    }
    digest_field(decoder, "executable_sha256")?;
    let probe = &v["probe"];
    closed(
        probe,
        &["name", "version", "executable_sha256", "libraries"],
    )?;
    if text(probe, "name")? != "ffprobe" {
        return Err(Error::invalid("Probe identity"));
    }
    text(probe, "version")?;
    digest_field(probe, "executable_sha256")?;
    let libraries = probe["libraries"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 16)
        .ok_or_else(|| Error::invalid("Observed libraries missing"))?;
    let mut names = std::collections::BTreeSet::new();
    for library in libraries {
        closed(library, &["name", "major", "minor", "micro"])?;
        if !names.insert(text(library, "name")?) {
            return Err(Error::invalid("Duplicate observed library"));
        }
        for key in ["major", "minor", "micro"] {
            if uint(library, key)? > u32::MAX as u64 {
                return Err(Error::invalid("Observed library version"));
            }
        }
    }
    let stream = &v["stream"];
    closed_extended(
        stream,
        &[
            "index",
            "codec",
            "pixel_format",
            "width",
            "height",
            "time_base_num",
            "time_base_den",
            "fps_num",
            "fps_den",
            "r_frame_rate_num",
            "r_frame_rate_den",
            "color",
            "presentation",
            "start_pts",
            "duration_ts",
        ],
        &["chroma_location", "side_data_types"],
        extended,
    )?;
    let width =
        u32::try_from(uint(stream, "width")?).map_err(|_| Error::invalid("Observed width"))?;
    let height =
        u32::try_from(uint(stream, "height")?).map_err(|_| Error::invalid("Observed height"))?;
    let count = uint(&v, "frame_count")?;
    let budget = observation_budget(width, height, count)?;
    if text(stream, "codec")? != profile.codec()
        || uint(stream, "index")? > 15
        || uint(&v, "video_streams")? != 1
        || uint(&v, "audio_streams")? != profile.audio_streams()
        || uint(&v, "first_frame")? != 0
        || uint(&v, "end_frame_exclusive")? != count
        || uint(&v, "rgba_bytes_per_frame")? != budget.rgba_bytes_per_frame
        || uint(&v, "alpha_min")? != 255
        || uint(&v, "alpha_max")? != 255
        || v["all_pixels_opaque"].as_bool() != Some(true)
    {
        return Err(Error::new(
            "Unsupported",
            "Complete observed stream is outside the closed profile",
        ));
    }
    let pixel_format = text(stream, "pixel_format")?;
    let chroma = if extended {
        optional_chroma(stream)?
    } else {
        None
    };
    if v["rgba_filter"].as_str() != Some(readback_filter(profile, pixel_format, chroma)?) {
        return Err(Error::invalid(
            "RGBA conversion does not match actual observed chroma sampling",
        ));
    }
    if extended {
        validate_side_data_types(&stream["side_data_types"], profile, true)?;
        if profile == ObservationProfile::MltH264AacMaster {
            validate_audio_stream(&v["audio_stream"], uint(stream, "index")?)?;
        } else if !v["audio_stream"].is_null() {
            return Err(Error::invalid("Unexpected audio observation"));
        }
    }
    expected_color(&stream["color"])?;
    validate_presentation(&stream["presentation"], true)?;
    for key in ["start_pts", "duration_ts"] {
        if !stream[key].is_null() && stream[key].as_i64().is_none() {
            return Err(Error::invalid("Observed stream clock optional integer"));
        }
    }
    if stream["duration_ts"].as_i64().is_some_and(|v| v <= 0) {
        return Err(Error::invalid("Observed stream duration"));
    }
    let (tn, td) = rational(&format!(
        "{}/{}",
        uint(stream, "time_base_num")?,
        uint(stream, "time_base_den")?
    ))?;
    let fpsn = uint(&v, "canonical_fps_num")?;
    let fpsd = uint(&v, "canonical_fps_den")?;
    if fpsn == 0 || fpsn > 120_000 || fpsd == 0 || fpsd > 1001 {
        return Err(Error::invalid("Canonical comparison rate bounds"));
    }
    for (n, d) in [
        ("fps_num", "fps_den"),
        ("r_frame_rate_num", "r_frame_rate_den"),
    ] {
        let (on, od) = rational(&format!("{}/{}", uint(stream, n)?, uint(stream, d)?))?;
        if i128::from(on) * i128::from(fpsd) != i128::from(od) * i128::from(fpsn) {
            return Err(Error::new(
                "Unsupported",
                "Observed fps differs; no clock inference",
            ));
        }
    }
    let (clock_frames, actual_total, mut exact, roster) = if sampled {
        sampled_frame_roster(
            &v,
            profile,
            &SampledContext {
                width,
                height,
                pixel_format,
                chroma,
                time_base: (tn, td),
                fps: (fpsn, fpsd),
                count,
                png_bound: budget.png_bytes_upper_bound,
            },
        )?
    } else {
        let frames = v["frames"]
            .as_array()
            .filter(|a| a.len() as u64 == count)
            .ok_or_else(|| Error::invalid("Incomplete retained frame roster"))?;
        let mut parsed_frames = Vec::with_capacity(frames.len());
        let mut clock_frames = Vec::with_capacity(frames.len());
        let mut actual_total = 0u64;
        let mut exact = true;
        let mut previous = None;
        for (index, f) in frames.iter().enumerate() {
            closed_extended(
                f,
                &[
                    "index",
                    "pts",
                    "duration",
                    "presentation",
                    "time_base_num",
                    "time_base_den",
                    "canonical_residual_num",
                    "canonical_residual_den",
                    "width",
                    "height",
                    "pixel_format",
                    "color",
                    "file",
                    "png_sha256",
                    "png_bytes",
                    "rgba_sha256",
                    "alpha_min",
                    "alpha_max",
                ],
                &["chroma_location", "side_data_types"],
                extended,
            )?;
            let pts = f["pts"]
                .as_i64()
                .ok_or_else(|| Error::invalid("Actual integer PTS missing"))?;
            if uint(f, "index")? != index as u64
                || uint(f, "width")? != u64::from(width)
                || uint(f, "height")? != u64::from(height)
                || text(f, "pixel_format")? != pixel_format
                || uint(f, "time_base_num")? != tn as u64
                || uint(f, "time_base_den")? != td as u64
                || text(f, "file")? != format!("decoded-{index:06}.png")
                || uint(f, "alpha_min")? != 255
                || uint(f, "alpha_max")? != 255
                || previous.is_some_and(|p| pts <= p)
            {
                return Err(Error::invalid(
                    "Retained frame geometry/path/clock/opacity differs",
                ));
            }
            previous = Some(pts);
            let duration = f["duration"]
                .as_i64()
                .filter(|v| *v > 0)
                .ok_or_else(|| Error::invalid("Actual frame duration missing"))?;
            validate_presentation(&f["presentation"], false)?;
            expected_color(&f["color"])?;
            if extended {
                if pixel_format != "yuv444p" && optional_chroma(f)? != chroma {
                    return Err(Error::invalid("Observed frame chroma sampling changed"));
                }
                validate_side_data_types(&f["side_data_types"], profile, false)?;
            }
            let numerator = i128::from(pts) * i128::from(tn) * i128::from(fpsn)
                - (index as i128) * i128::from(fpsd) * i128::from(td);
            let denominator = i128::from(td) * i128::from(fpsn);
            if text(f, "canonical_residual_num")? != numerator.to_string()
                || text(f, "canonical_residual_den")? != denominator.to_string()
            {
                return Err(Error::invalid(
                    "Observed PTS residual was rounded or replaced",
                ));
            }
            exact &= numerator == 0;
            clock_frames.push(Frame {
                index: index as u64,
                pts,
                duration,
                presentation: f["presentation"].clone(),
                time_base_num: tn,
                time_base_den: td,
                residual_num: numerator,
                residual_den: denominator,
                color: f["color"].clone(),
            });
            let bytes = uint(f, "png_bytes")?;
            if bytes <= 8 || bytes > budget.png_bytes_upper_bound || bytes > PNG_DECODE_LIMIT as u64
            {
                return Err(Error::limit(
                    "Retained PNG bytes outside complete-decoder bounds",
                ));
            }
            digest_field(f, "png_sha256")?;
            digest_field(f, "rgba_sha256")?;
            actual_total = actual_total
                .checked_add(bytes)
                .ok_or_else(|| Error::limit("Retained PNG sum"))?;
            parsed_frames.push(DecodedPng {
                file: text(f, "file")?.into(),
                bytes,
                sha256: text(f, "png_sha256")?.into(),
                rgba_sha256: text(f, "rgba_sha256")?.into(),
                alpha_min: 255,
                alpha_max: 255,
            });
        }
        let roster = rgba_roster_digest(&parsed_frames)?;
        (clock_frames, actual_total, exact, roster)
    };
    let actual_clock = clock_observation(&clock_frames, fpsn as u32, fpsd as u32)?;
    if v["clock_observation"] != actual_clock {
        return Err(Error::invalid(
            "Observed clock endpoint or duration exactness was replaced",
        ));
    }
    exact &= actual_clock["exact_durations"] == true && actual_clock["exact_endpoint"] == true;
    if actual_total != uint(&v, "retained_png_bytes")?
        || actual_total > RETAINED_PNG_LIMIT
        || v["exact_clock"].as_bool() != Some(exact)
        || text(&v, "rgba_sequence_sha256")? != roster
    {
        return Err(Error::invalid(
            "Complete decoded aggregate or exact-clock claim differs",
        ));
    }
    Ok(CompleteObservation {
        document: v,
        exact_clock: exact,
        profile,
    })
}

#[cfg(test)]
mod complete_tests {
    use super::*;
    fn document(quantized: bool) -> Value {
        let tb = if quantized { 1000 } else { 30 };
        let pts = if quantized { 33 } else { 1 };
        let rgba = DecodedPng {
            file: "decoded-000000.png".into(),
            bytes: 100,
            sha256: "b".repeat(64),
            rgba_sha256: "a".repeat(64),
            alpha_min: 255,
            alpha_max: 255,
        };
        let roster = rgba_roster_digest(&[
            rgba,
            DecodedPng {
                file: "decoded-000001.png".into(),
                bytes: 100,
                sha256: "b".repeat(64),
                rgba_sha256: "a".repeat(64),
                alpha_min: 255,
                alpha_max: 255,
            },
        ])
        .unwrap();
        let frame = |i: u64, p: i64| {
            json!({"index":i,"pts":p,"duration":pts,"presentation":{"sample_aspect_ratio":"1:1","interlaced_frame":0,"top_field_first":0,"repeat_pict":0,"crop_top":0,"crop_bottom":0,"crop_left":0,"crop_right":0},"time_base_num":1,"time_base_den":tb,
            "canonical_residual_num":(i128::from(p)*30-i128::from(i)*i128::from(tb)).to_string(),
            "canonical_residual_den":(tb*30).to_string(),
            "width":1920,"height":1080,"pixel_format":"yuv444p",
            "color":{"matrix":1,"range":1,"primaries":1,"transfer":1},
            "file":format!("decoded-{i:06}.png"),"png_sha256":"b".repeat(64),"png_bytes":100,
            "rgba_sha256":"a".repeat(64),"alpha_min":255,"alpha_max":255})
        };
        json!({
            "schema":"semwright.mlt-complete-frame-observation/1",
            "source_binding":{"source_kind":"motion_canvas_frame_manifest_bytes","root":"output","path":"manifest.json",
                "sha256":"c".repeat(64),"bytes":123,"source_first_frame":0},
            "artifact":{"root":"output","path":"native.mkv","sha256":"d".repeat(64),"bytes":456},
            "source_policy":SOURCE_POLICY,"color_recipe":RECIPE,"encoder_filter":ENCODE_FILTER,
            "decoder":{"name":"FFmpeg","version":"ffmpeg version synthetic-parser-fixture","executable_sha256":"e".repeat(64)},
            "probe":{"name":"ffprobe","version":"synthetic-parser-fixture","executable_sha256":"f".repeat(64),
                "libraries":[{"name":"libavcodec","major":60,"minor":31,"micro":102}]},
            "stream":{"index":0,"codec":"ffv1","pixel_format":"yuv444p","width":1920,"height":1080,
                "time_base_num":1,"time_base_den":tb,"fps_num":30,"fps_den":1,"r_frame_rate_num":30,"r_frame_rate_den":1,
                "color":{"matrix":1,"range":1,"primaries":1,"transfer":1},"start_pts":null,"duration_ts":null,
                "presentation":{"sample_aspect_ratio":"1:1","field_order":"progressive"}},
            "video_streams":1,"audio_streams":0,"canonical_fps_num":30,"canonical_fps_den":1,
            "frame_count":2,"first_frame":0,"end_frame_exclusive":2,"exact_clock":!quantized,
            "clock_observation":{"exact_pts":!quantized,"exact_durations":!quantized,"exact_endpoint":!quantized,
                "endpoint_pts":pts*2,"endpoint_basis":"max-observed-frame-pts-plus-duration",
                "canonical_endpoint_residual_num":(i128::from(pts)*2*30-2*i128::from(tb)).to_string(),
                "canonical_endpoint_residual_den":(tb*30).to_string()},
            "frames":[frame(0,0),frame(1,pts)],"frame_path_prefix":"native.mkv.",
            "rgba_conversion":"ffmpeg-explicit-bt709-limited-to-bt709-rgb-full-no-transfer-change",
            "rgba_filter":READBACK_FILTER,"rgba_transfer":"bt709-nonlinear","rgba_bytes_per_frame":8_294_400,
            "rgba_sequence_sha256":roster,
            "rgba_sequence_algorithm":"motionwright.native-rgba-sequence/1-nul+index-u64be+rgba-sha256-bytes",
            "retained_png_bytes":200,"alpha_min":255,"alpha_max":255,"all_pixels_opaque":true,
            "authority_scope":"observed data only; original Host/Store/provider-generation/job/source closure is required externally"
        })
    }
    fn parse(v: &Value) -> Result<CompleteObservation> {
        parse_complete_observation(&serde_json::to_vec(v).unwrap())
    }

    fn mlt_document(master: bool, quantized: bool) -> Value {
        let mut v = document(quantized);
        let name = if master { "master.mp4" } else { "visual.mkv" };
        v["schema"] = json!("semwright.mlt-complete-frame-observation/2");
        v["observation_profile"] = json!(if master {
            "mlt-h264-aac-master-rec709-v1"
        } else {
            "mlt-ffv1-visual-rec709-v1"
        });
        v["clock_scope"] = json!("decoded-video-frames");
        v["source_policy"] = json!(MLT_SOURCE_POLICY);
        v["color_recipe"] = json!(MLT_RECIPE);
        v["encoder_filter"] = Value::Null;
        v["source_binding"]["source_kind"] = json!("mlt_render_project_bytes");
        v["source_binding"]["path"] = json!(format!("{name}.native-input.mlt"));
        v["artifact"]["path"] = json!(name);
        v["frame_path_prefix"] = json!(format!("{name}."));
        v["native_input_sources"] = json!([{"root":"output","path":"original-video.mkv",
            "sha256":"1".repeat(64),"bytes":456}]);
        v["stream"]["codec"] = json!(if master { "h264" } else { "ffv1" });
        v["stream"]["pixel_format"] = json!(if master { "yuv420p" } else { "yuv444p" });
        v["stream"]["chroma_location"] = if master { json!("left") } else { Value::Null };
        v["stream"]["side_data_types"] = json!([]);
        for frame in v["frames"].as_array_mut().unwrap() {
            frame["pixel_format"] = json!(if master { "yuv420p" } else { "yuv444p" });
            frame["chroma_location"] = if master { json!("left") } else { Value::Null };
            frame["side_data_types"] = json!([]);
        }
        v["audio_streams"] = json!(u64::from(master));
        v["audio_stream"] = if master {
            json!({"index":1,"codec":"aac","sample_format":"fltp","sample_rate":48000,
                "channels":2,"channel_layout":"stereo","time_base_num":1,"time_base_den":48000,
                "start_pts":0,"duration_ts":2048,"frame_count":2,"decoded_sample_count":2048,
                "frames":[
                    {"index":0,"pts":0,"duration":1024,"nb_samples":1024,
                        "sample_format":"fltp","channels":2,"channel_layout":"stereo"},
                    {"index":1,"pts":1024,"duration":1024,"nb_samples":1024,
                        "sample_format":"fltp","channels":2,"channel_layout":"stereo"}]})
        } else {
            Value::Null
        };
        if master {
            v["rgba_filter"] = json!(READBACK_FILTER_LEFT);
        }
        v
    }

    /// Schema 3 of the same observation: streamed digests for every frame,
    /// invariants stated once and the two frames retained as samples.
    fn sampled_document(profile: ObservationProfile) -> Value {
        let mut v = match profile {
            ObservationProfile::MotionCanvasFfv1 => document(false),
            ObservationProfile::MltVisualFfv1 => mlt_document(false, false),
            ObservationProfile::MltH264AacMaster => mlt_document(true, false),
        };
        let extended = profile.is_native_mlt();
        let frames = v["frames"].as_array().unwrap().clone();
        let first = &frames[0];
        v["schema"] = json!(COMPLETE_SCHEMA);
        v["observation_profile"] = json!(profile.wire_name());
        v["clock_scope"] = json!("decoded-video-frames");
        v["frame_invariants"] = json!({
            "width":first["width"],"height":first["height"],"pixel_format":first["pixel_format"],
            "chroma_location":if extended {first["chroma_location"].clone()} else {Value::Null},
            "time_base_num":first["time_base_num"],"time_base_den":first["time_base_den"],
            "color":first["color"],"presentation":first["presentation"],
            "alpha_min":255,"alpha_max":255});
        v["frames"] = json!(
            frames
                .iter()
                .map(|f| json!({"index":f["index"],"pts":f["pts"],
            "duration":f["duration"],"rgba_sha256":f["rgba_sha256"]}))
                .collect::<Vec<_>>()
        );
        v["sampled_frames"] = json!(
            frames
                .iter()
                .map(|f| json!({"index":f["index"],"file":f["file"],
            "png_sha256":f["png_sha256"],"png_bytes":f["png_bytes"],
            "rgba_sha256":f["rgba_sha256"]}))
                .collect::<Vec<_>>()
        );
        v["frame_side_data"] = json!([]);
        v["frame_digest_source"] = json!(FRAME_DIGEST_SOURCE);
        v["frame_retention"] = json!(FRAME_RETENTION);
        v
    }

    #[test]
    fn sampled_schema_parses_every_profile_with_bounded_samples() {
        for profile in [
            ObservationProfile::MotionCanvasFfv1,
            ObservationProfile::MltVisualFfv1,
            ObservationProfile::MltH264AacMaster,
        ] {
            let parsed = parse(&sampled_document(profile)).unwrap();
            assert_eq!(parsed.profile(), profile);
        }
        let mut master = sampled_document(ObservationProfile::MltH264AacMaster);
        master["frame_side_data"] = json!([{"index":0,
            "side_data_types":["H.26[45] User Data Unregistered SEI message"]}]);
        assert!(parse(&master).is_ok());
    }

    #[test]
    fn sampled_schema_rejects_replaced_digests_rosters_and_invariants() {
        let profile = ObservationProfile::MltVisualFfv1;
        let reject = |change: &dyn Fn(&mut Value)| {
            let mut v = sampled_document(profile);
            change(&mut v);
            assert!(parse(&v).is_err(), "{v}");
        };
        // A sample must carry the streamed digest of its own frame.
        reject(&|v| v["sampled_frames"][1]["rgba_sha256"] = json!("9".repeat(64)));
        reject(&|v| v["frames"][1]["rgba_sha256"] = json!("9".repeat(64)));
        // The sample roster is fixed: no missing, reordered or renamed sample.
        reject(&|v| {
            v["sampled_frames"].as_array_mut().unwrap().pop();
        });
        reject(&|v| v["sampled_frames"][1]["index"] = json!(0));
        reject(&|v| v["sampled_frames"][1]["file"] = json!("decoded-000009.png"));
        reject(&|v| v["sampled_frames"][1]["png_bytes"] = json!(8));
        // Every frame stays in the clock roster, in order.
        reject(&|v| {
            v["frames"].as_array_mut().unwrap().pop();
        });
        reject(&|v| v["frames"][1]["pts"] = json!(0));
        reject(&|v| v["frames"][1]["index"] = json!(5));
        reject(&|v| v["frames"][0]["png_sha256"] = json!("b".repeat(64)));
        // Invariants bind the stream and the closed opacity/color profile.
        reject(&|v| v["frame_invariants"]["pixel_format"] = json!("yuv420p"));
        reject(&|v| v["frame_invariants"]["alpha_min"] = json!(0));
        reject(&|v| v["frame_invariants"]["color"]["range"] = json!(2));
        reject(&|v| v["frame_invariants"]["presentation"]["interlaced_frame"] = json!(1));
        reject(&|v| v["frame_invariants"]["time_base_den"] = json!(1000));
        // Side data is only the reviewed H.264 SEI and only on known frames.
        reject(&|v| {
            v["frame_side_data"] = json!([{"index":0,"side_data_types":["H.26[45] User Data Unregistered SEI message"]}])
        });
        reject(&|v| v["frame_side_data"] = json!([{"index":0,"side_data_types":[]}]));
        // Closed provenance strings and aggregates.
        reject(&|v| v["frame_digest_source"] = json!("png-decoder"));
        reject(&|v| v["frame_retention"] = json!("all"));
        reject(&|v| v["retained_png_bytes"] = json!(201));
        reject(&|v| v["rgba_sequence_sha256"] = json!("9".repeat(64)));
        reject(&|v| v["clock_scope"] = json!("container"));
        reject(&|v| v["observation_profile"] = json!("motion-canvas-ffv1-rec709-v1"));
        reject(&|v| v["unknown"] = json!(1));
        reject(&|v| {
            v.as_object_mut().unwrap().remove("frame_invariants");
        });
        // Legacy schema 2 never names the Motion Canvas profile.
        let mut legacy = document(false);
        legacy["schema"] = json!("semwright.mlt-complete-frame-observation/2");
        legacy["observation_profile"] = json!("motion-canvas-ffv1-rec709-v1");
        assert!(parse(&legacy).is_err());
    }

    fn long_sampled_document(count: u64) -> Vec<u8> {
        let mut v = sampled_document(ObservationProfile::MltVisualFfv1);
        let digests = (0..count)
            .map(|i| format!("{:064x}", i + 1))
            .collect::<Vec<_>>();
        v["frames"] = json!(
            (0..count)
                .map(|i| json!({"index":i,"pts":i,"duration":1,
            "rgba_sha256":digests[i as usize]}))
                .collect::<Vec<_>>()
        );
        let indices = sampled_frame_indices(count);
        v["sampled_frames"] = json!(
            indices
                .iter()
                .map(|i| json!({"index":i,
            "file":format!("decoded-{i:06}.png"),"png_sha256":"b".repeat(64),"png_bytes":100,
            "rgba_sha256":digests[*i as usize]}))
                .collect::<Vec<_>>()
        );
        v["retained_png_bytes"] = json!(100 * indices.len() as u64);
        v["frame_count"] = json!(count);
        v["end_frame_exclusive"] = json!(count);
        v["rgba_sequence_sha256"] =
            json!(rgba_sequence_digest(digests.iter().map(String::as_str)).unwrap());
        v["clock_observation"]["endpoint_pts"] = json!(count);
        v["clock_observation"]["canonical_endpoint_residual_num"] = json!("0");
        serde_json::to_vec(&v).unwrap()
    }

    #[test]
    fn sampled_schema_parses_the_frame_ceiling_and_rejects_beyond_it() {
        // The 1080p ceiling (about 4.5 minutes at 30 fps) exceeds the legacy
        // 16,384-node wire; one frame more is outside the closed budget.
        let bytes = long_sampled_document(8_128);
        let parsed = parse_complete_observation(&bytes).unwrap();
        assert_eq!(parsed.document()["frame_count"], 8_128);
        assert!(parsed.is_opaque_rec709_ffv1_without_audio_exact_clock());
        assert!(parse_complete_observation(&long_sampled_document(8_129)).is_err());
    }

    #[test]
    fn direct_av_visual_origin_is_exactly_one_of_two_pinned_source_artifacts() {
        let mut valid = mlt_document(true, false);
        valid["source_policy"] = json!(MLT_DIRECT_AV_SOURCE_POLICY);
        valid["color_recipe"] = json!(MLT_DIRECT_AV_RECIPE);
        valid["source_binding"] = json!({
            "source_kind":MLT_DIRECT_AV_SOURCE_KIND,
            "root":"media","path":"source-ffv1.mkv",
            "sha256":"1".repeat(64),"bytes":456,"source_first_frame":0
        });
        valid["native_input_sources"] = json!([
            {"root":"media","path":"source-ffv1.mkv","sha256":"1".repeat(64),"bytes":456},
            {"root":"media","path":"distinct-stereo.wav","sha256":"2".repeat(64),"bytes":211_278}
        ]);
        assert!(parse(&valid).is_ok(), "both exact source pins are required");
        assert!(
            parse(&mlt_document(true, false)).is_ok(),
            "existing MLT XML source remains valid"
        );

        let mut changed = valid.clone();
        changed["source_binding"]["sha256"] = json!("3".repeat(64));
        assert!(parse(&changed).is_err(), "unowned source SHA rejected");

        let mut changed = valid.clone();
        changed["source_binding"]["path"] = json!("other-ffv1.mkv");
        assert!(parse(&changed).is_err(), "unowned source path rejected");

        let mut changed = valid.clone();
        changed["source_binding"]["bytes"] = json!(455);
        assert!(parse(&changed).is_err(), "unowned source length rejected");

        let mut changed = valid.clone();
        changed["native_input_sources"] = json!([{
            "root":"media","path":"source-ffv1.mkv",
            "sha256":"1".repeat(64),"bytes":456
        }]);
        assert!(
            parse(&changed).is_err(),
            "missing original stereo source denied"
        );

        let mut changed = valid.clone();
        changed["source_binding"]["source_first_frame"] = json!(1);
        assert!(parse(&changed).is_err(), "source time shift denied");

        let mut changed = valid.clone();
        changed["source_binding"]["bytes"] = json!(256 * 1024 * 1024 + 1_u64);
        assert!(parse(&changed).is_err(), "source size budget denied");

        let mut changed = valid.clone();
        changed["source_policy"] = json!(MLT_SOURCE_POLICY);
        assert!(
            parse(&changed).is_err(),
            "XML policy cannot pretend to be direct FFmpeg"
        );

        let mut changed = valid.clone();
        changed["color_recipe"] = json!(MLT_RECIPE);
        assert!(
            parse(&changed).is_err(),
            "MLT recipe cannot pretend to be direct FFmpeg"
        );

        let mut changed = valid.clone();
        changed["observation_profile"] = json!(ObservationProfile::MltVisualFfv1.wire_name());
        assert!(
            parse(&changed).is_err(),
            "FFV1-only MLT observation cannot claim direct AAC mux"
        );
    }

    #[test]
    fn readback_negotiates_planar_rgb_before_packed_rgba() {
        for (profile, pixel_format, chroma) in [
            (ObservationProfile::MotionCanvasFfv1, "yuv444p", None),
            (ObservationProfile::MltVisualFfv1, "yuv444p", None),
            (ObservationProfile::MltVisualFfv1, "yuv422p", Some("left")),
            (ObservationProfile::MltVisualFfv1, "yuv420p", Some("left")),
            (
                ObservationProfile::MltH264AacMaster,
                "yuv420p",
                Some("left"),
            ),
        ] {
            let selected = readback_filter(profile, pixel_format, chroma).unwrap();
            let filters = selected.split(',').collect::<Vec<_>>();
            assert_eq!(filters.len(), 3);
            assert_eq!(&filters[1..], &["format=gbrp", "format=rgba"]);
            let mut conversion = "zscale=pin=709:tin=709:min=709:rin=limited:p=709:t=709:m=gbr:r=full:dither=none:agamma=0".to_owned();
            if chroma == Some("left") {
                conversion.push_str(":chromalin=left");
            }
            assert_eq!(filters[0], conversion);
        }
    }

    #[test]
    fn complete_observation_rejects_the_old_unnegotiated_rgb_filter() {
        for mut value in [
            document(false),
            mlt_document(false, false),
            mlt_document(true, false),
        ] {
            assert!(parse(&value).is_ok());
            let original = value["rgba_filter"].as_str().unwrap();
            let old = original.replace(",format=gbrp,format=rgba", ",format=rgba");
            assert_ne!(old, original);
            value["rgba_filter"] = json!(old);
            assert!(parse(&value).is_err());
        }
    }

    #[test]
    fn native_visual_keeps_xml_and_quantized_video_clock_without_retiming() {
        let v = mlt_document(false, true);
        let observed = parse(&v).unwrap();
        assert_eq!(observed.profile(), ObservationProfile::MltVisualFfv1);
        assert_eq!(
            observed.document()["source_binding"]["path"],
            "visual.mkv.native-input.mlt"
        );
        assert_eq!(observed.document()["frames"][1]["pts"], 33);
        assert!(!observed.is_opaque_rec709_ffv1_without_audio_exact_clock());
        assert!(observed.document()["audio_stream"].is_null());
    }
    #[test]
    fn master_records_audio_separately_from_exact_video_clock() {
        let v = mlt_document(true, false);
        let observed = parse(&v).unwrap();
        assert_eq!(observed.profile(), ObservationProfile::MltH264AacMaster);
        assert!(observed.is_opaque_rec709_h264_aac_with_exact_video_clock());
        assert!(!observed.is_opaque_rec709_ffv1_without_audio_exact_clock());
        assert_eq!(
            observed.document()["audio_stream"]["frames"][1]["pts"],
            1024
        );
        assert_eq!(observed.document()["clock_scope"], "decoded-video-frames");
        // This synthetic observation deliberately does not assert that its AAC
        // duration equals the video duration. AV acceptance remains external.
        assert_eq!(
            observed.document()["audio_stream"]["decoded_sample_count"],
            2048
        );
    }
    #[test]
    fn native_xml_source_identity_and_staged_sources_cannot_be_substituted() {
        for replacement in [
            json!("caller_scene"),
            json!("motion_canvas_frame_manifest_bytes"),
        ] {
            let mut v = mlt_document(false, false);
            v["source_binding"]["source_kind"] = replacement;
            assert!(parse(&v).is_err());
        }
        let mut v = mlt_document(false, false);
        v["source_binding"]["path"] = json!("other.mlt");
        assert!(parse(&v).is_err());
        let mut v = mlt_document(false, false);
        v["native_input_sources"][0]["sha256"] = json!("bad");
        assert!(parse(&v).is_err());
        let mut v = mlt_document(false, false);
        v["native_input_sources"][0]["path"] = json!("../original.mkv");
        assert!(parse(&v).is_err());
        let mut v = mlt_document(false, false);
        v["source_binding"]["source_first_frame"] = json!(1);
        assert!(parse(&v).is_err());
    }
    #[test]
    fn actual_chroma_location_and_frame_presentation_are_not_defaulted() {
        for bad in [Value::Null, json!("unspecified"), json!("center")] {
            let mut v = mlt_document(true, false);
            v["stream"]["chroma_location"] = bad;
            assert!(parse(&v).is_err());
        }
        let mut v = mlt_document(true, false);
        v["frames"][1]["chroma_location"] = json!("center");
        assert!(parse(&v).is_err());
        let mut v = mlt_document(true, false);
        v["frames"][1]["presentation"]["sample_aspect_ratio"] = json!("N/A");
        assert!(parse(&v).is_err());
        let mut v = mlt_document(false, false);
        v["stream"]["pixel_format"] = json!("yuv422p");
        v["stream"]["chroma_location"] = json!("left");
        for f in v["frames"].as_array_mut().unwrap() {
            f["pixel_format"] = json!("yuv422p");
            f["chroma_location"] = json!("left");
        }
        v["rgba_filter"] = json!(READBACK_FILTER_LEFT);
        assert!(parse(&v).is_ok());
    }
    #[test]
    fn unregistered_h264_sei_is_retained_but_color_side_data_is_rejected() {
        let mut v = mlt_document(true, false);
        v["frames"][0]["side_data_types"] = json!(["H.26[45] User Data Unregistered SEI message"]);
        assert_eq!(
            parse(&v).unwrap().document()["frames"][0]["side_data_types"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        for bad in [
            "ICC profile",
            "Mastering display metadata",
            "Content light level metadata",
            "unknown",
        ] {
            v["frames"][0]["side_data_types"] = json!([bad]);
            assert!(parse(&v).is_err());
        }
        let mut v = mlt_document(false, false);
        v["frames"][0]["side_data_types"] = json!(["H.26[45] User Data Unregistered SEI message"]);
        assert!(parse(&v).is_err());
    }
    #[test]
    fn all_decoded_aac_frames_must_keep_observed_count_clock_and_layout() {
        for (field, bad) in [
            ("pts", Value::Null),
            ("pts", json!(0)),
            ("duration", json!(0)),
            ("channels", json!(1)),
            ("sample_format", json!("unknown")),
            ("nb_samples", json!(0)),
        ] {
            let mut v = mlt_document(true, false);
            v["audio_stream"]["frames"][1][field] = bad;
            assert!(parse(&v).is_err(), "{field}");
        }
        let mut v = mlt_document(true, false);
        v["audio_stream"]["decoded_sample_count"] = json!(2047);
        assert!(parse(&v).is_err());
        let mut v = mlt_document(true, false);
        v["audio_stream"]["index"] = json!(0);
        assert!(parse(&v).is_err());
        let mut v = mlt_document(true, false);
        v["audio_stream"]["codec"] = json!("opus");
        assert!(parse(&v).is_err());
    }
    #[test]
    fn native_wire_requires_video_clock_scope_and_rejects_duplicate_audio_fields() {
        let mut v = mlt_document(true, false);
        v.as_object_mut().unwrap().remove("clock_scope");
        assert!(parse(&v).is_err());
        let mut v = mlt_document(true, false);
        v["clock_scope"] = json!("all-audio-video");
        assert!(parse(&v).is_err());
        let valid = serde_json::to_string(&mlt_document(true, false)).unwrap();
        let duplicate = valid.replacen(
            "\"nb_samples\":1024",
            "\"nb_samples\":1024,\"nb_samples\":1024",
            1,
        );
        assert_ne!(duplicate, valid);
        assert!(parse_complete_observation(duplicate.as_bytes()).is_err());
        let mut legacy = document(false);
        legacy["observation_profile"] = json!("mlt-ffv1-visual-rec709-v1");
        assert!(parse(&legacy).is_err());
    }
    #[test]
    fn film180_complete_master_report_fits_the_existing_parser_budget() {
        let mut v = mlt_document(true, false);
        let prototype = v["frames"][0].clone();
        let mut decoded = Vec::new();
        let mut frames = Vec::new();
        for i in 0u64..180 {
            let mut frame = prototype.clone();
            frame["index"] = json!(i);
            frame["pts"] = json!(i);
            frame["file"] = json!(format!("decoded-{i:06}.png"));
            frames.push(frame);
            decoded.push(DecodedPng {
                file: format!("decoded-{i:06}.png"),
                bytes: 100,
                sha256: "b".repeat(64),
                rgba_sha256: "a".repeat(64),
                alpha_min: 255,
                alpha_max: 255,
            });
        }
        v["frames"] = json!(frames);
        v["frame_count"] = json!(180);
        v["end_frame_exclusive"] = json!(180);
        v["retained_png_bytes"] = json!(18_000);
        v["rgba_sequence_sha256"] = json!(rgba_roster_digest(&decoded).unwrap());
        v["clock_observation"]["endpoint_pts"] = json!(180);
        let audio = (0u64..283)
            .map(|i| {
                json!({"index":i,"pts":i*1024,"duration":1024,"nb_samples":1024,
            "sample_format":"fltp","channels":2,"channel_layout":"stereo"})
            })
            .collect::<Vec<_>>();
        v["audio_stream"]["frames"] = json!(audio);
        v["audio_stream"]["frame_count"] = json!(283);
        v["audio_stream"]["decoded_sample_count"] = json!(283 * 1024);
        v["audio_stream"]["duration_ts"] = json!(288000);
        let bytes = serde_json::to_vec(&v).unwrap();
        assert!(bytes.len() < MAX_JSON);
        let observed = parse_complete_observation(&bytes).unwrap();
        assert_eq!(observed.document()["frames"].as_array().unwrap().len(), 180);
        assert_eq!(
            observed.document()["audio_stream"]["frames"]
                .as_array()
                .unwrap()
                .len(),
            283
        );
    }

    #[test]
    fn portable_wire_rejects_duplicate_top_level_and_nested_fields() {
        let valid = serde_json::to_string(&document(false)).unwrap();
        for (needle, duplicate) in [
            ("\"frame_count\":2", "\"frame_count\":2,\"frame_count\":2"),
            ("\"transfer\":1", "\"transfer\":1,\"transfer\":1"),
            (
                "\"start_pts\":null",
                "\"start_pts\":null,\"start_pts\":null",
            ),
            (
                "\"path\":\"manifest.json\"",
                "\"path\":\"manifest.json\",\"path\":\"manifest.json\"",
            ),
        ] {
            assert!(valid.contains(needle));
            let bytes = valid.replacen(needle, duplicate, 1).into_bytes();
            assert!(parse_complete_observation(&bytes).is_err(), "{needle}");
        }
    }
    #[test]
    fn portable_wire_rejects_nested_unknown_and_wrong_types() {
        for (field, value) in [
            ("matrix", json!("1")),
            ("transfer", json!(null)),
            ("hidden_profile", json!("display-p3")),
        ] {
            let mut v = document(false);
            v["frames"][0]["color"][field] = value;
            assert!(parse(&v).is_err(), "{field}");
        }
        let mut v = document(false);
        v["stream"]["start_pts"] = json!("0");
        assert!(parse(&v).is_err());
    }
    #[test]
    fn portable_wire_paths_are_data_without_traversal_or_uri_syntax() {
        for path in [
            "",
            "../manifest.json",
            "a//manifest.json",
            "C:/manifest.json",
            "\\\\host\\manifest.json",
            "/manifest.json",
            "a/./manifest.json",
            "file:manifest.json",
            "a\u{0000}.json",
        ] {
            let mut v = document(false);
            v["source_binding"]["path"] = json!(path);
            assert!(parse(&v).is_err(), "{path:?}");
        }
        let mut v = document(false);
        v["source_binding"]["path"] = json!("native/source/manifest.json");
        assert!(parse(&v).is_ok());
    }
    #[test]
    fn portable_complete_profile_retains_bounded_samples_for_long_films() {
        // Films that fit the schema-1/2 profile keep every PNG and its budget.
        let budget = observation_budget(1920, 1080, 180).unwrap();
        assert!(retains_every_frame(1920, 1080, 180));
        assert_eq!(budget.rgba_bytes_per_frame * 180, 1_492_992_000);
        assert_eq!(budget.sampled_frames, 180);
        assert_eq!(budget.retained_png_bytes_upper_bound, 1_890_866_880);
        assert_eq!(budget.peak_free_bytes, 7_097_350_128);
        assert!(retains_every_frame(1920, 1080, 204));
        assert!(!retains_every_frame(1920, 1080, 205));
        // Longer films retain the sample roster at a fixed disk peak.
        let film = observation_budget(1920, 1080, 540).unwrap();
        assert_eq!(film.png_bytes_upper_bound, 10_504_816);
        assert_eq!(film.sampled_frames, SAMPLED_PNG_FRAMES);
        assert_eq!(film.retained_png_bytes_upper_bound, 168_077_056);
        assert_eq!(film.peak_free_bytes, 3_651_770_480);
        let ceiling = observation_budget(1920, 1080, 8_128).unwrap();
        assert_eq!(ceiling.peak_free_bytes, film.peak_free_bytes);
        assert!(observation_budget(1920, 1080, 8_129).is_err());
        assert!(observation_budget(1920, 1080, 36_000).is_err());
        assert!(observation_budget(0, 1080, 180).is_err());
        let short = observation_budget(32, 32, 3).unwrap();
        assert_eq!(short.sampled_frames, 3);
        assert_eq!(
            short.retained_png_bytes_upper_bound,
            3 * short.png_bytes_upper_bound
        );
    }
    #[test]
    fn sampled_roster_is_first_last_and_strictly_increasing() {
        assert_eq!(sampled_frame_indices(1), vec![0]);
        assert_eq!(sampled_frame_indices(3), vec![0, 1, 2]);
        assert_eq!(sampled_frame_indices(16), (0..16).collect::<Vec<_>>());
        for count in [17, 31, 540, 8_128, 36_000] {
            let roster = sampled_frame_indices(count);
            assert_eq!(roster.len() as u64, SAMPLED_PNG_FRAMES);
            assert_eq!(roster[0], 0);
            assert_eq!(*roster.last().unwrap(), count - 1);
            assert!(roster.windows(2).all(|w| w[0] < w[1]));
        }
        assert_eq!(
            sampled_frame_indices(540),
            vec![
                0, 35, 71, 107, 143, 179, 215, 251, 287, 323, 359, 395, 431, 467, 503, 539
            ]
        );
    }
    #[test]
    fn portable_wire_preserves_byte_structure_budgets() {
        assert!(parse_complete_observation(&[]).is_err());
        assert!(parse_complete_observation(&vec![b' '; MAX_JSON + 1]).is_err());
        let oversized = json!(vec![Value::Null; 16_384]);
        assert!(validate_structure_budget(&oversized, 16_384).is_err());
        let mut deep = Value::Null;
        for _ in 0..41 {
            deep = json!([deep]);
        }
        assert!(validate_structure_budget(&deep, 16_384).is_err());
    }
    #[test]
    fn public_parser_preserves_quantized_pts_without_admission() {
        let exact = parse(&document(false)).unwrap();
        assert!(exact.is_opaque_rec709_ffv1_without_audio_exact_clock());
        let observed = parse(&document(true)).unwrap();
        assert!(!observed.is_opaque_rec709_ffv1_without_audio_exact_clock());
        assert_eq!(observed.document()["frames"][1]["pts"], 33);
        assert_eq!(
            observed.document()["frames"][1]["canonical_residual_num"],
            "-10"
        );
    }
    #[test]
    fn public_parser_rejects_missing_frame_color_and_forged_exact_clock() {
        let mut v = document(false);
        v["frames"][1]["color"]["transfer"] = Value::Null;
        assert!(parse(&v).is_err());
        let mut v = document(true);
        v["exact_clock"] = json!(true);
        assert!(parse(&v).is_err());
        let mut v = document(true);
        v["frames"][1]["canonical_residual_num"] = json!("0");
        assert!(parse(&v).is_err());
        let mut v = document(false);
        v["rgba_transfer"] = json!("srgb");
        assert!(parse(&v).is_err());
    }
    #[test]
    fn public_parser_rejects_alternate_png_paths_and_roster() {
        let mut v = document(false);
        v["frame_path_prefix"] = json!("other.mkv.");
        assert!(parse(&v).is_err());
        let mut v = document(false);
        v["frames"][0]["file"] = json!("../decoded-000000.png");
        assert!(parse(&v).is_err());
        let mut v = document(false);
        v["frames"][1]["rgba_sha256"] = json!("0".repeat(64));
        assert!(parse(&v).is_err());
        let mut v = document(false);
        v["retained_png_bytes"] = json!(199);
        assert!(parse(&v).is_err());
    }
    #[test]
    fn public_parser_rejects_extra_fields_audio_and_probe_only_json() {
        let mut v = document(false);
        v["caller_approved"] = json!(true);
        assert!(parse(&v).is_err());
        let mut v = document(false);
        v["audio_streams"] = json!(1);
        assert!(parse(&v).is_err());
        assert!(parse_complete_observation(br#"{"frames":[],"streams":[]}"#).is_err());
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Returns true for the schema-3 sampled wire. Schema detection reads only the
/// single `schema` key; the complete closed wire is then enforced.
fn validate_closed_wire(bytes: &[u8]) -> Result<bool> {
    let closed_error =
        || Error::invalid("Closed observation wire has duplicate, unknown or malformed fields");
    let schema: wire::SchemaOnly = serde_json::from_slice(bytes).map_err(|_| closed_error())?;
    if schema.schema == COMPLETE_SCHEMA {
        let _: wire::SampledDocument = serde_json::from_slice(bytes).map_err(|_| closed_error())?;
        Ok(true)
    } else {
        let _: wire::Document = serde_json::from_slice(bytes).map_err(|_| closed_error())?;
        Ok(false)
    }
}

fn validate_structure_budget(value: &Value, node_limit: usize) -> Result<()> {
    let mut pending = vec![(value, 0usize)];
    let mut nodes = 0usize;
    while let Some((value, depth)) = pending.pop() {
        nodes += 1;
        if depth > 40 || nodes > node_limit {
            return Err(Error::limit("Observation JSON structure budget"));
        }
        match value {
            Value::Array(values) => pending.extend(values.iter().map(|v| (v, depth + 1))),
            Value::Object(values) => pending.extend(values.values().map(|v| (v, depth + 1))),
            _ => {}
        }
    }
    Ok(())
}

// Private transport structs are duplicate-key/type guards, not authority or
// construction APIs. All values survive byte parsing unmodified in document().
#[allow(dead_code)]
mod wire {
    use super::Deserialize;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct Document {
        observation_profile: Option<String>,
        clock_scope: Option<String>,
        native_input_sources: Option<Vec<Artifact>>,
        audio_stream: Option<Audio>,
        schema: String,
        source_binding: SourceBinding,
        artifact: Artifact,
        source_policy: String,
        color_recipe: String,
        encoder_filter: Option<String>,
        decoder: Decoder,
        probe: Probe,
        stream: Stream,
        video_streams: u64,
        audio_streams: u64,
        canonical_fps_num: u64,
        canonical_fps_den: u64,
        frame_count: u64,
        first_frame: u64,
        end_frame_exclusive: u64,
        exact_clock: bool,
        clock_observation: Clock,
        frames: Vec<Frame>,
        frame_path_prefix: String,
        rgba_conversion: String,
        rgba_filter: String,
        rgba_transfer: String,
        rgba_bytes_per_frame: u64,
        rgba_sequence_sha256: String,
        rgba_sequence_algorithm: String,
        retained_png_bytes: u64,
        alpha_min: u64,
        alpha_max: u64,
        all_pixels_opaque: bool,
        authority_scope: String,
    }
    #[derive(Deserialize)]
    pub(super) struct SchemaOnly {
        pub(super) schema: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct SampledDocument {
        observation_profile: String,
        clock_scope: String,
        native_input_sources: Option<Vec<Artifact>>,
        audio_stream: Option<Audio>,
        schema: String,
        source_binding: SourceBinding,
        artifact: Artifact,
        source_policy: String,
        color_recipe: String,
        encoder_filter: Option<String>,
        decoder: Decoder,
        probe: Probe,
        stream: Stream,
        video_streams: u64,
        audio_streams: u64,
        canonical_fps_num: u64,
        canonical_fps_den: u64,
        frame_count: u64,
        first_frame: u64,
        end_frame_exclusive: u64,
        exact_clock: bool,
        clock_observation: Clock,
        frame_invariants: FrameInvariants,
        frames: Vec<SampledFrame>,
        frame_side_data: Vec<FrameSideData>,
        sampled_frames: Vec<SampledPng>,
        frame_digest_source: String,
        frame_retention: String,
        frame_path_prefix: String,
        rgba_conversion: String,
        rgba_filter: String,
        rgba_transfer: String,
        rgba_bytes_per_frame: u64,
        rgba_sequence_sha256: String,
        rgba_sequence_algorithm: String,
        retained_png_bytes: u64,
        alpha_min: u64,
        alpha_max: u64,
        all_pixels_opaque: bool,
        authority_scope: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FrameInvariants {
        width: u64,
        height: u64,
        pixel_format: String,
        chroma_location: Option<String>,
        time_base_num: u64,
        time_base_den: u64,
        color: Color,
        presentation: FramePresentation,
        alpha_min: u64,
        alpha_max: u64,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SampledFrame {
        index: u64,
        pts: i64,
        duration: i64,
        rgba_sha256: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FrameSideData {
        index: u64,
        side_data_types: Vec<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SampledPng {
        index: u64,
        file: String,
        png_sha256: String,
        png_bytes: u64,
        rgba_sha256: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SourceBinding {
        source_kind: String,
        root: String,
        path: String,
        sha256: String,
        bytes: u64,
        source_first_frame: u64,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Artifact {
        root: String,
        path: String,
        sha256: String,
        bytes: u64,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Decoder {
        name: String,
        version: String,
        executable_sha256: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Probe {
        name: String,
        version: String,
        executable_sha256: String,
        libraries: Vec<Library>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Library {
        name: String,
        major: u64,
        minor: u64,
        micro: u64,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Color {
        matrix: u64,
        range: u64,
        primaries: u64,
        transfer: u64,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StreamPresentation {
        sample_aspect_ratio: String,
        field_order: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FramePresentation {
        sample_aspect_ratio: String,
        interlaced_frame: u64,
        top_field_first: u64,
        repeat_pict: u64,
        crop_top: u64,
        crop_bottom: u64,
        crop_left: u64,
        crop_right: u64,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Stream {
        chroma_location: Option<String>,
        side_data_types: Option<Vec<String>>,
        index: u64,
        codec: String,
        pixel_format: String,
        width: u64,
        height: u64,
        time_base_num: u64,
        time_base_den: u64,
        fps_num: u64,
        fps_den: u64,
        r_frame_rate_num: u64,
        r_frame_rate_den: u64,
        color: Color,
        presentation: StreamPresentation,
        start_pts: Option<i64>,
        duration_ts: Option<i64>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Clock {
        exact_pts: bool,
        exact_durations: bool,
        exact_endpoint: bool,
        endpoint_pts: i64,
        endpoint_basis: String,
        canonical_endpoint_residual_num: String,
        canonical_endpoint_residual_den: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Frame {
        chroma_location: Option<String>,
        side_data_types: Option<Vec<String>>,
        index: u64,
        pts: i64,
        duration: i64,
        presentation: FramePresentation,
        time_base_num: u64,
        time_base_den: u64,
        canonical_residual_num: String,
        canonical_residual_den: String,
        width: u64,
        height: u64,
        pixel_format: String,
        color: Color,
        file: String,
        png_sha256: String,
        png_bytes: u64,
        rgba_sha256: String,
        alpha_min: u64,
        alpha_max: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Audio {
        index: u64,
        codec: String,
        sample_format: String,
        sample_rate: u64,
        channels: u64,
        channel_layout: String,
        time_base_num: u64,
        time_base_den: u64,
        start_pts: Option<i64>,
        duration_ts: Option<i64>,
        frame_count: u64,
        decoded_sample_count: u64,
        frames: Vec<AudioFrame>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct AudioFrame {
        index: u64,
        pts: i64,
        duration: i64,
        nb_samples: u64,
        sample_format: String,
        channels: u64,
        channel_layout: String,
    }
}
