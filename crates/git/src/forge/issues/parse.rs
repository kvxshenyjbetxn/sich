//! Pure parsing of the GraphQL responses for issues.
use serde_json::Value;

use super::super::comments::{Reaction, ReactionKind};
use super::super::ForgeError;
use super::model::{
    IssueComment, IssueDetails, IssueLabel, IssuePage, IssueState, IssueStateReason, IssueSummary, LinkedPr,
};

pub(super) fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn opt_text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn count(value: &Value, key: &str) -> u32 {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// Parses a GraphQL response; a missing `data` becomes the first error message.
pub(super) fn parse_response(stdout: &str) -> Result<Value, ForgeError> {
    let value: Value = serde_json::from_str(stdout)
        .map_err(|error| ForgeError::Failed(format!("Invalid gh output: {error}")))?;
    if value.get("data").is_none_or(Value::is_null) {
        let message = value
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errors| errors.first())
            .map(|error| text(error, "message"))
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| "GitHub returned no data".to_owned());
        return Err(ForgeError::Failed(message));
    }
    Ok(value)
}

/// `(nodes, next cursor)` of a connection; a missing connection is empty.
pub(super) fn connection<'a>(value: &'a Value, key: &str) -> (Vec<&'a Value>, Option<String>) {
    let Some(conn) = value.get(key).filter(|c| c.is_object()) else {
        return (Vec::new(), None);
    };
    let nodes = conn
        .get("nodes")
        .and_then(Value::as_array)
        .map(|nodes| nodes.iter().filter(|n| n.is_object()).collect())
        .unwrap_or_default();
    let next = conn
        .get("pageInfo")
        .filter(|info| flag(info, "hasNextPage"))
        .map(|info| text(info, "endCursor"))
        .filter(|cursor| !cursor.is_empty());
    (nodes, next)
}

fn login_of(value: &Value) -> String {
    value
        .get("author")
        .filter(|a| a.is_object())
        .map(|a| text(a, "login"))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "ghost".to_owned())
}

