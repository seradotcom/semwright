//! Records that must outlive rotation.
//!
//! The journal holds a bounded number of bytes, so enough harmless requests would push any
//! record out of it. Before the oldest file is overwritten, the records that say something may
//! have changed, or that a person was asked, move here. They stay for at least [`KEEP_FOR`].
//! When they fill their space the broker refuses further changes instead of forgetting one.
use super::{MAX_LINE, Record, open};
use semwright_types::{Error, ErrorCode, Result};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub(super) const KEEP_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub(super) const KEEP_BYTES: u64 = 1024 * 1024 * 1024;
/// Above the largest file written here or in the journal, whose limit is 64 MiB each.
const MAX_READ: u64 = 192 * 1024 * 1024;
const PREFIX: &str = "kept-";
const SUFFIX: &str = ".jsonl";

struct Segment {
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

pub(super) struct Kept {
    directory: PathBuf,
    segment_bytes: u64,
    max_bytes: u64,
    keep_for: Duration,
    /// Bytes in all segments when they were last listed.
    bytes: u64,
}

impl Kept {
    pub fn open(
        directory: &Path,
        segment_bytes: u64,
        max_bytes: u64,
        keep_for: Duration,
    ) -> Result<Self> {
        let mut kept = Self {
            directory: directory.to_owned(),
            segment_bytes,
            max_bytes,
            keep_for,
            bytes: 0,
        };
        kept.bytes = total(&kept.segments()?);
        Ok(kept)
    }

    /// Whether there is no room left. The files are listed again before saying so, because the
    /// owner makes room by moving them away.
    pub fn full(&mut self) -> Result<bool> {
        if self.bytes >= self.max_bytes {
            self.expire()?;
        }
        Ok(self.bytes >= self.max_bytes)
    }

    /// Copy what matters out of `journal`, which is about to be overwritten. It is on disk when
    /// this returns.
    pub fn take_from(&mut self, journal: &Path) -> Result<()> {
        let text = text(journal)?;
        let rows = rows(&text);
        let segments = self.segments()?;
        // A broker stopped between this copy and the rotation repeats it: start after the last
        // record already kept.
        let last = match segments.last() {
            Some(segment) if segment.bytes <= MAX_READ => {
                read(&segment.path)?.pop().map(|record| record.hash)
            }
            _ => None,
        };
        let from = last
            .and_then(|last| {
                rows.iter()
                    .position(|(_, record)| record.as_ref().is_some_and(|row| row.hash == last))
            })
            .map_or(0, |index| index + 1);
        let finished: BTreeSet<(&str, &str)> = rows
            .iter()
            .filter_map(|(_, record)| record.as_ref())
            .filter(|record| record.phase != "start")
            .map(|record| (record.session_tag.as_str(), record.request_id.as_str()))
            .collect();
        let mut lines = vec![];
        let mut first = None;
        for (line, record) in &rows[from..] {
            let keep = match record {
                // The record of the end says everything the one of the start did. A start stays
                // when its end is not in this file: it may never have ended.
                Some(record) if record.phase == "start" => {
                    record.matters()
                        && !finished
                            .contains(&(record.session_tag.as_str(), record.request_id.as_str()))
                }
                Some(record) => record.matters(),
                // A line that cannot be read is evidence too.
                None => true,
            };
            if keep {
                first = first.or(record.as_ref().map(|record| record.sequence));
                lines.extend_from_slice(line);
                lines.push(b'\n');
            }
        }
        if !lines.is_empty() {
            let path = match segments.last() {
                Some(segment) if segment.bytes < self.segment_bytes => segment.path.clone(),
                _ => self.new_segment(first.unwrap_or_default())?,
            };
            let mut file = open(&path)?;
            if cut_short(&mut file)? {
                file.write_all(b"\n")?;
            }
            file.write_all(&lines)?;
            file.sync_all()?;
        }
        self.expire()
    }

    /// The newest records kept, oldest first. Only for showing them, so a file that cannot be
    /// read shows nothing and stays where it is.
    pub fn newest(&self) -> Vec<Record> {
        self.segments()
            .ok()
            .and_then(|mut segments| segments.pop())
            .and_then(|segment| read(&segment.path).ok())
            .unwrap_or_default()
    }

    /// Remove segments whose newest record is older than the time to keep, and count the rest.
    fn expire(&mut self) -> Result<()> {
        let now = SystemTime::now();
        let mut left = vec![];
        for segment in self.segments()? {
            let old = now
                .duration_since(segment.modified)
                .is_ok_and(|age| age > self.keep_for);
            if old {
                std::fs::remove_file(&segment.path)?;
            } else {
                left.push(segment);
            }
        }
        self.bytes = total(&left);
        Ok(())
    }

    /// A name after every existing segment, so that names sort in the order of writing even if
    /// the journal's sequence started again.
    fn new_segment(&self, sequence: u64) -> Result<PathBuf> {
        let after = self
            .segments()?
            .last()
            .and_then(|segment| number(&segment.path))
            .map_or(0, |last| last.saturating_add(1));
        Ok(self
            .directory
            .join(format!("{PREFIX}{:020}{SUFFIX}", sequence.max(after))))
    }

    /// Every segment, oldest first.
    fn segments(&self) -> Result<Vec<Segment>> {
        let mut segments = vec![];
        for entry in std::fs::read_dir(&self.directory)? {
            let path = entry?.path();
            if number(&path).is_none() {
                continue;
            }
            // A file the owner moves away while this runs is simply gone.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    "Kept audit records must be regular files",
                ));
            }
            segments.push(Segment {
                bytes: meta.len(),
                modified: meta.modified()?,
                path,
            });
        }
        segments.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(segments)
    }
}

fn total(segments: &[Segment]) -> u64 {
    segments.iter().map(|segment| segment.bytes).sum()
}

/// Whether the file ends in the middle of a line, as after a broker stopped while writing it.
fn cut_short(file: &mut File) -> Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

fn number(path: &Path) -> Option<u64> {
    let digits = path
        .file_name()?
        .to_str()?
        .strip_prefix(PREFIX)?
        .strip_suffix(SUFFIX)?;
    (digits.len() == 20).then(|| digits.parse().ok()).flatten()
}

fn rows(text: &[u8]) -> Vec<(&[u8], Option<Record>)> {
    text.split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let record = (line.len() <= MAX_LINE)
                .then(|| serde_json::from_slice(line).ok())
                .flatten();
            (line, record)
        })
        .collect()
}

/// The records in one file, without the lines that cannot be read.
pub(super) fn read(path: &Path) -> Result<Vec<Record>> {
    Ok(rows(&text(path)?)
        .into_iter()
        .filter_map(|(_, record)| record)
        .collect())
}

/// The bytes of one file. They may not all be text: a damaged line must not stop the copy.
fn text(path: &Path) -> Result<Vec<u8>> {
    if std::fs::metadata(path)?.len() > MAX_READ {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Audit file is larger than any this broker writes",
        ));
    }
    Ok(std::fs::read(path)?)
}
