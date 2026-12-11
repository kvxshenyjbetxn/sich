//! Incremental, read-only reader of a growing transcript file.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::model::Transcript;
use super::parse::Builder;

/// A first read of a bigger file starts this far from its end.
const INITIAL_LIMIT: u64 = 16 * 1024 * 1024;

pub(crate) struct TranscriptReader {
    path: PathBuf,
    limit: u64,
    offset: u64,
    started: bool,
    /// Drop bytes up to the first newline (the head cut landed mid-line).
    skipping: bool,
    partial: Vec<u8>,
    builder: Builder,
}

impl TranscriptReader {
    pub fn open(path: PathBuf) -> Self {
        Self::open_with_limit(path, INITIAL_LIMIT)
    }

    pub fn open_with_limit(path: PathBuf, limit: u64) -> Self {
        Self { path, limit, offset: 0, started: false, skipping: false, partial: Vec::new(), builder: Builder::new() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn transcript(&self) -> &Transcript {
        self.builder.transcript()
    }

    /// Reads appended bytes. `Ok(true)` when the transcript changed; a missing file is `Ok(false)`.
    pub fn poll(&mut self) -> std::io::Result<bool> {
        let len = match std::fs::metadata(&self.path) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let mut changed = false;
        if self.started && len < self.offset {
            // Rewritten (shorter): start over.
            let had_items = !self.builder.transcript().items.is_empty();
            self.reset();
            changed = had_items;
        }
        if self.started && len == self.offset {
            return Ok(changed);
        }
        let mut file = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(changed),
            Err(e) => return Err(e),
        };
        if !self.started {
            self.started = true;
            if len > self.limit {
                self.offset = len - self.limit;
                self.skipping = true;
                self.builder.set_truncated_head();
                changed = true;
            }
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(len.saturating_sub(self.offset)).read_to_end(&mut bytes)?;
        self.offset += bytes.len() as u64;
        Ok(self.feed(&bytes) | changed)
    }

    fn reset(&mut self) {
        self.offset = 0;
        self.started = false;
        self.skipping = false;
        self.partial.clear();
        self.builder = Builder::new();
    }

    fn feed(&mut self, mut bytes: &[u8]) -> bool {
        if self.skipping {
            match bytes.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    bytes = &bytes[i + 1..];
                    self.skipping = false;
                }
                None => return false,
            }
        }
        self.partial.extend_from_slice(bytes);
        let Some(last_nl) = self.partial.iter().rposition(|&b| b == b'\n') else { return false };
        let rest = self.partial.split_off(last_nl + 1);
        let complete = std::mem::replace(&mut self.partial, rest);
        let mut changed = false;
        for line in complete.split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            changed |= self.builder.push_line(&String::from_utf8_lossy(line));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;
    use crate::chat::model::{ChatItem, NoticeKind};

    fn user_line(n: usize) -> String {
        format!("{}\n", json!({"type": "user", "uuid": format!("u{n}"), "message": {"content": format!("msg {n}")}}))
    }

    fn append(path: &Path, text: &str) {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn texts(t: &Transcript) -> Vec<String> {
        t.items
            .iter()
            .map(|i| match i {
                ChatItem::User(m) => m.text.clone(),
                ChatItem::Notice(n) => format!("{:?}", n.kind),
                o => panic!("{o:?}"),
            })
            .collect()
    }

    #[test]
    fn missing_file_is_ok_false_then_picked_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let mut r = TranscriptReader::open(path.clone());
        assert!(!r.poll().unwrap());
        append(&path, &user_line(1));
        assert!(r.poll().unwrap());
        assert_eq!(texts(r.transcript()), ["msg 1"]);
        assert_eq!(r.path(), path);
    }

    #[test]
    fn incremental_append_across_a_partial_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let second = user_line(2);
        let (head, tail) = second.split_at(second.len() / 2);
        append(&path, &user_line(1));
        append(&path, head);
        let mut r = TranscriptReader::open(path.clone());
        assert!(r.poll().unwrap());
        assert_eq!(texts(r.transcript()), ["msg 1"]);
        assert!(!r.poll().unwrap());
        append(&path, tail);
        assert!(r.poll().unwrap());
        assert_eq!(texts(r.transcript()), ["msg 1", "msg 2"]);
        assert!(!r.poll().unwrap());
    }

    #[test]
    fn appended_garbage_is_not_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        append(&path, &user_line(1));
        let mut r = TranscriptReader::open(path.clone());
        assert!(r.poll().unwrap());
        append(&path, "garbage\n");
        assert!(!r.poll().unwrap());
        assert_eq!(texts(r.transcript()), ["msg 1"]);
    }

    #[test]
    fn rewritten_shorter_file_resets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        append(&path, &(user_line(1) + &user_line(2)));
        let mut r = TranscriptReader::open(path.clone());
        r.poll().unwrap();
        std::fs::write(&path, user_line(9)).unwrap();
        assert!(r.poll().unwrap());
        assert_eq!(texts(r.transcript()), ["msg 9"]);
    }

    #[test]
    fn big_file_starts_at_a_line_boundary_with_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let all: String = (0..50).map(user_line).collect();
        append(&path, &all);
        let one = user_line(10).len() as u64;
        let mut r = TranscriptReader::open_with_limit(path, one * 5 + one / 2);
        assert!(r.poll().unwrap());
        let t = r.transcript();
        assert!(t.truncated_head);
        let got = texts(t);
        assert_eq!(got[0], format!("{:?}", NoticeKind::HistoryTruncated));
        assert_eq!(got.last().unwrap(), "msg 49");
        assert!(got.len() >= 5 && got.len() <= 7, "{got:?}");
        assert!(got[1..].iter().all(|s| s.starts_with("msg ")));
    }

    #[test]
    fn small_file_is_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        append(&path, &user_line(1));
        let mut r = TranscriptReader::open(path);
        r.poll().unwrap();
        assert!(!r.transcript().truncated_head);
    }

    #[test]
    fn crlf_and_invalid_utf8_do_not_break_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let mut bytes = user_line(1).trim_end().as_bytes().to_vec();
        bytes.extend_from_slice(b"\r\n\xff\xfe\n");
        std::fs::write(&path, bytes).unwrap();
        append(&path, &user_line(2));
        let mut r = TranscriptReader::open(path);
        assert!(r.poll().unwrap());
        assert_eq!(texts(r.transcript()), ["msg 1", "msg 2"]);
    }
}
