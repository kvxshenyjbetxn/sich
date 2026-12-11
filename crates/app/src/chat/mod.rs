//! Read-only chat data layer for Claude Code (issue #4): parses the agent's local transcript
//! JSONL into `ChatItem`s. The format is undocumented, so everything fails soft.
// used by chat_pane (issue #4)
#![allow(dead_code, unused_imports)]

mod locate;
mod model;
mod parse;
mod tail;

pub(crate) use locate::{claude_dir, transcript_path};
pub(crate) use model::*;
pub(crate) use parse::Builder;
pub(crate) use tail::TranscriptReader;
