//! The `gh` calls for issues. Query text is constant; user text only travels as GraphQL
//! variables (`-f`) or in `--body-file` temp files, never interpolated into a query.
use std::io::Write;
use std::time::Duration;

use serde_json::Value;

use super::super::comments::ReactionKind;
use super::super::gh::GhExec;
use super::super::github::GitHub;
use super::super::ForgeError;
use super::model::{
    CloseReason, IssueDetails, IssueEdit, IssueLabel, IssuePage, IssueSort, IssueStateFilter, NewIssue,
    build_search_query,
};
use super::parse::{
    connection, parse_comments_page, parse_details_page, parse_issue_page, parse_label, parse_response, text,
};

const READ_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// Extra pages of comments fetched after the first query.
const MAX_EXTRA_PAGES: usize = 5;
const MAX_PAGE_SIZE: u32 = 100;

const PAGE_INFO: &str = "pageInfo{hasNextPage endCursor}";
const REACTIONS: &str = "reactionGroups{content viewerHasReacted reactors{totalCount}}";
const COMMENT_FIELDS: &str = "id databaseId author{login} authorAssociation body bodyHTML createdAt updatedAt url viewerDidAuthor viewerCanUpdate viewerCanDelete reactionGroups{content viewerHasReacted reactors{totalCount}}";
const PR_FIELDS: &str = "number title state url repository{nameWithOwner}";

/// The issue fields of a list row (shared by the search and the repository listing).
const ISSUE_ROW_FIELDS: &str = "number title state stateReason author{login} \
     labels(first:20){nodes{name color description}} assignees(first:20){nodes{login}} \
     comments{totalCount} createdAt updatedAt url milestone{title}";

fn query_search() -> String {
    format!(
        "query($q:String!,$first:Int!,$after:String){{ search(type:ISSUE,query:$q,first:$first,after:$after){{ \
         issueCount {PAGE_INFO} nodes{{ ... on Issue{{ {ISSUE_ROW_FIELDS} }} }} }} }}"
    )
}

/// Where a list page comes from. The search API reads GitHub's search index, which lags behind
/// (a just-closed issue still matches `is:open`); `repository.issues` is always current, so it
/// serves every request it can express (no free text, a sort it can order by).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IssueSource {
    Search,
    Listing { field: &'static str, direction: &'static str },
}

/// Pure function of `(query, sort)` so the cursors of the first page and of load-more agree.
pub(super) fn issue_source(query: &str, sort: IssueSort) -> IssueSource {
    if !query.trim().is_empty() {
        return IssueSource::Search;
    }
    match sort {
        IssueSort::Updated => IssueSource::Listing { field: "UPDATED_AT", direction: "DESC" },
        IssueSort::Created => IssueSource::Listing { field: "CREATED_AT", direction: "DESC" },
        IssueSort::Comments => IssueSource::Listing { field: "COMMENTS", direction: "DESC" },
        IssueSort::OldestCreated => IssueSource::Listing { field: "CREATED_AT", direction: "ASC" },
        IssueSort::OldestUpdated => IssueSource::Listing { field: "UPDATED_AT", direction: "ASC" },
        IssueSort::Reactions => IssueSource::Search,
    }
}

/// `repository.issues` query. Enum arguments come from fixed whitelists, never from user text.
fn query_listing(field: &str, direction: &str, state: IssueStateFilter) -> String {
    let states = match state {
        IssueStateFilter::Open => "states:[OPEN],",
        IssueStateFilter::Closed => "states:[CLOSED],",
        IssueStateFilter::All => "",
    };
    format!(
        "query($owner:String!,$repo:String!,$first:Int!,$after:String){{ repository(owner:$owner,name:$repo){{ \
         issues(first:$first,after:$after,{states}orderBy:{{field:{field},direction:{direction}}}){{ \
         totalCount {PAGE_INFO} nodes{{ {ISSUE_ROW_FIELDS} }} }} }} }}"
    )
}

fn query_details(with_linked: bool) -> String {
    let linked = if with_linked {
        format!(
            "closedByPullRequestsReferences(first:20,includeClosedPrs:true){{nodes{{ {PR_FIELDS} }}}} \
             timelineItems(itemTypes:[CROSS_REFERENCED_EVENT,CONNECTED_EVENT],first:50){{nodes{{ __typename \
             ... on CrossReferencedEvent{{ source{{ __typename ... on PullRequest{{ {PR_FIELDS} }} }} }} \
             ... on ConnectedEvent{{ subject{{ __typename ... on PullRequest{{ {PR_FIELDS} }} }} }} }}}}"
        )
    } else {
        String::new()
    };
    format!(
        "query($owner:String!,$repo:String!,$number:Int!){{ repository(owner:$owner,name:$repo){{ issue(number:$number){{ \
         id number title state stateReason author{{login}} labels(first:50){{nodes{{name color description}}}} \
         assignees(first:20){{nodes{{login}}}} milestone{{title}} createdAt updatedAt url body bodyHTML locked \
         viewerCanUpdate {REACTIONS} comments(first:100){{totalCount {PAGE_INFO} nodes{{ {COMMENT_FIELDS} }}}} {linked} }} }} }}"
    )
}

fn query_comments_page() -> String {
    format!(
        "query($owner:String!,$repo:String!,$number:Int!,$cursor:String!){{ repository(owner:$owner,name:$repo){{ \
         issue(number:$number){{ comments(first:100,after:$cursor){{ {PAGE_INFO} nodes{{ {COMMENT_FIELDS} }} }} }} }} }}"
    )
}

const UPDATE_COMMENT: &str =
    "mutation($id:ID!,$body:String!){ updateIssueComment(input:{id:$id,body:$body}){issueComment{id}} }";
