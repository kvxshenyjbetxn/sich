//! Background side of the chat: finds the transcript file, reads it incrementally and turns every
//! change into a cheap-to-share snapshot plus the list splice. Runs entirely off the UI thread.

use std::path::PathBuf;
use std::sync::Arc;

use crate::chat::{Transcript, TranscriptReader, transcript_path};

use super::rows::{ReaderPlan, Splice, diff_items, plan_reader, turn_starts, usable_hint};

/// What the UI needs to render the conversation. Shared as `Arc`, never mutated.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub transcript: Transcript,
    /// `rows::turn_starts` of `transcript.items`.
    pub turn_starts: Vec<bool>,
}

pub struct Update {
    /// `None`: no conversation (yet).
    pub snapshot: Option<Arc<Snapshot>>,
    /// Rows that changed; `None` when only the metadata changed.
    pub splice: Option<Splice>,
}

/// Inputs read from the UI before each poll.
#[derive(Clone, Debug, Default)]
pub struct FeedInput {
    pub session: Option<String>,
    /// The statusline's `transcript_path`.
    pub hint: Option<PathBuf>,
    pub claude_dir: Option<PathBuf>,
}

#[derive(Default)]
pub struct Feed {
    reader: Option<TranscriptReader>,
    /// The session the reader was opened for.
    session: Option<String>,
    prev: Option<Arc<Snapshot>>,
    /// Publish after the next poll even if the reader reports no change (it was just replaced).
    force: bool,
}

impl Feed {
    /// A feed that continues from `prev` (the UI still shows it): only differences are spliced.
    pub fn resume(prev: Option<Arc<Snapshot>>) -> Self {
        Self { prev, ..Self::default() }
    }

