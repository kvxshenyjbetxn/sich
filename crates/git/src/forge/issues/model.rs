use super::super::comments::Reaction;
use super::super::remote::RemoteRepo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueState {
    Open,
    Closed,
}

impl IssueState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueStateReason {
    Completed,
    NotPlanned,
    Reopened,
    Duplicate,
}

impl IssueStateReason {
    /// Unknown names give `None` (fail soft).
    pub fn from_graphql(name: &str) -> Option<Self> {
        match name {
            "COMPLETED" => Some(Self::Completed),
            "NOT_PLANNED" => Some(Self::NotPlanned),
            "REOPENED" => Some(Self::Reopened),
            "DUPLICATE" => Some(Self::Duplicate),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NotPlanned => "not planned",
            Self::Reopened => "reopened",
            Self::Duplicate => "duplicate",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueLabel {
    pub name: String,
    /// Hex colour without `#`.
    pub color: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueSummary {
    pub number: u64,
    pub title: String,
    pub state: IssueState,
    pub state_reason: Option<IssueStateReason>,
    /// `ghost` when the account was deleted.
    pub author: String,
    pub labels: Vec<IssueLabel>,
    pub assignees: Vec<String>,
    pub comment_count: u32,
    pub created_at: String,
    pub updated_at: String,
    pub url: String,
    pub milestone: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuePage {
    pub items: Vec<IssueSummary>,
    pub total_count: u32,
    pub end_cursor: Option<String>,
    pub has_next: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueComment {
    /// GraphQL node id.
    pub id: String,
    pub database_id: Option<u64>,
    pub author: String,
    pub author_association: Option<String>,
    pub body: String,
    pub body_html: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub url: String,
    pub viewer_did_author: bool,
    pub viewer_can_update: bool,
    pub viewer_can_delete: bool,
    pub reactions: Vec<Reaction>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedPr {
    pub number: u64,
    pub title: String,
    /// `OPEN`, `CLOSED` or `MERGED`.
    pub state: String,
    pub url: String,
    /// `owner/name`.
    pub repo: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueDetails {
    pub summary: IssueSummary,
    /// GraphQL node id.
    pub id: String,
    pub body: String,
    pub body_html: Option<String>,
    pub reactions: Vec<Reaction>,
    pub comments: Vec<IssueComment>,
    /// More comments exist than were fetched.
    pub comments_truncated: bool,
    pub linked_prs: Vec<LinkedPr>,
    pub milestone: Option<String>,
    pub viewer_can_update: bool,
    pub locked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueStateFilter {
    Open,
    Closed,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueSort {
    Updated,
    Created,
    Comments,
    Reactions,
    OldestCreated,
    OldestUpdated,
}

impl IssueSort {
    /// The GitHub search `sort:` qualifier.
    pub fn qualifier(self) -> &'static str {
        match self {
            Self::Updated => "sort:updated-desc",
            Self::Created => "sort:created-desc",
            Self::Comments => "sort:comments-desc",
            Self::Reactions => "sort:reactions-desc",
            Self::OldestCreated => "sort:created-asc",
            Self::OldestUpdated => "sort:updated-asc",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    Completed,
    NotPlanned,
}

impl CloseReason {
    /// Value of `gh issue close --reason`.
    pub fn gh_arg(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NotPlanned => "not planned",
        }
    }
}

/// Changes for `gh issue edit`; `None`/empty means "leave as is".
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct IssueEdit {
    pub title: Option<String>,
    pub body: Option<String>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub add_assignees: Vec<String>,
    pub remove_assignees: Vec<String>,
    /// `Some(Some(title))` sets, `Some(None)` removes the milestone.
    pub milestone: Option<Option<String>>,
}

impl IssueEdit {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.body.is_none()
            && self.add_labels.is_empty()
            && self.remove_labels.is_empty()
            && self.add_assignees.is_empty()
            && self.remove_assignees.is_empty()
            && self.milestone.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct NewIssue {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub milestone: Option<String>,
}

/// The GitHub search string for the issue list. The user's free text keeps the full website
/// syntax; our `is:open|closed` and `sort:` qualifiers are added only when the text has none.
pub fn build_search_query(repo: &RemoteRepo, user_query: &str, state: IssueStateFilter, sort: IssueSort) -> String {
    let tokens: Vec<String> = user_query.split_whitespace().map(str::to_ascii_lowercase).collect();
    let has_state = tokens
        .iter()
        .any(|t| t == "is:open" || t == "is:closed" || t.starts_with("state:"));
    let has_sort = tokens.iter().any(|t| t.starts_with("sort:"));
    let mut parts = vec![format!("repo:{}/{}", repo.owner, repo.name), "is:issue".to_owned()];
    if !has_state {
        match state {
            IssueStateFilter::Open => parts.push("is:open".to_owned()),
            IssueStateFilter::Closed => parts.push("is:closed".to_owned()),
            IssueStateFilter::All => {}
        }
    }
    let user = user_query.trim();
    if !user.is_empty() {
        parts.push(user.to_owned());
    }
    if !has_sort {
        parts.push(sort.qualifier().to_owned());
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> RemoteRepo {
        RemoteRepo::parse("https://github.com/o/r.git").unwrap()
    }

    #[test]
    fn query_adds_state_and_sort() {
        assert_eq!(
            build_search_query(&repo(), "", IssueStateFilter::Open, IssueSort::Updated),
            "repo:o/r is:issue is:open sort:updated-desc"
        );
        assert_eq!(
            build_search_query(&repo(), "  crash  label:bug ", IssueStateFilter::Closed, IssueSort::Comments),
            "repo:o/r is:issue is:closed crash  label:bug sort:comments-desc"
        );
        assert_eq!(
            build_search_query(&repo(), "x", IssueStateFilter::All, IssueSort::OldestCreated),
            "repo:o/r is:issue x sort:created-asc"
        );
    }

    #[test]
    fn query_respects_user_state_and_sort() {
        for user in ["is:closed foo", "IS:OPEN foo", "state:closed foo"] {
            let q = build_search_query(&repo(), user, IssueStateFilter::Open, IssueSort::Created);
            assert_eq!(q, format!("repo:o/r is:issue {user} sort:created-desc"));
        }
        let q = build_search_query(&repo(), "foo sort:reactions-desc", IssueStateFilter::All, IssueSort::Created);
        assert_eq!(q, "repo:o/r is:issue foo sort:reactions-desc");
        let q = build_search_query(&repo(), "is:open sort:created-asc", IssueStateFilter::Closed, IssueSort::Updated);
        assert_eq!(q, "repo:o/r is:issue is:open sort:created-asc");
    }

    #[test]
    fn state_reason_unknown_is_none() {
        assert_eq!(IssueStateReason::from_graphql("NOT_PLANNED"), Some(IssueStateReason::NotPlanned));
        assert_eq!(IssueStateReason::from_graphql("SOMETHING_NEW"), None);
        assert_eq!(IssueStateReason::from_graphql(""), None);
    }

    #[test]
    fn edit_is_empty() {
        assert!(IssueEdit::default().is_empty());
        assert!(!IssueEdit { milestone: Some(None), ..Default::default() }.is_empty());
    }
}