fn parse_reactions(value: &Value) -> Vec<Reaction> {
    value
        .get("reactionGroups")
        .and_then(Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .filter_map(|group| {
                    let content = ReactionKind::from_graphql(group.get("content")?.as_str()?)?;
                    let n = group.get("reactors").map_or(0, |r| count(r, "totalCount"));
                    (n > 0).then(|| Reaction { content, count: n, viewer_has: flag(group, "viewerHasReacted") })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_label(value: &Value) -> Option<IssueLabel> {
    let name = text(value, "name");
    (!name.is_empty()).then(|| IssueLabel {
        name,
        color: text(value, "color").trim_start_matches('#').to_owned(),
        description: opt_text(value, "description"),
    })
}

fn names(value: &Value, key: &str, field: &str) -> Vec<String> {
    connection(value, key)
        .0
        .into_iter()
        .map(|n| text(n, field))
        .filter(|s| !s.is_empty())
        .collect()
}

/// `None` for nodes that are not issues (the search fragment yields `{}` for them).
fn parse_summary(value: &Value) -> Option<IssueSummary> {
    let number = value.get("number").and_then(Value::as_u64)?;
    let comment_count = value.get("comments").map_or(0, |c| count(c, "totalCount"));
    Some(IssueSummary {
        number,
        title: text(value, "title"),
        state: if text(value, "state") == "CLOSED" { IssueState::Closed } else { IssueState::Open },
        state_reason: value
            .get("stateReason")
            .and_then(Value::as_str)
            .and_then(IssueStateReason::from_graphql),
        author: login_of(value),
        labels: connection(value, "labels").0.into_iter().filter_map(parse_label).collect(),
        assignees: names(value, "assignees", "login"),
        comment_count,
        created_at: text(value, "createdAt"),
        updated_at: text(value, "updatedAt"),
        url: text(value, "url"),
        milestone: value
            .get("milestone")
            .filter(|m| m.is_object())
            .and_then(|m| opt_text(m, "title")),
    })
}

/// Parses the response of the search query or of `repository.issues`.
pub fn parse_issue_page(stdout: &str) -> Result<IssuePage, ForgeError> {
    let value = parse_response(stdout)?;
    // The search API reports `issueCount`; `repository.issues` reports `totalCount`.
    let (search, total_key) = if let Some(search) = value.pointer("/data/search").filter(|s| s.is_object()) {
        (search, "issueCount")
    } else {
        let issues = value
            .pointer("/data/repository/issues")
            .filter(|s| s.is_object())
            .ok_or_else(|| ForgeError::Failed("GitHub returned no search results".to_owned()))?;
        (issues, "totalCount")
    };
    let items = search
        .get("nodes")
        .and_then(Value::as_array)
        .map(|nodes| nodes.iter().filter_map(parse_summary).collect())
        .unwrap_or_default();
    let info = search.get("pageInfo");
    let has_next = info.is_some_and(|i| flag(i, "hasNextPage"));
    let end_cursor = info.and_then(|i| opt_text(i, "endCursor"));
    Ok(IssuePage {
        items,
        total_count: count(search, total_key),
        end_cursor: if has_next { end_cursor } else { None },
        has_next,
    })
}

pub(super) fn parse_comment(value: &Value) -> IssueComment {
    IssueComment {
        id: text(value, "id"),
        database_id: value.get("databaseId").and_then(Value::as_u64),
        author: login_of(value),
        author_association: opt_text(value, "authorAssociation"),
        body: text(value, "body"),
        body_html: opt_text(value, "bodyHTML"),
        created_at: text(value, "createdAt"),
        updated_at: text(value, "updatedAt"),
        url: text(value, "url"),
        viewer_did_author: flag(value, "viewerDidAuthor"),
        viewer_can_update: flag(value, "viewerCanUpdate"),
        viewer_can_delete: flag(value, "viewerCanDelete"),
        reactions: parse_reactions(value),
    }
}

/// `(comments, next cursor)` of the `comments` connection of an issue node.
pub(super) fn parse_comments(issue: &Value) -> (Vec<IssueComment>, Option<String>) {
    let (nodes, next) = connection(issue, "comments");
    (nodes.into_iter().map(parse_comment).collect(), next)
}

fn parse_pr(value: &Value) -> Option<LinkedPr> {
    if text(value, "__typename") != "PullRequest" {
        return None;
    }
    let number = value.get("number").and_then(Value::as_u64)?;
    Some(LinkedPr {
        number,
        title: text(value, "title"),
        state: text(value, "state"),
        url: text(value, "url"),
        repo: value
            .get("repository")
            .map(|r| text(r, "nameWithOwner"))
            .unwrap_or_default(),
    })
}

fn push_unique(out: &mut Vec<LinkedPr>, pr: LinkedPr) {
    let same = |other: &LinkedPr| {
        if pr.url.is_empty() || other.url.is_empty() {
            other.number == pr.number && other.repo == pr.repo
        } else {
            other.url == pr.url
        }
    };
    if !out.iter().any(same) {
        out.push(pr);
    }
}

fn parse_linked_prs(issue: &Value) -> Vec<LinkedPr> {
    let mut out = Vec::new();
    for node in connection(issue, "closedByPullRequestsReferences").0 {
        // The connection is typed as PullRequest, so `__typename` may be absent.
        let mut node = node.clone();
        if node.get("__typename").is_none() {
            node["__typename"] = Value::String("PullRequest".to_owned());
        }
        if let Some(pr) = parse_pr(&node) {
            push_unique(&mut out, pr);
        }
    }
    for node in connection(issue, "timelineItems").0 {
        let source = node.get("source").or_else(|| node.get("subject"));
        if let Some(pr) = source.and_then(parse_pr) {
            push_unique(&mut out, pr);
        }
    }
    out
}

/// Parses the details response; also returns the cursor of the next comments page.
pub(super) fn parse_details_page(stdout: &str) -> Result<(IssueDetails, Option<String>), ForgeError> {
    let value = parse_response(stdout)?;
    let issue = value
        .pointer("/data/repository/issue")
        .filter(|i| i.is_object())
        .ok_or_else(|| ForgeError::Failed("Issue not found".to_owned()))?;
    let summary = parse_summary(issue).ok_or_else(|| ForgeError::Failed("Issue not found".to_owned()))?;
    let (comments, next) = parse_comments(issue);
    let details = IssueDetails {
        milestone: summary.milestone.clone(),
        summary,
        id: text(issue, "id"),
        body: text(issue, "body"),
        body_html: opt_text(issue, "bodyHTML"),
        reactions: parse_reactions(issue),
        comments_truncated: next.is_some(),
        comments,
        linked_prs: parse_linked_prs(issue),
        viewer_can_update: flag(issue, "viewerCanUpdate"),
        locked: flag(issue, "locked"),
    };
    Ok((details, next))
}

/// Parses the response of the issue details query (first page of comments only).
pub fn parse_issue_details(stdout: &str) -> Result<IssueDetails, ForgeError> {
    parse_details_page(stdout).map(|(details, _)| details)
}

/// Comments page of the follow-up query.
pub(super) fn parse_comments_page(stdout: &str) -> Result<(Vec<IssueComment>, Option<String>), ForgeError> {
    let value = parse_response(stdout)?;
    let issue = value
        .pointer("/data/repository/issue")
        .filter(|i| i.is_object())
        .ok_or_else(|| ForgeError::Failed("Issue not found".to_owned()))?;
    Ok(parse_comments(issue))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_parses_nodes_and_skips_non_issues() {
        let json = r#"{"data":{"search":{"issueCount":57,"pageInfo":{"hasNextPage":true,"endCursor":"C1"},
          "nodes":[
            {"number":3,"title":"Crash","state":"OPEN","stateReason":null,"author":null,
             "labels":{"nodes":[{"name":"bug","color":"d73a4a","description":"Broken"},{"name":"x","color":"fff","description":""}]},
             "assignees":{"nodes":[{"login":"alice"}]},"comments":{"totalCount":4},
             "createdAt":"2024-01-01T00:00:00Z","updatedAt":"2024-01-02T00:00:00Z","url":"https://github.com/o/r/issues/3",
             "milestone":{"title":"v1"}},
            {},
            {"number":2,"title":"Old","state":"CLOSED","stateReason":"WEIRD_NEW","author":{"login":"bob"},
             "labels":{"nodes":[]},"assignees":{"nodes":[]},"comments":{"totalCount":0},"milestone":null}
          ]}}}"#;
        let page = parse_issue_page(json).unwrap();
        assert_eq!(page.total_count, 57);
        assert!(page.has_next);
        assert_eq!(page.end_cursor.as_deref(), Some("C1"));
        assert_eq!(page.items.len(), 2);
        let first = &page.items[0];
        assert_eq!(first.author, "ghost");
        assert_eq!(first.state, IssueState::Open);
        assert_eq!(first.comment_count, 4);
        assert_eq!(first.milestone.as_deref(), Some("v1"));
        assert_eq!(first.assignees, vec!["alice"]);
        assert_eq!(first.labels[0].description.as_deref(), Some("Broken"));
        assert_eq!(first.labels[1].description, None);
        let second = &page.items[1];
        assert_eq!(second.state, IssueState::Closed);
        assert_eq!(second.state_reason, None);
        assert_eq!(second.author, "bob");
        assert_eq!(second.milestone, None);
    }

    #[test]
    fn page_last_has_no_cursor() {
        let json = r#"{"data":{"search":{"issueCount":0,"pageInfo":{"hasNextPage":false,"endCursor":"Z"},"nodes":[]}}}"#;
        let page = parse_issue_page(json).unwrap();
        assert!(!page.has_next);
        assert_eq!(page.end_cursor, None);
        assert!(page.items.is_empty());
    }

    #[test]
    fn repository_issues_page_parses() {
        let json = r#"{"data":{"repository":{"issues":{"totalCount":12,"pageInfo":{"hasNextPage":true,"endCursor":"R1"},
          "nodes":[{"number":7,"title":"T","state":"OPEN","author":{"login":"a"},"comments":{"totalCount":1}}]}}}}"#;
        let page = parse_issue_page(json).unwrap();
        assert_eq!(page.total_count, 12);
        assert!(page.has_next);
        assert_eq!(page.end_cursor.as_deref(), Some("R1"));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].number, 7);
    }

    #[test]
    fn repository_issues_empty_and_last_page() {
        let json = r#"{"data":{"repository":{"issues":{"totalCount":0,"pageInfo":{"hasNextPage":false,"endCursor":"Z"},"nodes":[]}}}}"#;
        let page = parse_issue_page(json).unwrap();
        assert_eq!(page.total_count, 0);
        assert!(!page.has_next);
        assert_eq!(page.end_cursor, None);
        assert!(page.items.is_empty());
        assert!(parse_issue_page(r#"{"data":{"repository":null}}"#).is_err());
    }

    #[test]
    fn errors_are_reported() {
        let err = parse_issue_page(r#"{"errors":[{"message":"bad query"}]}"#).unwrap_err();
        assert_eq!(err, ForgeError::Failed("bad query".into()));
        assert!(parse_issue_page("not json").is_err());
        assert!(parse_issue_details(r#"{"data":{"repository":{"issue":null}}}"#).is_err());
    }

    #[test]
    fn details_parse_with_null_author_and_missing_html() {
        let json = r#"{"data":{"repository":{"issue":{
          "id":"I_1","number":9,"title":"T","state":"CLOSED","stateReason":"COMPLETED","author":null,
          "labels":{"nodes":[]},"assignees":{"nodes":[]},"milestone":{"title":"M"},
          "body":"Body","locked":true,"viewerCanUpdate":true,
          "reactionGroups":[{"content":"THUMBS_UP","viewerHasReacted":true,"reactors":{"totalCount":2}},
                            {"content":"EYES","viewerHasReacted":false,"reactors":{"totalCount":0}},
                            {"content":"NEW_ONE","viewerHasReacted":false,"reactors":{"totalCount":5}}],
          "comments":{"totalCount":1,"pageInfo":{"hasNextPage":false,"endCursor":"x"},"nodes":[
            {"id":"IC_1","databaseId":11,"author":null,"authorAssociation":"MEMBER","body":"hi","createdAt":"c","updatedAt":"u",
             "url":"https://x/1","viewerDidAuthor":false,"viewerCanUpdate":false,"viewerCanDelete":true,"reactionGroups":[]}]}
        }}}}"#;
        let d = parse_issue_details(json).unwrap();
        assert_eq!(d.id, "I_1");
        assert_eq!(d.summary.author, "ghost");
        assert_eq!(d.summary.state_reason, Some(IssueStateReason::Completed));
        assert_eq!(d.summary.comment_count, 1);
        assert_eq!(d.milestone.as_deref(), Some("M"));
        assert!(d.locked && d.viewer_can_update);
        assert_eq!(d.body_html, None);
        assert_eq!(d.reactions, vec![Reaction { content: ReactionKind::ThumbsUp, count: 2, viewer_has: true }]);
        assert_eq!(d.comments.len(), 1);
        let c = &d.comments[0];
        assert_eq!(c.author, "ghost");
        assert_eq!(c.author_association.as_deref(), Some("MEMBER"));
        assert_eq!(c.database_id, Some(11));
        assert!(c.viewer_can_delete && !c.viewer_can_update);
        assert_eq!(c.body_html, None);
        assert!(!d.comments_truncated);
        assert!(d.linked_prs.is_empty());
    }

    #[test]
    fn linked_prs_are_deduped_by_url() {
        let json = r#"{"data":{"repository":{"issue":{
          "id":"I","number":1,"title":"T","state":"OPEN",
          "closedByPullRequestsReferences":{"nodes":[
             {"number":5,"title":"Fix","state":"MERGED","url":"https://github.com/o/r/pull/5","repository":{"nameWithOwner":"o/r"}}]},
          "timelineItems":{"nodes":[
             {"__typename":"CrossReferencedEvent","source":{"__typename":"PullRequest","number":5,"title":"Fix","state":"MERGED","url":"https://github.com/o/r/pull/5","repository":{"nameWithOwner":"o/r"}}},
             {"__typename":"CrossReferencedEvent","source":{"__typename":"Issue","number":7,"title":"Other","state":"OPEN","url":"https://github.com/o/r/issues/7"}},
             {"__typename":"ConnectedEvent","subject":{"__typename":"PullRequest","number":6,"title":"Wip","state":"OPEN","url":"https://github.com/o/r/pull/6","repository":{"nameWithOwner":"o/r"}}},
             {"__typename":"ConnectedEvent","subject":{"__typename":"Issue","number":8}}]}
        }}}}"#;
        let d = parse_issue_details(json).unwrap();
        let numbers: Vec<u64> = d.linked_prs.iter().map(|p| p.number).collect();
        assert_eq!(numbers, vec![5, 6]);
        assert_eq!(d.linked_prs[0].state, "MERGED");
        assert_eq!(d.linked_prs[1].repo, "o/r");
    }

    #[test]
    fn details_report_truncation() {
        let json = r#"{"data":{"repository":{"issue":{"id":"I","number":1,"title":"T","state":"OPEN",
          "comments":{"pageInfo":{"hasNextPage":true,"endCursor":"CUR"},"nodes":[]}}}}}"#;
        let (d, next) = parse_details_page(json).unwrap();
        assert_eq!(next.as_deref(), Some("CUR"));
        assert!(d.comments_truncated);
    }
}