const DELETE_COMMENT: &str = "mutation($id:ID!){ deleteIssueComment(input:{id:$id}){clientMutationId} }";
const QUERY_ASSIGNABLE: &str = "query($owner:String!,$repo:String!){ repository(owner:$owner,name:$repo){ assignableUsers(first:100){nodes{login}} } }";
const QUERY_MILESTONES: &str = "query($owner:String!,$repo:String!){ repository(owner:$owner,name:$repo){ milestones(first:100,states:OPEN){nodes{title}} } }";
const QUERY_VIEWER: &str = "query{ viewer{login} }";
const QUERY_HAS_ISSUES: &str = "query($owner:String!,$repo:String!){ repository(owner:$owner,name:$repo){ hasIssuesEnabled } }";

fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn invalid(message: &str) -> ForgeError {
    ForgeError::Failed(message.to_owned())
}

/// Writes `body` to a temp file for `--body-file`; the file is deleted when the path drops.
fn body_file(body: &str) -> Result<tempfile::TempPath, ForgeError> {
    let fail = |error: std::io::Error| ForgeError::Failed(format!("Failed to write issue body: {error}"));
    let mut file = tempfile::Builder::new()
        .prefix("sich-issue-")
        .suffix(".md")
        .tempfile()
        .map_err(fail)?;
    file.write_all(body.as_bytes()).and_then(|()| file.flush()).map_err(fail)?;
    Ok(file.into_temp_path())
}

impl<E: GhExec> GitHub<E> {
    fn issue_gql(&self, query: &str, strings: &[(&str, &str)], ints: &[(&str, u64)]) -> Vec<String> {
        let mut argv = self.api_args(&["graphql", "-f"]);
        argv.push(format!("query={query}"));
        for (key, value) in strings {
            argv.push("-f".to_owned());
            argv.push(format!("{key}={value}"));
        }
        for (key, value) in ints {
            argv.push("-F".to_owned());
            argv.push(format!("{key}={value}"));
        }
        argv
    }

    fn issue_graphql(&self, argv: &[String], timeout: Duration) -> Result<Value, ForgeError> {
        parse_response(&self.run_ok(argv, timeout)?.stdout)
    }

    fn issue_repo_arg(&self) -> String {
        self.repo().gh_repo_arg()
    }

    /// `gh issue <sub> <number> --repo <repo>`.
    fn issue_argv(&self, sub: &str, number: u64) -> Vec<String> {
        args(&["issue", sub, &number.to_string(), "--repo", &self.issue_repo_arg()])
    }

    /// One page of the issue list (see `issue_source` for search vs repository listing). `query` is the user's free text (full GitHub search syntax).
    pub fn search_issues(
        &self,
        query: &str,
        state: IssueStateFilter,
        sort: IssueSort,
        after: Option<&str>,
        page_size: u32,
    ) -> Result<IssuePage, ForgeError> {
        let first = u64::from(page_size.clamp(1, MAX_PAGE_SIZE));
        let cursor = after.filter(|c| !c.is_empty());
        let argv = match issue_source(query, sort) {
            IssueSource::Listing { field, direction } => {
                let (owner, repo) = (self.repo().owner.clone(), self.repo().name.clone());
                let mut strings = vec![("owner", owner.as_str()), ("repo", repo.as_str())];
                if let Some(cursor) = cursor {
                    strings.push(("after", cursor));
                }
                self.issue_gql(&query_listing(field, direction, state), &strings, &[("first", first)])
            }
            IssueSource::Search => {
                let q = build_search_query(self.repo(), query, state, sort);
                let mut strings = vec![("q", q.as_str())];
                if let Some(cursor) = cursor {
                    strings.push(("after", cursor));
                }
                self.issue_gql(&query_search(), &strings, &[("first", first)])
            }
        };
        let output = self.run_ok(&argv, READ_TIMEOUT)?;
        parse_issue_page(&output.stdout)
    }

    fn fetch_issue_first(&self, number: u64, with_linked: bool) -> Result<(IssueDetails, Option<String>), ForgeError> {
        let (owner, repo) = (self.repo().owner.clone(), self.repo().name.clone());
        let argv = self.issue_gql(
            &query_details(with_linked),
            &[("owner", &owner), ("repo", &repo)],
            &[("number", number)],
        );
        parse_details_page(&self.run_ok(&argv, READ_TIMEOUT)?.stdout)
    }

    /// The issue with its comments (up to 5 extra pages after the first 100) and linked pull
    /// requests. When the linked-PR fields are rejected (older GitHub Enterprise) the query is
    /// retried without them.
    pub fn issue_details(&self, number: u64) -> Result<IssueDetails, ForgeError> {
        let (mut details, mut cursor) = match self.fetch_issue_first(number, true) {
            Ok(result) => result,
            Err(ForgeError::Failed(_)) => self.fetch_issue_first(number, false)?,
            Err(error) => return Err(error),
        };
        let (owner, repo) = (self.repo().owner.clone(), self.repo().name.clone());
        for _ in 0..MAX_EXTRA_PAGES {
            let Some(current) = cursor.take() else { break };
            let argv = self.issue_gql(
                &query_comments_page(),
                &[("owner", &owner), ("repo", &repo), ("cursor", &current)],
                &[("number", number)],
            );
            let (more, next) = parse_comments_page(&self.run_ok(&argv, READ_TIMEOUT)?.stdout)?;
            details.comments.extend(more);
            cursor = next;
        }
        details.comments_truncated = cursor.is_some();
        Ok(details)
    }

    /// New comment on the issue (body through a temp file).
    pub fn comment_issue(&self, number: u64, body: &str) -> Result<(), ForgeError> {
        if body.trim().is_empty() {
            return Err(invalid("Comment is empty"));
        }
        let path = body_file(body)?;
        let mut argv = self.issue_argv("comment", number);
        argv.push("--body-file".to_owned());
        argv.push(path.to_string_lossy().into_owned());
        let result = self.run_ok(&argv, WRITE_TIMEOUT);
        drop(path);
        result.map(|_| ())
    }

