//! GitHub Issues through the official `gh` CLI: search, details with comments and linked pull
//! requests, edits, comments, reactions, pickers and the agent hand-off text.
//!
//! Parsing, query building and the agent texts are pure functions; only `api.rs` and
//! `attachments.rs` run `gh`.
mod api;
mod attachments;
mod model;
mod parse;
mod report;

pub use attachments::{MAX_IMAGE_BYTES, image_content_type, image_upload_supported};
pub use model::{
    CloseReason, IssueComment, IssueDetails, IssueEdit, IssueLabel, IssuePage, IssueSort, IssueState,
    IssueStateFilter, IssueStateReason, IssueSummary, LinkedPr, NewIssue, build_search_query,
};
pub use parse::{parse_issue_details, parse_issue_page};
pub use report::{issue_agent_line, issue_report, strip_html_comments};
