//! GitHub pull request support through the user's installed official `gh` CLI.
//!
//! Sich never reads gh credentials or tokens: every call is a plain `gh` invocation.
mod agent_prompt;
mod comments;
mod details;
mod files;
mod checks;
mod conflicts;
mod gh;
mod github;
mod issues;
mod merge;
mod model;
mod pr_list;
mod prefill;
mod remote;
mod repo_ext;

use std::fmt;

pub use agent_prompt::{
    KEEP_REPORTS, LOG_TAIL_BYTES, LOG_TAIL_LINES, agent_prompt, agent_prompt_line, log_tail, prune_reports,
    write_report,
};
pub use comments::{
    CommentFilter, CommentGroup, CommentItem, CommentMode, GroupKind, PrComment, PrConversation, Reaction,
    ReactionKind, ReviewThread, feedback_prompt_line, feedback_report, filter_counts, group_comments,
    mention, parse_conversation, unresolved_items,
};
pub use details::{DetailsEdit, Label, PrDetails, RepoUser, Reviewer, is_valid_login, parse_details};
pub use files::{FileStatus, MAX_FILES, PrFile, ViewedState, totals as files_totals, viewed_count};
pub use checks::{
    Annotation, CheckDetails, CheckOutput, CheckRow, ChecksRollup, DETAIL_LOG_BYTES, DETAIL_LOG_LINES,
    JobDetail, JobStep, RerunCall, RerunScope, RowCounts, RowState, count_rows, format_age, format_duration,
    parse_rfc3339, plan_rerun, poll_interval as checks_poll_interval, row_age, row_duration, sort_by_severity,
};
pub use conflicts::ConflictSummary;
pub use gh::{GhCli, GhExec, GhOutput};
pub use github::{CreatePr, CreatedPr, GitHub, HeadRef, MergeMethod};
pub use issues::{
    CloseReason, IssueComment, IssueDetails, IssueEdit, IssueLabel, IssuePage, IssueSort, IssueState,
    IssueStateFilter, MAX_IMAGE_BYTES, image_content_type, image_upload_supported, IssueStateReason, IssueSummary, LinkedPr, NewIssue, build_search_query, issue_agent_line,
    issue_report, parse_issue_details, parse_issue_page, strip_html_comments,
};
pub use merge::{ALREADY_MERGEABLE, MergeOptions};
pub use model::{
    AutoMerge, Check, CheckState, ChecksSummary, FailedJob, MergeState, Mergeable, PrState, PullRequest, ReviewDecision,
    parse_pr_json,
};
pub use pr_list::{LIST_LIMIT, PrListItem, PrRef, parse_pr_input, parse_pr_item, parse_pr_list};
pub use prefill::{PrDraft, pr_prefill};
pub use remote::RemoteRepo;
pub use repo_ext::CommitMessage;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForgeError {
    GhMissing,
    NotAuthenticated,
    Unsupported,
    NoBranch,
    TimedOut,
    Failed(String),
}

impl fmt::Display for ForgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::GhMissing => "GitHub CLI (gh) is not installed",
            Self::NotAuthenticated => "Not logged in to GitHub (run `gh auth login`)",
            Self::Unsupported => "No GitHub remote",
            Self::NoBranch => "No branch checked out",
            Self::TimedOut => "GitHub CLI timed out",
            Self::Failed(message) => message,
        })
    }
}

impl std::error::Error for ForgeError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_display_in_english() {
        assert!(ForgeError::GhMissing.to_string().contains("gh"));
        assert!(ForgeError::NotAuthenticated.to_string().contains("gh auth login"));
        assert_eq!(ForgeError::Failed("boom".into()).to_string(), "boom");
        assert!(!ForgeError::Unsupported.to_string().is_empty());
        assert!(!ForgeError::NoBranch.to_string().is_empty());
        assert!(!ForgeError::TimedOut.to_string().is_empty());
    }
}