    pub fn update_issue_comment(&self, comment_node_id: &str, body: &str) -> Result<(), ForgeError> {
        if body.trim().is_empty() {
            return Err(invalid("Comment is empty"));
        }
        let argv = self.issue_gql(UPDATE_COMMENT, &[("id", comment_node_id), ("body", body)], &[]);
        self.issue_graphql(&argv, WRITE_TIMEOUT).map(|_| ())
    }

    pub fn remove_issue_comment(&self, node_id: &str) -> Result<(), ForgeError> {
        let argv = self.issue_gql(DELETE_COMMENT, &[("id", node_id)], &[]);
        self.issue_graphql(&argv, WRITE_TIMEOUT).map(|_| ())
    }

    /// Closes the issue. `gh issue close --comment` takes no body file, so a comment is posted
    /// first through `comment_issue`.
    pub fn close_issue(&self, number: u64, reason: CloseReason, comment: Option<&str>) -> Result<(), ForgeError> {
        if let Some(comment) = comment.filter(|c| !c.trim().is_empty()) {
            self.comment_issue(number, comment)?;
        }
        let mut argv = self.issue_argv("close", number);
        argv.push("--reason".to_owned());
        argv.push(reason.gh_arg().to_owned());
        self.run_ok(&argv, WRITE_TIMEOUT).map(|_| ())
    }

    /// Permanently deletes the issue (needs admin rights on the repository).
    pub fn delete_issue(&self, number: u64) -> Result<(), ForgeError> {
        let mut argv = self.issue_argv("delete", number);
        argv.push("--yes".to_owned());
        self.run_ok(&argv, WRITE_TIMEOUT).map(|_| ())
    }

    pub fn reopen_issue(&self, number: u64) -> Result<(), ForgeError> {
        self.run_ok(&self.issue_argv("reopen", number), WRITE_TIMEOUT).map(|_| ())
    }

