//! Read-only chat data layer for Claude Code (issue #4): parses the agent's local transcript
//! JSONL into `ChatItem`s. The format is undocumented, so everything fails soft.

mod claude_settings;
mod locate;
mod model;
mod parse;
mod tail;

pub(crate) use claude_settings::{ClaudeDefaults, DefaultsCache};
pub(crate) use locate::{claude_dir, transcript_path};
pub(crate) use model::*;
pub(crate) use tail::TranscriptReader;