    /// One poll. Blocking IO: call it on a background thread.
    pub fn step(&mut self, input: &FeedInput) -> Option<Update> {
        let session = input.session.as_deref();
        let hint = usable_hint(input.hint.as_deref(), session);
        let resolved = match &input.claude_dir {
            Some(dir) => transcript_path(hint, session, dir),
            None => hint.filter(|h| h.is_file()).map(|h| h.to_path_buf()),
        };
        let current = self.reader.as_ref().map(|r| (r.path(), self.session.as_deref()));
        match plan_reader(current, session, resolved) {
            ReaderPlan::Keep => {}
            ReaderPlan::Reopen(path) => {
                self.reader = Some(TranscriptReader::open(path));
                self.force = true;
            }
            ReaderPlan::Drop => {
                self.reader = None;
                self.force = true;
            }
        }
        self.session = input.session.clone();

        let Some(reader) = self.reader.as_mut() else {
            // Nothing to follow: tell the UI once that the old conversation is gone.
            if !std::mem::take(&mut self.force) {
                return None;
            }
            let old = self.prev.take()?;
            let splice = Splice { start: 0, old_len: old.transcript.items.len(), new_len: 0 };
            return Some(Update { snapshot: None, splice: Some(splice) });
        };
        let changed = reader.poll().unwrap_or(false);
        if !changed && !std::mem::take(&mut self.force) {
            return None;
        }
        self.force = false;
        let transcript = reader.transcript().clone();
        let old_items: &[_] = self.prev.as_ref().map_or(&[], |p| &p.transcript.items);
        let splice = diff_items(old_items, &transcript.items);
        let unchanged = splice.is_none() && self.prev.as_ref().is_some_and(|p| p.transcript == transcript);
        if unchanged {
            return None;
        }
        let snapshot = Arc::new(Snapshot { turn_starts: turn_starts(&transcript.items), transcript });
        self.prev = Some(snapshot.clone());
        Some(Update { snapshot: Some(snapshot), splice })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn line(kind: &str, uuid: &str, text: &str) -> String {
        let (role, content) = if kind == "user" {
            ("user", format!(r#""{text}""#))
        } else {
            ("assistant", format!(r#"[{{"type":"text","text":"{text}"}}]"#))
        };
        format!(
            r#"{{"type":"{kind}","uuid":"{uuid}","timestamp":"2026-01-01T00:00:00Z","message":{{"id":"m{uuid}","role":"{role}","content":{content}}}}}"#
        ) + "\n"
    }

    fn append(path: &std::path::Path, text: &str) {
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn input(dir: &std::path::Path, session: Option<&str>) -> FeedInput {
        FeedInput { session: session.map(Into::into), hint: None, claude_dir: Some(dir.to_path_buf()) }
    }

    fn session_file(dir: &std::path::Path, id: &str) -> PathBuf {
        let projects = dir.join("projects/p");
        std::fs::create_dir_all(&projects).unwrap();
        projects.join(format!("{id}.jsonl"))
    }

    #[test]
    fn no_file_yields_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut feed = Feed::default();
        assert!(feed.step(&input(dir.path(), Some("s1"))).is_none());
        assert!(feed.step(&input(dir.path(), None)).is_none());
    }

    #[test]
    fn follows_appends_and_ignores_unchanged_polls() {
        let dir = tempfile::tempdir().unwrap();
        let file = session_file(dir.path(), "s1");
        append(&file, &line("user", "u1", "hi"));
        let mut feed = Feed::default();
        let first = feed.step(&input(dir.path(), Some("s1"))).expect("first snapshot");
        let snap = first.snapshot.unwrap();
        assert_eq!(snap.transcript.items.len(), 1);
        assert_eq!(snap.turn_starts, vec![false]);
        assert_eq!(first.splice, Some(Splice { start: 0, old_len: 0, new_len: 1 }));
        // Unchanged: nothing is published.
        assert!(feed.step(&input(dir.path(), Some("s1"))).is_none());
        append(&file, &line("assistant", "a1", "hello"));
        let next = feed.step(&input(dir.path(), Some("s1"))).expect("append");
        assert_eq!(next.snapshot.unwrap().turn_starts, vec![false, true]);
        assert_eq!(next.splice, Some(Splice { start: 1, old_len: 0, new_len: 1 }));
    }

    #[test]
    fn new_session_switches_file_and_replaces_rows() {
        let dir = tempfile::tempdir().unwrap();
        let old = session_file(dir.path(), "s1");
        append(&old, &line("user", "u1", "old"));
        let mut feed = Feed::default();
        feed.step(&input(dir.path(), Some("s1"))).unwrap();
        // /clear: new session id, its file is not written yet: the old conversation goes away.
        let gone = feed.step(&input(dir.path(), Some("s2"))).expect("dropped");
        assert!(gone.snapshot.is_none());
        assert_eq!(gone.splice, Some(Splice { start: 0, old_len: 1, new_len: 0 }));
        assert!(feed.step(&input(dir.path(), Some("s2"))).is_none());
        // The new file appears.
        append(&session_file(dir.path(), "s2"), &line("user", "u9", "fresh"));
        let fresh = feed.step(&input(dir.path(), Some("s2"))).expect("new session");
        let snap = fresh.snapshot.unwrap();
        assert_eq!(snap.transcript.items.len(), 1);
        assert_eq!(fresh.splice, Some(Splice { start: 0, old_len: 0, new_len: 1 }));
    }

    #[test]
    fn stale_hint_does_not_pin_the_old_session() {
        let dir = tempfile::tempdir().unwrap();
        let old = session_file(dir.path(), "s1");
        append(&old, &line("user", "u1", "old"));
        let new = session_file(dir.path(), "s2");
        append(&new, &line("user", "u2", "new"));
        let mut feed = Feed::default();
        let mut inp = input(dir.path(), Some("s1"));
        inp.hint = Some(old.clone());
        feed.step(&inp).unwrap();
        // The statusline still points at the old file after the session changed.
        inp.session = Some("s2".into());
        let up = feed.step(&inp).expect("switched");
        let snap = up.snapshot.unwrap();
        assert_eq!(snap.transcript.items.len(), 1);
        assert!(matches!(&snap.transcript.items[0], crate::chat::ChatItem::User(u) if u.text == "new"));
    }

    #[test]
    fn resumed_feed_splices_only_the_difference() {
        let dir = tempfile::tempdir().unwrap();
        let file = session_file(dir.path(), "s1");
        append(&file, &line("user", "u1", "hi"));
        let mut first = Feed::default();
        let prev = first.step(&input(dir.path(), Some("s1"))).unwrap().snapshot;
        append(&file, &line("assistant", "a1", "yo"));
        let mut resumed = Feed::resume(prev);
        let up = resumed.step(&input(dir.path(), Some("s1"))).expect("resumed");
        assert_eq!(up.splice, Some(Splice { start: 1, old_len: 0, new_len: 1 }));
        // Nothing new: nothing published.
        assert!(resumed.step(&input(dir.path(), Some("s1"))).is_none());
    }

    #[test]
    fn hint_alone_is_enough_without_claude_dir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.jsonl");
        append(&file, &line("user", "u1", "hi"));
        let mut feed = Feed::default();
        let inp = FeedInput { session: None, hint: Some(file), claude_dir: None };
        assert!(feed.step(&inp).unwrap().snapshot.is_some());
    }
}