    /// Applies `edit` with `gh issue edit`. An empty edit is a no-op.
    pub fn edit_issue(&self, number: u64, edit: &IssueEdit) -> Result<(), ForgeError> {
        if edit.is_empty() {
            return Ok(());
        }
        if edit.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
            return Err(invalid("Title is empty"));
        }
        let mut argv = self.issue_argv("edit", number);
        if let Some(title) = &edit.title {
            argv.push(format!("--title={title}"));
        }
        let body = edit.body.as_deref().map(body_file).transpose()?;
        if let Some(path) = &body {
            argv.push("--body-file".to_owned());
            argv.push(path.to_string_lossy().into_owned());
        }
        for (flag, values) in [
            ("--add-label", &edit.add_labels),
            ("--remove-label", &edit.remove_labels),
            ("--add-assignee", &edit.add_assignees),
            ("--remove-assignee", &edit.remove_assignees),
        ] {
            for value in values.iter().filter(|v| !v.trim().is_empty()) {
                argv.push(format!("{flag}={value}"));
            }
        }
        match &edit.milestone {
            Some(Some(title)) => argv.push(format!("--milestone={title}")),
            Some(None) => argv.push("--remove-milestone".to_owned()),
            None => {}
        }
        let result = self.run_ok(&argv, WRITE_TIMEOUT);
        drop(body);
        result.map(|_| ())
    }

    /// Creates an issue and returns its number (parsed from the URL `gh` prints).
    pub fn create_issue(&self, new: &NewIssue) -> Result<u64, ForgeError> {
        if new.title.trim().is_empty() {
            return Err(invalid("Title is empty"));
        }
        let path = body_file(&new.body)?;
        let mut argv = args(&["issue", "create", "--repo", &self.issue_repo_arg()]);
        argv.push(format!("--title={}", new.title));
        argv.push("--body-file".to_owned());
        argv.push(path.to_string_lossy().into_owned());
        for label in new.labels.iter().filter(|v| !v.trim().is_empty()) {
            argv.push(format!("--label={label}"));
        }
        for user in new.assignees.iter().filter(|v| !v.trim().is_empty()) {
            argv.push(format!("--assignee={user}"));
        }
        if let Some(milestone) = new.milestone.as_deref().filter(|m| !m.trim().is_empty()) {
            argv.push(format!("--milestone={milestone}"));
        }
        let result = self.run_ok(&argv, WRITE_TIMEOUT);
        drop(path);
        let output = result?;
        output
            .stdout
            .lines()
            .map(str::trim)
            .rev()
            .find(|line| line.starts_with("http"))
            .and_then(|url| url.split_once("/issues/"))
            .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
            .and_then(|number| number.parse().ok())
            .ok_or_else(|| invalid("gh issue create did not return an issue URL"))
    }

    /// Adds or removes the viewer's reaction on an issue or comment (GraphQL node id).
    pub fn toggle_issue_reaction(&self, subject_node_id: &str, kind: ReactionKind, add: bool) -> Result<(), ForgeError> {
        self.set_reaction(subject_node_id, kind, add)
    }

    pub fn issue_labels(&self) -> Result<Vec<IssueLabel>, ForgeError> {
        let argv = args(&[
            "label",
            "list",
            "--repo",
            &self.issue_repo_arg(),
            "--json",
            "name,color,description",
            "--limit",
            "300",
        ]);
        let output = self.run_ok(&argv, READ_TIMEOUT)?;
        let value: Value = serde_json::from_str(&output.stdout)
            .map_err(|error| ForgeError::Failed(format!("Invalid gh output: {error}")))?;
        Ok(value
            .as_array()
            .map(|items| items.iter().filter_map(parse_label).collect())
            .unwrap_or_default())
    }

    fn repo_names(&self, query: &str, field: &str, key: &str) -> Result<Vec<String>, ForgeError> {
        let (owner, repo) = (self.repo().owner.clone(), self.repo().name.clone());
        let argv = self.issue_gql(query, &[("owner", &owner), ("repo", &repo)], &[]);
        let value = self.issue_graphql(&argv, READ_TIMEOUT)?;
        let Some(parent) = value.pointer("/data/repository").filter(|r| r.is_object()) else {
            return Ok(Vec::new());
        };
        Ok(connection(parent, field)
            .0
            .into_iter()
            .map(|node| text(node, key))
            .filter(|s| !s.is_empty())
            .collect())
    }

    /// Logins that can be assigned to issues of this repository (first 100).
    pub fn issue_assignees(&self) -> Result<Vec<String>, ForgeError> {
        self.repo_names(QUERY_ASSIGNABLE, "assignableUsers", "login")
    }

    /// Titles of the open milestones (first 100).
    pub fn issue_milestones(&self) -> Result<Vec<String>, ForgeError> {
        self.repo_names(QUERY_MILESTONES, "milestones", "title")
    }

    /// Whether the repository has issues turned on. Fail-soft: any error or unexpected answer
    /// counts as enabled (only an explicit `false` hides the issues).
    pub fn has_issues_enabled(&self) -> bool {
        let (owner, repo) = (self.repo().owner.clone(), self.repo().name.clone());
        let argv = self.issue_gql(QUERY_HAS_ISSUES, &[("owner", &owner), ("repo", &repo)], &[]);
        self.issue_graphql(&argv, READ_TIMEOUT)
            .ok()
            .and_then(|value| value.pointer("/data/repository/hasIssuesEnabled").and_then(Value::as_bool))
            .unwrap_or(true)
    }

    pub fn issue_viewer_login(&self) -> Result<String, ForgeError> {
        let argv = self.issue_gql(QUERY_VIEWER, &[], &[]);
        let value = self.issue_graphql(&argv, READ_TIMEOUT)?;
        value
            .pointer("/data/viewer/login")
            .and_then(Value::as_str)
            .filter(|login| !login.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| invalid("GitHub returned no viewer"))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use super::super::super::gh::GhOutput;
    use super::super::super::remote::RemoteRepo;
    use super::*;

    #[derive(Default)]
    struct FakeExec {
        calls: Mutex<Vec<Vec<String>>>,
        responses: Mutex<VecDeque<Result<GhOutput, ForgeError>>>,
        /// (path, content at call time) of each `--body-file` argument.
        body_files: Mutex<Vec<(PathBuf, String)>>,
    }

    impl FakeExec {
        fn with(responses: Vec<Result<GhOutput, ForgeError>>) -> Self {
            Self { responses: Mutex::new(responses.into()), ..Self::default() }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }

        fn body_files(&self) -> Vec<(PathBuf, String)> {
            self.body_files.lock().unwrap().clone()
        }
    }

    impl GhExec for &FakeExec {
        fn run(&self, _: &Path, args: &[String], _: Duration) -> Result<GhOutput, ForgeError> {
            self.calls.lock().unwrap().push(args.to_vec());
            if let Some(index) = args.iter().position(|arg| arg == "--body-file") {
                let path = PathBuf::from(&args[index + 1]);
                let content = std::fs::read_to_string(&path).unwrap();
                self.body_files.lock().unwrap().push((path, content));
            }
            self.responses.lock().unwrap().pop_front().expect("unscripted gh call")
        }
    }

    fn ok(stdout: &str) -> Result<GhOutput, ForgeError> {
        Ok(GhOutput { code: Some(0), stdout: stdout.into(), stderr: String::new() })
    }

    fn fail(code: i32, stderr: &str) -> Result<GhOutput, ForgeError> {
        Ok(GhOutput { code: Some(code), stdout: String::new(), stderr: stderr.into() })
    }

    fn github(exec: &FakeExec) -> GitHub<&FakeExec> {
        GitHub::with_exec(exec, PathBuf::from("."), RemoteRepo::parse("https://github.com/o/r.git").unwrap())
    }

    fn ghe(exec: &FakeExec) -> GitHub<&FakeExec> {
        GitHub::with_exec(exec, PathBuf::from("."), RemoteRepo::parse("git@github.acme.com:o/r.git").unwrap())
    }

    fn strs(parts: &[&str]) -> Vec<String> {
        args(parts)
    }

    const SEARCH_JSON: &str = r#"{"data":{"search":{"issueCount":1,"pageInfo":{"hasNextPage":false,"endCursor":null},
        "nodes":[{"number":1,"title":"A","state":"OPEN","author":{"login":"x"},"comments":{"totalCount":0}}]}}}"#;

    fn issue_json(comments: &str, extra: &str) -> String {
        format!(
            r#"{{"data":{{"repository":{{"issue":{{"id":"I_1","number":4,"title":"T","state":"OPEN","author":{{"login":"a"}},
            "body":"b","comments":{comments}{extra}}}}}}}}}"#
        )
    }

    fn comment(id: &str) -> String {
        format!(r#"{{"id":"{id}","author":{{"login":"c"}},"body":"x","createdAt":"t"}}"#)
    }

    fn comments_conn(ids: &[&str], next: Option<&str>) -> String {
        let nodes: Vec<String> = ids.iter().map(|id| comment(id)).collect();
        let info = match next {
            Some(c) => format!(r#"{{"hasNextPage":true,"endCursor":"{c}"}}"#),
            None => r#"{"hasNextPage":false,"endCursor":null}"#.to_owned(),
        };
        format!(r#"{{"totalCount":{},"pageInfo":{info},"nodes":[{}]}}"#, ids.len(), nodes.join(","))
    }

    #[test]
    fn search_argv_and_variables() {
        let exec = FakeExec::with(vec![ok(SEARCH_JSON)]);
        let page = github(&exec)
            .search_issues("label:\"x y\" crash", IssueStateFilter::Open, IssueSort::Updated, Some("CUR"), 30)
            .unwrap();
        assert_eq!(page.items.len(), 1);
        let call = &exec.calls()[0];
        assert_eq!(&call[..4], &strs(&["api", "graphql", "-f", &call[3]])[..]);
        assert!(call[3].starts_with("query=query($q:String!"));
        assert!(!call[3].contains("crash"));
        assert!(call.contains(&"q=repo:o/r is:issue is:open label:\"x y\" crash sort:updated-desc".to_owned()));
        assert!(call.windows(2).any(|w| w == ["-f", "after=CUR"]));
        assert!(call.windows(2).any(|w| w == ["-F", "first=30"]));
        assert!(call[3].contains("comments{totalCount}"));
    }

    #[test]
    fn search_without_cursor_clamps_page_size_and_uses_hostname() {
        let exec = FakeExec::with(vec![ok(SEARCH_JSON), ok(SEARCH_JSON)]);
        let gh = ghe(&exec);
        gh.search_issues("", IssueStateFilter::All, IssueSort::Created, None, 0).unwrap();
        gh.search_issues("", IssueStateFilter::All, IssueSort::Created, Some(""), 500).unwrap();
        let calls = exec.calls();
        assert_eq!(&calls[0][..3], &strs(&["api", "--hostname", "github.acme.com"])[..]);
        assert!(!calls[0].iter().any(|a| a.starts_with("after=")));
        assert!(calls[0].windows(2).any(|w| w == ["-F", "first=1"]));
        assert!(calls[1].windows(2).any(|w| w == ["-F", "first=100"]));
        assert!(!calls[1].iter().any(|a| a.starts_with("after=")));
    }

    const LISTING_JSON: &str = r#"{"data":{"repository":{"issues":{"totalCount":2,"pageInfo":{"hasNextPage":true,"endCursor":"N"},
        "nodes":[{"number":9,"title":"A","state":"OPEN","author":{"login":"x"},"comments":{"totalCount":0}}]}}}}"#;

    #[test]
    fn source_selection_covers_every_sort_and_query() {
        use IssueSort::*;
        for sort in [Updated, Created, Comments, Reactions, OldestCreated, OldestUpdated] {
            for query in ["crash", "  x ", "is:open"] {
                assert_eq!(issue_source(query, sort), IssueSource::Search, "{sort:?} {query}");
            }
        }
        for query in ["", "   ", "\t\n"] {
            let listing = |field, direction| IssueSource::Listing { field, direction };
            assert_eq!(issue_source(query, Updated), listing("UPDATED_AT", "DESC"));
            assert_eq!(issue_source(query, Created), listing("CREATED_AT", "DESC"));
            assert_eq!(issue_source(query, Comments), listing("COMMENTS", "DESC"));
            assert_eq!(issue_source(query, OldestCreated), listing("CREATED_AT", "ASC"));
            assert_eq!(issue_source(query, OldestUpdated), listing("UPDATED_AT", "ASC"));
            assert_eq!(issue_source(query, Reactions), IssueSource::Search);
        }
    }

    #[test]
    fn listing_query_text_per_state_and_order() {
        let open = query_listing("UPDATED_AT", "DESC", IssueStateFilter::Open);
        assert!(open.contains("states:[OPEN],orderBy:{field:UPDATED_AT,direction:DESC}"), "{open}");
        let closed = query_listing("CREATED_AT", "ASC", IssueStateFilter::Closed);
        assert!(closed.contains("states:[CLOSED],orderBy:{field:CREATED_AT,direction:ASC}"), "{closed}");
        let all = query_listing("COMMENTS", "DESC", IssueStateFilter::All);
        assert!(!all.contains("states"), "{all}");
        assert!(all.contains("orderBy:{field:COMMENTS,direction:DESC}"));
        for query in [&open, &closed, &all] {
            assert!(query.contains("totalCount") && query.contains("pageInfo{hasNextPage endCursor}"));
            assert!(query.contains("comments{totalCount}") && query.contains("stateReason"));
        }
    }

    #[test]
    fn empty_query_lists_the_repository_and_paginates() {
        let exec = FakeExec::with(vec![ok(LISTING_JSON), ok(LISTING_JSON)]);
        let gh = github(&exec);
        let page = gh.search_issues("  ", IssueStateFilter::Open, IssueSort::Updated, None, 30).unwrap();
        assert_eq!((page.items.len(), page.total_count, page.has_next), (1, 2, true));
        gh.search_issues("", IssueStateFilter::Closed, IssueSort::OldestCreated, Some("CUR"), 500).unwrap();
        let calls = exec.calls();
        let first = &calls[0];
        assert!(first[3].starts_with("query=query($owner:String!,$repo:String!,$first:Int!"));
        assert!(first[3].contains("states:[OPEN]"));
        for pair in [["-f", "owner=o"], ["-f", "repo=r"], ["-F", "first=30"]] {
            assert!(first.windows(2).any(|w| w == pair), "{pair:?}");
        }
        assert!(!first.iter().any(|a| a.starts_with("after=") || a.starts_with("q=")));
        let second = &calls[1];
        assert!(second[3].contains("states:[CLOSED],orderBy:{field:CREATED_AT,direction:ASC}"));
        assert!(second.windows(2).any(|w| w == ["-f", "after=CUR"]));
        assert!(second.windows(2).any(|w| w == ["-F", "first=100"]));
    }

    #[test]
    fn reactions_sort_and_free_text_keep_using_search() {
        let exec = FakeExec::with(vec![ok(SEARCH_JSON), ok(SEARCH_JSON)]);
        let gh = github(&exec);
        gh.search_issues("", IssueStateFilter::Open, IssueSort::Reactions, None, 10).unwrap();
        gh.search_issues("bug", IssueStateFilter::Open, IssueSort::Updated, None, 10).unwrap();
        for call in exec.calls() {
            assert!(call[3].contains("search(type:ISSUE"));
            assert!(call.iter().any(|a| a.starts_with("q=")));
        }
    }

    #[test]
    fn delete_issue_argv() {
        let exec = FakeExec::with(vec![ok(""), fail(1, "admin rights required")]);
        let gh = github(&exec);
        gh.delete_issue(12).unwrap();
        assert_eq!(exec.calls()[0], strs(&["issue", "delete", "12", "--repo", "o/r", "--yes"]));
        assert_eq!(gh.delete_issue(12).unwrap_err(), ForgeError::Failed("admin rights required".into()));
    }

    #[test]
    fn search_errors_propagate() {
        let exec = FakeExec::with(vec![fail(4, ""), fail(1, "boom"), Err(ForgeError::GhMissing), ok("{}")]);
        let gh = github(&exec);
        let run = || gh.search_issues("", IssueStateFilter::Open, IssueSort::Updated, None, 10);
        assert_eq!(run().unwrap_err(), ForgeError::NotAuthenticated);
        assert_eq!(run().unwrap_err(), ForgeError::Failed("boom".into()));
        assert_eq!(run().unwrap_err(), ForgeError::GhMissing);
        assert!(run().is_err());
    }

    #[test]
    fn details_first_query_has_linked_prs_and_variables() {
        let exec = FakeExec::with(vec![ok(&issue_json(&comments_conn(&["c1"], None), ""))]);
        let d = github(&exec).issue_details(4).unwrap();
        assert_eq!(d.comments.len(), 1);
        let calls = exec.calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert!(call[3].contains("closedByPullRequestsReferences"));
        assert!(call[3].contains("CROSS_REFERENCED_EVENT"));
        assert!(call[3].contains("bodyHTML"));
        assert!(call[3].contains("viewerCanDelete"));
        for pair in [["-f", "owner=o"], ["-f", "repo=r"], ["-F", "number=4"]] {
            assert!(call.windows(2).any(|w| w == pair), "{pair:?}");
        }
    }

    #[test]
    fn details_follow_comment_pages() {
        let exec = FakeExec::with(vec![
            ok(&issue_json(&comments_conn(&["c1", "c2"], Some("P1")), "")),
            ok(r#"{"data":{"repository":{"issue":{"comments":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{"id":"c3"}]}}}}}"#),
        ]);
        let d = github(&exec).issue_details(4).unwrap();
        let ids: Vec<&str> = d.comments.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["c1", "c2", "c3"]);
        assert!(!d.comments_truncated);
        let calls = exec.calls();
        assert!(calls[1].windows(2).any(|w| w == ["-f", "cursor=P1"]));
        assert!(calls[1][3].contains("after:$cursor"));
    }

    #[test]
    fn details_stop_after_max_extra_pages() {
        let mut responses = vec![ok(&issue_json(&comments_conn(&["a"], Some("P0")), ""))];
        for i in 0..MAX_EXTRA_PAGES {
            responses.push(ok(&format!(
                r#"{{"data":{{"repository":{{"issue":{{"comments":{{"pageInfo":{{"hasNextPage":true,"endCursor":"P{}"}},"nodes":[{{"id":"n{i}"}}]}}}}}}}}}}"#,
                i + 1
            )));
        }
        let exec = FakeExec::with(responses);
        let d = github(&exec).issue_details(4).unwrap();
        assert_eq!(exec.calls().len(), 1 + MAX_EXTRA_PAGES);
        assert_eq!(d.comments.len(), 1 + MAX_EXTRA_PAGES);
        assert!(d.comments_truncated);
    }

    #[test]
    fn details_retry_without_linked_prs() {
        let exec = FakeExec::with(vec![
            fail(1, "Field 'closedByPullRequestsReferences' doesn't exist"),
            ok(&issue_json(&comments_conn(&[], None), "")),
        ]);
        let d = github(&exec).issue_details(4).unwrap();
        assert!(d.linked_prs.is_empty());
        let calls = exec.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[0][3].contains("closedByPullRequestsReferences"));
        assert!(!calls[1][3].contains("closedByPullRequestsReferences"));
        assert!(!calls[1][3].contains("timelineItems"));
    }

    #[test]
    fn details_do_not_retry_on_auth_or_missing_gh() {
        let exec = FakeExec::with(vec![fail(4, "")]);
        assert_eq!(github(&exec).issue_details(4).unwrap_err(), ForgeError::NotAuthenticated);
        assert_eq!(exec.calls().len(), 1);
        let exec = FakeExec::with(vec![Err(ForgeError::TimedOut)]);
        assert_eq!(github(&exec).issue_details(4).unwrap_err(), ForgeError::TimedOut);
        assert_eq!(exec.calls().len(), 1);
    }

    #[test]
    fn details_error_when_both_attempts_fail() {
        let exec = FakeExec::with(vec![fail(1, "a"), fail(1, "b")]);
        assert_eq!(github(&exec).issue_details(4).unwrap_err(), ForgeError::Failed("b".into()));
    }

    #[test]
    fn comment_uses_body_file_and_cleans_up() {
        let exec = FakeExec::with(vec![ok("")]);
        github(&exec).comment_issue(7, "Hello\n\nмир ✓").unwrap();
        let call = &exec.calls()[0];
        assert_eq!(&call[..6], &strs(&["issue", "comment", "7", "--repo", "o/r", "--body-file"])[..]);
        let files = exec.body_files();
        assert_eq!(files[0].1, "Hello\n\nмир ✓");
        assert!(!files[0].0.exists());
    }

    #[test]
    fn comment_cleans_up_on_failure_and_rejects_empty() {
        let exec = FakeExec::with(vec![fail(1, "nope")]);
        let gh = github(&exec);
        assert_eq!(gh.comment_issue(7, "x").unwrap_err(), ForgeError::Failed("nope".into()));
        assert!(!exec.body_files()[0].0.exists());
        assert!(gh.comment_issue(7, "  \n").is_err());
        assert_eq!(exec.calls().len(), 1);
    }

    #[test]
    fn enterprise_issue_commands_use_host_qualified_repo() {
        let exec = FakeExec::with(vec![ok("")]);
        ghe(&exec).reopen_issue(3).unwrap();
        assert_eq!(exec.calls()[0], strs(&["issue", "reopen", "3", "--repo", "github.acme.com/o/r"]));
    }

    #[test]
    fn edit_and_delete_comment_use_variables() {
        let exec = FakeExec::with(vec![ok(r#"{"data":{"updateIssueComment":{}}}"#), ok(r#"{"data":{"deleteIssueComment":{}}}"#)]);
        let gh = ghe(&exec);
        gh.update_issue_comment("IC_1", "new \"body\" $x").unwrap();
        gh.remove_issue_comment("IC_1").unwrap();
        let calls = exec.calls();
        assert_eq!(&calls[0][..3], &strs(&["api", "--hostname", "github.acme.com"])[..]);
        assert!(calls[0].iter().any(|a| a.contains("updateIssueComment")));
        assert!(calls[0].windows(2).any(|w| w == ["-f", "id=IC_1"]));
        assert!(calls[0].windows(2).any(|w| w == ["-f", "body=new \"body\" $x"]));
        assert!(calls[1].iter().any(|a| a.contains("deleteIssueComment")));
        assert!(gh.update_issue_comment("IC_1", " ").is_err());
        assert_eq!(exec.calls().len(), 2);
    }

    #[test]
    fn graphql_errors_in_mutation_propagate() {
        let exec = FakeExec::with(vec![ok(r#"{"errors":[{"message":"Not allowed"}],"data":null}"#)]);
        assert_eq!(
            github(&exec).remove_issue_comment("x").unwrap_err(),
            ForgeError::Failed("Not allowed".into())
        );
    }

    #[test]
    fn close_without_comment() {
        let exec = FakeExec::with(vec![ok(""), ok("")]);
        let gh = github(&exec);
        gh.close_issue(5, CloseReason::Completed, None).unwrap();
        gh.close_issue(5, CloseReason::NotPlanned, Some("  ")).unwrap();
        let calls = exec.calls();
        assert_eq!(calls[0], strs(&["issue", "close", "5", "--repo", "o/r", "--reason", "completed"]));
        assert_eq!(calls[1], strs(&["issue", "close", "5", "--repo", "o/r", "--reason", "not planned"]));
    }

    #[test]
    fn close_with_comment_posts_comment_first() {
        let exec = FakeExec::with(vec![ok(""), ok("")]);
        github(&exec).close_issue(5, CloseReason::Completed, Some("Done in #9")).unwrap();
        let calls = exec.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0][1], "comment");
        assert_eq!(calls[1][1], "close");
        assert_eq!(exec.body_files()[0].1, "Done in #9");
    }

    #[test]
    fn close_does_not_close_when_comment_fails() {
        let exec = FakeExec::with(vec![fail(1, "cannot comment")]);
        assert!(github(&exec).close_issue(5, CloseReason::Completed, Some("x")).is_err());
        assert_eq!(exec.calls().len(), 1);
    }

    #[test]
    fn edit_builds_flags_and_body_file() {
        let exec = FakeExec::with(vec![ok("")]);
        let edit = IssueEdit {
            title: Some("-weird title".into()),
            body: Some("new body".into()),
            add_labels: vec!["bug".into(), "help wanted".into()],
            remove_labels: vec!["old".into()],
            add_assignees: vec!["alice".into()],
            remove_assignees: vec!["bob".into()],
            milestone: Some(Some("v2".into())),
        };
        github(&exec).edit_issue(8, &edit).unwrap();
        let call = &exec.calls()[0];
        assert_eq!(&call[..5], &strs(&["issue", "edit", "8", "--repo", "o/r"])[..]);
        assert!(call.contains(&"--title=-weird title".to_owned()));
        for flag in [
            "--add-label=bug",
            "--add-label=help wanted",
            "--remove-label=old",
            "--add-assignee=alice",
            "--remove-assignee=bob",
            "--milestone=v2",
        ] {
            assert!(call.contains(&flag.to_owned()), "{flag}");
        }
        let files = exec.body_files();
        assert_eq!(files[0].1, "new body");
        assert!(!files[0].0.exists());
    }

    #[test]
    fn edit_removes_milestone_and_skips_unset_parts() {
        let exec = FakeExec::with(vec![ok("")]);
        let edit = IssueEdit { milestone: Some(None), ..Default::default() };
        github(&exec).edit_issue(8, &edit).unwrap();
        assert_eq!(exec.calls()[0], strs(&["issue", "edit", "8", "--repo", "o/r", "--remove-milestone"]));
        assert!(exec.body_files().is_empty());
    }

    #[test]
    fn empty_edit_is_a_noop_and_blank_title_is_rejected() {
        let exec = FakeExec::default();
        let gh = github(&exec);
        gh.edit_issue(8, &IssueEdit::default()).unwrap();
        let blank = IssueEdit { title: Some(" ".into()), ..Default::default() };
        assert!(gh.edit_issue(8, &blank).is_err());
        assert!(exec.calls().is_empty());
    }

    #[test]
    fn edit_failure_cleans_up_body_file() {
        let exec = FakeExec::with(vec![fail(1, "denied")]);
        let edit = IssueEdit { body: Some("b".into()), ..Default::default() };
        assert_eq!(github(&exec).edit_issue(8, &edit).unwrap_err(), ForgeError::Failed("denied".into()));
        assert!(!exec.body_files()[0].0.exists());
    }

    #[test]
    fn create_returns_number_and_handles_dash_title() {
        let exec = FakeExec::with(vec![ok("\nhttps://github.com/o/r/issues/42\n")]);
        let new = NewIssue {
            title: "-dash title".into(),
            body: "Body ✓".into(),
            labels: vec!["bug".into()],
            assignees: vec!["alice".into()],
            milestone: Some("v1".into()),
        };
        assert_eq!(github(&exec).create_issue(&new).unwrap(), 42);
        let call = &exec.calls()[0];
        assert_eq!(&call[..4], &strs(&["issue", "create", "--repo", "o/r"])[..]);
        assert!(call.contains(&"--title=-dash title".to_owned()));
        assert!(call.contains(&"--label=bug".to_owned()));
        assert!(call.contains(&"--assignee=alice".to_owned()));
        assert!(call.contains(&"--milestone=v1".to_owned()));
        let files = exec.body_files();
        assert_eq!(files[0].1, "Body ✓");
        assert!(!files[0].0.exists());
    }

    #[test]
    fn create_errors() {
        let exec = FakeExec::with(vec![ok("created something"), ok("https://github.com/o/r/pull/3"), fail(1, "no")]);
        let gh = github(&exec);
        let new = NewIssue { title: "t".into(), ..Default::default() };
        assert!(gh.create_issue(&new).is_err());
        assert!(gh.create_issue(&new).is_err());
        assert_eq!(gh.create_issue(&new).unwrap_err(), ForgeError::Failed("no".into()));
        assert!(gh.create_issue(&NewIssue::default()).is_err());
        assert_eq!(exec.calls().len(), 3);
    }

    #[test]
    fn create_on_enterprise_host() {
        let exec = FakeExec::with(vec![ok("https://github.acme.com/o/r/issues/7\n")]);
        let new = NewIssue { title: "t".into(), ..Default::default() };
        assert_eq!(ghe(&exec).create_issue(&new).unwrap(), 7);
        assert_eq!(exec.calls()[0][3], "github.acme.com/o/r");
    }

    #[test]
    fn reaction_uses_graphql_mutation() {
        let exec = FakeExec::with(vec![ok(r#"{"data":{"addReaction":{}}}"#), ok(r#"{"data":{"removeReaction":{}}}"#)]);
        let gh = github(&exec);
        gh.toggle_issue_reaction("I_1", ReactionKind::Heart, true).unwrap();
        gh.toggle_issue_reaction("I_1", ReactionKind::Heart, false).unwrap();
        let calls = exec.calls();
        assert!(calls[0].iter().any(|a| a.contains("addReaction")));
        assert!(calls[1].iter().any(|a| a.contains("removeReaction")));
        assert!(calls[0].windows(2).any(|w| w == ["-f", "content=HEART"]));
        assert!(calls[0].windows(2).any(|w| w == ["-f", "subjectId=I_1"]));
    }

    #[test]
    fn labels_parse_and_argv() {
        let exec = FakeExec::with(vec![ok(
            r##"[{"name":"bug","color":"d73a4a","description":"Broken"},{"name":"x","color":"#fff","description":""},{"name":""}]"##,
        )]);
        let labels = github(&exec).issue_labels().unwrap();
        assert_eq!(
            exec.calls()[0],
            strs(&["label", "list", "--repo", "o/r", "--json", "name,color,description", "--limit", "300"])
        );
        assert_eq!(labels.len(), 2);
        assert_eq!(labels[0].description.as_deref(), Some("Broken"));
        assert_eq!(labels[1].color, "fff");
        assert_eq!(labels[1].description, None);
    }

    #[test]
    fn labels_invalid_json_is_an_error() {
        let exec = FakeExec::with(vec![ok("nope")]);
        assert!(github(&exec).issue_labels().is_err());
    }

    #[test]
    fn pickers_parse() {
        let exec = FakeExec::with(vec![
            ok(r#"{"data":{"repository":{"assignableUsers":{"nodes":[{"login":"a"},{"login":"b"}]}}}}"#),
            ok(r#"{"data":{"repository":{"milestones":{"nodes":[{"title":"v1"}]}}}}"#),
            ok(r#"{"data":{"viewer":{"login":"me"}}}"#),
            ok(r#"{"data":{"repository":null}}"#),
        ]);
        let gh = ghe(&exec);
        assert_eq!(gh.issue_assignees().unwrap(), vec!["a", "b"]);
        assert_eq!(gh.issue_milestones().unwrap(), vec!["v1"]);
        assert_eq!(gh.issue_viewer_login().unwrap(), "me");
        assert!(gh.issue_milestones().unwrap().is_empty());
        let calls = exec.calls();
        assert_eq!(&calls[0][..3], &strs(&["api", "--hostname", "github.acme.com"])[..]);
        assert!(calls[0].iter().any(|a| a.contains("assignableUsers(first:100)")));
        assert!(calls[1].iter().any(|a| a.contains("milestones(first:100,states:OPEN)")));
    }

    #[test]
    fn viewer_errors() {
        let exec = FakeExec::with(vec![ok(r#"{"data":{"viewer":{"login":""}}}"#), fail(4, "")]);
        let gh = github(&exec);
        assert!(gh.issue_viewer_login().is_err());
        assert_eq!(gh.issue_viewer_login().unwrap_err(), ForgeError::NotAuthenticated);
    }

    #[test]
    fn has_issues_enabled_is_fail_soft() {
        let exec = FakeExec::with(vec![
            ok(r#"{"data":{"repository":{"hasIssuesEnabled":false}}}"#),
            ok(r#"{"data":{"repository":{"hasIssuesEnabled":true}}}"#),
            fail(1, "boom"),
            fail(4, ""),
            ok("not json"),
            ok(r#"{"data":{"repository":null}}"#),
            Err(ForgeError::GhMissing),
        ]);
        let gh = github(&exec);
        assert!(!gh.has_issues_enabled());
        assert!(gh.has_issues_enabled());
        for _ in 0..5 {
            assert!(gh.has_issues_enabled(), "errors and odd answers assume enabled");
        }
        let call = &exec.calls()[0];
        assert!(call.iter().any(|a| a.contains("hasIssuesEnabled")));
        assert!(call.contains(&"owner=o".to_owned()) && call.contains(&"repo=r".to_owned()));
    }
}
