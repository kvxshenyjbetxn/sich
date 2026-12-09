//! Pure helpers for project groups (grouping the sidebar list, roll-up badge, auto-expand).

use std::collections::HashSet;

use sich_proto::{GroupId, GroupInfo, ProjectId, ProjectInfo, TerminalInfo};

use crate::agent_badge::Badge;
use crate::sidebar::project_badge;
use crate::workspace::WorkspaceKey;

/// Groups in order with their projects, plus the ungrouped projects. Projects whose group is
/// `None` or refers to an unknown group are ungrouped. Project order is preserved everywhere.
/// Flat (non-nested) grouping; the sidebar uses [`build_tree`] now.
#[cfg(test)]
#[allow(clippy::type_complexity)]
pub fn group_projects<'a>(
    projects: &'a [ProjectInfo],
    groups: &[GroupInfo],
) -> (Vec<(GroupInfo, Vec<&'a ProjectInfo>)>, Vec<&'a ProjectInfo>) {
    let mut grouped: Vec<(GroupInfo, Vec<&'a ProjectInfo>)> =
        groups.iter().map(|g| (g.clone(), Vec::new())).collect();
    let mut ungrouped = Vec::new();
    for p in projects {
        match p.group.and_then(|gid| grouped.iter_mut().find(|(g, _)| g.id == gid)) {
            Some((_, list)) => list.push(p),
            None => ungrouped.push(p),
        }
    }
    (grouped, ungrouped)
}

/// Separator of nested group names: group `game/unity` is a subgroup of group `game`. The daemon
/// only sees flat names; the tree exists only in the GUI.
pub const GROUP_SEP: char = '/';

/// Why a typed group name is not acceptable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupNameError {
    Empty,
    HasSeparator,
}

/// Why a rename / move / create plan could not be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupPlanError {
    Name(GroupNameError),
    /// A resulting name is already used (case-insensitively) by a group outside the change.
    Taken,
    UnknownGroup,
    /// The move target is not one of the valid targets.
    InvalidTarget,
}

/// Trimmed leaf name; rejects empty names and names containing the separator.
pub fn validate_group_name(raw: &str) -> Result<String, GroupNameError> {
    let t = raw.trim();
    if t.is_empty() {
        Err(GroupNameError::Empty)
    } else if t.contains(GROUP_SEP) {
        Err(GroupNameError::HasSeparator)
    } else {
        Ok(t.to_string())
    }
}

/// Full group name for menus: `game/minecraft` becomes `game / minecraft`.
pub fn path_label(name: &str) -> String {
    name.replace(GROUP_SEP, " / ")
}

fn prefix_of(name: &str) -> String {
    format!("{name}{GROUP_SEP}")
}

/// Index of the parent of `groups[i]`: the group whose name is the longest proper path prefix.
fn parent_index(groups: &[GroupInfo], i: usize) -> Option<usize> {
    let name = &groups[i].name;
    groups
        .iter()
        .enumerate()
        .filter(|(j, g)| *j != i && !g.name.is_empty() && name.starts_with(&prefix_of(&g.name)))
        .max_by_key(|(_, g)| g.name.len())
        .map(|(j, _)| j)
}

/// Label of `groups[i]` in the tree: the part after the parent's name (the full name for roots).
fn label_of(groups: &[GroupInfo], i: usize) -> String {
    match parent_index(groups, i) {
        Some(p) => groups[i].name[groups[p].name.len() + GROUP_SEP.len_utf8()..].to_string(),
        None => groups[i].name.clone(),
    }
}

/// Label of a group in the tree (what the sidebar shows); `None` for an unknown id.
pub fn group_label(groups: &[GroupInfo], id: GroupId) -> Option<String> {
    let i = groups.iter().position(|g| g.id == id)?;
    Some(label_of(groups, i))
}

/// Ids of the ancestors of a group, nearest first.
pub fn ancestor_ids(groups: &[GroupInfo], id: GroupId) -> Vec<GroupId> {
    let mut out = Vec::new();
    let mut cur = groups.iter().position(|g| g.id == id);
    while let Some(i) = cur {
        cur = parent_index(groups, i);
        if let Some(p) = cur {
            out.push(groups[p].id);
        }
    }
    out
}

/// A group in the tree with its subgroups and its own projects.
pub struct GroupNode<'a> {
    pub group: &'a GroupInfo,
    pub label: String,
    pub depth: usize,
    pub children: Vec<GroupNode<'a>>,
    pub projects: Vec<&'a ProjectInfo>,
}

impl<'a> GroupNode<'a> {
    /// Projects of this group and of all its subgroups.
    pub fn subtree_projects(&self) -> Vec<&'a ProjectInfo> {
        let mut out = self.projects.clone();
        for c in &self.children {
            out.extend(c.subtree_projects());
        }
        out
    }

    fn collect_projects(&self, chain: &mut Vec<GroupId>, out: &mut Vec<(&'a ProjectInfo, Vec<GroupId>)>) {
        chain.push(self.group.id);
        for c in &self.children {
            c.collect_projects(chain, out);
        }
        for p in &self.projects {
            out.push((p, chain.clone()));
        }
        chain.pop();
    }
}

/// The sidebar tree: root groups plus projects without a (known) group.
pub struct GroupTree<'a> {
    pub roots: Vec<GroupNode<'a>>,
    pub ungrouped: Vec<&'a ProjectInfo>,
}

impl<'a> GroupTree<'a> {
    /// Every project in sidebar order with the ids of all its ancestor groups (outermost first).
    pub fn flatten_projects(&self) -> Vec<(&'a ProjectInfo, Vec<GroupId>)> {
        let mut out = Vec::new();
        for r in &self.roots {
            r.collect_projects(&mut Vec::new(), &mut out);
        }
        out.extend(self.ungrouped.iter().map(|p| (*p, Vec::new())));
        out
    }
}

/// Builds the tree from flat names. A group's parent is the existing group whose name is the
/// longest proper path prefix of its name. Group order and project order are preserved; inside a
/// group, subgroups come before projects.
pub fn build_tree<'a>(projects: &'a [ProjectInfo], groups: &'a [GroupInfo]) -> GroupTree<'a> {
    let parents: Vec<Option<usize>> = (0..groups.len()).map(|i| parent_index(groups, i)).collect();
    fn node<'a>(
        i: usize,
        depth: usize,
        groups: &'a [GroupInfo],
        parents: &[Option<usize>],
        projects: &'a [ProjectInfo],
    ) -> GroupNode<'a> {
        GroupNode {
            group: &groups[i],
            label: label_of(groups, i),
            depth,
            children: (0..groups.len())
                .filter(|j| parents[*j] == Some(i))
                .map(|j| node(j, depth + 1, groups, parents, projects))
                .collect(),
            projects: projects.iter().filter(|p| p.group == Some(groups[i].id)).collect(),
        }
    }
    let roots = (0..groups.len())
        .filter(|i| parents[*i].is_none())
        .map(|i| node(i, 0, groups, &parents, projects))
        .collect();
    let ungrouped = projects
        .iter()
        .filter(|p| p.group.is_none_or(|gid| !groups.iter().any(|g| g.id == gid)))
        .collect();
    GroupTree { roots, ungrouped }
}

/// All groups in tree order (parent, then its subgroups depth-first).
pub fn tree_ordered_groups(groups: &[GroupInfo]) -> Vec<&GroupInfo> {
    fn walk<'a>(n: &GroupNode<'a>, out: &mut Vec<&'a GroupInfo>) {
        out.push(n.group);
        for c in &n.children {
            walk(c, out);
        }
    }
    let tree = build_tree(&[], groups);
    let mut out = Vec::new();
    for r in &tree.roots {
        walk(r, &mut out);
    }
    out
}

/// Indices of `groups[i]` and of every group whose name starts with `groups[i].name + "/"`.
fn subtree_indices(groups: &[GroupInfo], i: usize) -> Vec<usize> {
    let prefix = prefix_of(&groups[i].name);
    (0..groups.len()).filter(|j| *j == i || groups[*j].name.starts_with(&prefix)).collect()
}

/// Gives the group `id` the full name `new_full` and rewrites the names of all its descendants.
/// Parent-first; unchanged names are left out. `Taken` when a new name equals (ignoring case)
/// the name of a group outside the subtree.
fn replace_prefix_plan(
    groups: &[GroupInfo],
    i: usize,
    new_full: &str,
) -> Result<Vec<(GroupId, String)>, GroupPlanError> {
    let old_prefix = groups[i].name.clone();
    let mut sub = subtree_indices(groups, i);
    sub.sort_by_key(|j| groups[*j].name.len());
    let renamed: Vec<(GroupId, String, &str)> = sub
        .iter()
        .map(|j| {
            let g = &groups[*j];
            (g.id, format!("{new_full}{}", &g.name[old_prefix.len()..]), g.name.as_str())
        })
        .collect();
    let taken = groups.iter().enumerate().filter(|(j, _)| !sub.contains(j)).any(|(_, g)| {
        renamed.iter().any(|(_, new, _)| new.to_lowercase() == g.name.to_lowercase())
    });
    if taken {
        return Err(GroupPlanError::Taken);
    }
    Ok(renamed.into_iter().filter(|(_, new, old)| new != old).map(|(id, new, _)| (id, new)).collect())
}

/// Renaming group `id` to the new leaf `raw_leaf` (the parent part of its name stays).
pub fn rename_plan(
    groups: &[GroupInfo],
    id: GroupId,
    raw_leaf: &str,
) -> Result<Vec<(GroupId, String)>, GroupPlanError> {
    let leaf = validate_group_name(raw_leaf).map_err(GroupPlanError::Name)?;
    let i = groups.iter().position(|g| g.id == id).ok_or(GroupPlanError::UnknownGroup)?;
    let new_full = match parent_index(groups, i) {
        Some(p) => format!("{}{leaf}", prefix_of(&groups[p].name)),
        None => leaf,
    };
    replace_prefix_plan(groups, i, &new_full)
}

/// Groups that group `id` can be moved under: all except itself, its descendants and its current
/// parent, in tree order.
pub fn group_move_targets(groups: &[GroupInfo], id: GroupId) -> Vec<&GroupInfo> {
    let Some(i) = groups.iter().position(|g| g.id == id) else {
        return Vec::new();
    };
    let sub: Vec<GroupId> = subtree_indices(groups, i).into_iter().map(|j| groups[j].id).collect();
    let parent = parent_index(groups, i).map(|p| groups[p].id);
    tree_ordered_groups(groups)
        .into_iter()
        .filter(|g| !sub.contains(&g.id) && Some(g.id) != parent)
        .collect()
}

/// "To top level" is offered only for a nested group.
pub fn can_move_to_top_level(groups: &[GroupInfo], id: GroupId) -> bool {
    groups.iter().position(|g| g.id == id).is_some_and(|i| parent_index(groups, i).is_some())
}

/// Moves group `id` (with its descendants) under `target`, or to the top level for `None`.
pub fn move_plan(
    groups: &[GroupInfo],
    id: GroupId,
    target: Option<GroupId>,
) -> Result<Vec<(GroupId, String)>, GroupPlanError> {
    let i = groups.iter().position(|g| g.id == id).ok_or(GroupPlanError::UnknownGroup)?;
    let leaf = label_of(groups, i);
    let new_full = match target {
        Some(t) => {
            let tg = group_move_targets(groups, id)
                .into_iter()
                .find(|g| g.id == t)
                .ok_or(GroupPlanError::InvalidTarget)?;
            format!("{}{leaf}", prefix_of(&tg.name))
        }
        None if can_move_to_top_level(groups, id) => leaf,
        None => return Err(GroupPlanError::InvalidTarget),
    };
    replace_prefix_plan(groups, i, &new_full)
}

/// Full name of a new group `raw_leaf` under `parent` (or at the top level).
pub fn create_name(
    groups: &[GroupInfo],
    parent: Option<GroupId>,
    raw_leaf: &str,
) -> Result<String, GroupPlanError> {
    let leaf = validate_group_name(raw_leaf).map_err(GroupPlanError::Name)?;
    let full = match parent {
        Some(p) => {
            let pg = groups.iter().find(|g| g.id == p).ok_or(GroupPlanError::UnknownGroup)?;
            format!("{}{leaf}", prefix_of(&pg.name))
        }
        None => leaf,
    };
    if groups.iter().any(|g| g.name.to_lowercase() == full.to_lowercase()) {
        return Err(GroupPlanError::Taken);
    }
    Ok(full)
}

/// Ids to remove for deleting group `id`: the group and all its descendants, deepest first.
pub fn delete_plan(groups: &[GroupInfo], id: GroupId) -> Vec<GroupId> {
    let Some(i) = groups.iter().position(|g| g.id == id) else {
        return Vec::new();
    };
    let mut sub = subtree_indices(groups, i);
    sub.sort_by_key(|j| std::cmp::Reverse(groups[*j].name.len()));
    sub.into_iter().map(|j| groups[j].id).collect()
}

/// Whether group `id` has subgroups.
pub fn has_subgroups(groups: &[GroupInfo], id: GroupId) -> bool {
    groups.iter().position(|g| g.id == id).is_some_and(|i| subtree_indices(groups, i).len() > 1)
}

/// Roll-up badge of every terminal in every worktree of the given projects (the most important
/// of the per-project roll-ups).
pub fn group_badge(projects: &[&ProjectInfo], infos: &[TerminalInfo]) -> Option<Badge> {
    best_of(projects.iter().filter_map(|p| project_badge(p, infos)))
}

fn best_of(badges: impl IntoIterator<Item = Badge>) -> Option<Badge> {
    let mut best: Option<Badge> = None;
    for b in badges {
        if best.as_ref().is_none_or(|x| b.kind < x.kind) {
            best = Some(b);
        }
    }
    best
}

/// Makes the selected worktree visible: removes its project (and that project's group) from the
/// collapsed sets.
#[cfg(test)]
pub fn expand_to(
    key: &WorkspaceKey,
    projects: &[ProjectInfo],
    collapsed: &mut HashSet<ProjectId>,
    collapsed_groups: &mut HashSet<GroupId>,
) {
    expand_to_in(key, projects, &[], collapsed, collapsed_groups);
}

/// Like [`expand_to`], also expanding every ancestor group of the project's group.
pub fn expand_to_in(
    key: &WorkspaceKey,
    projects: &[ProjectInfo],
    groups: &[GroupInfo],
    collapsed: &mut HashSet<ProjectId>,
    collapsed_groups: &mut HashSet<GroupId>,
) {
    if !matches!(key, WorkspaceKey::Worktree(_)) {
        return;
    }
    for p in projects {
        if p.worktrees.iter().any(|w| WorkspaceKey::Worktree(w.path.clone()) == *key) {
            collapsed.remove(&p.id);
            if let Some(g) = p.group {
                collapsed_groups.remove(&g);
                for a in ancestor_ids(groups, g) {
                    collapsed_groups.remove(&a);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sich_proto::{AgentKind, AgentState, AgentStatus, WorktreeInfo};

    use super::*;
    use crate::agent_badge::BadgeKind;

    fn project(id: u64, group: Option<u64>, wts: &[&str]) -> ProjectInfo {
        ProjectInfo {
            id,
            name: format!("p{id}"),
            path: PathBuf::from(wts.first().copied().unwrap_or("/x")),
            is_git: true,
            worktrees: wts
                .iter()
                .map(|p| WorktreeInfo {
                    path: PathBuf::from(p),
                    branch: None,
                    head: String::new(),
                    is_main: false,
                    dirty: false,
                })
                .collect(),
            error: None,
            group,
        }
    }

    fn group(id: u64, name: &str) -> GroupInfo {
        GroupInfo { id, name: name.into() }
    }

    fn term(id: u64, worktree: &str, state: AgentState, unread: bool) -> TerminalInfo {
        TerminalInfo {
            id,
            title: String::new(),
            cwd: PathBuf::new(),
            cols: 80,
            rows: 24,
            exited: None,
            created_unix_ms: id,
            worktree: Some(PathBuf::from(worktree)),
            agent: Some(AgentStatus {
                kind: AgentKind::Claude,
                state,
                unread,
                since_unix_ms: 1,
                detail: None,
                model: None,
                title: None,
                prompt: None,
                message: None,
                subagents: Vec::new(),
                session_id: None,
            }),
        }
    }

    #[test]
    fn groups_keep_order_and_collect_their_projects() {
        let projects = vec![
            project(1, Some(2), &["/a"]),
            project(2, None, &["/b"]),
            project(3, Some(1), &["/c"]),
            project(4, Some(2), &["/d"]),
        ];
        let groups = vec![group(1, "g1"), group(2, "g2"), group(3, "empty")];
        let (grouped, ungrouped) = group_projects(&projects, &groups);
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0].0.id, 1);
        assert_eq!(grouped[0].1.iter().map(|p| p.id).collect::<Vec<_>>(), [3]);
        assert_eq!(grouped[1].1.iter().map(|p| p.id).collect::<Vec<_>>(), [1, 4]);
        assert!(grouped[2].1.is_empty());
        assert_eq!(ungrouped.iter().map(|p| p.id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn unknown_group_means_ungrouped() {
        let projects = vec![project(1, Some(99), &["/a"]), project(2, None, &["/b"])];
        let (grouped, ungrouped) = group_projects(&projects, &[]);
        assert!(grouped.is_empty());
        assert_eq!(ungrouped.len(), 2);
    }

    #[test]
    fn no_projects_no_groups() {
        let (grouped, ungrouped) = group_projects(&[], &[]);
        assert!(grouped.is_empty() && ungrouped.is_empty());
    }

    #[test]
    fn group_badge_rolls_up_all_worktrees_of_all_projects() {
        let p1 = project(1, Some(1), &["/a", "/a-x"]);
        let p2 = project(2, Some(1), &["/b"]);
        let infos = vec![
            term(1, "/a-x", AgentState::Done, true),
            term(2, "/b", AgentState::Working, false),
            term(3, "/other", AgentState::Waiting, false),
        ];
        let b = group_badge(&[&p1, &p2], &infos).unwrap();
        assert_eq!(b.kind, BadgeKind::Working);
        let infos = vec![term(1, "/a-x", AgentState::Waiting, false), infos[1].clone()];
        assert_eq!(group_badge(&[&p1, &p2], &infos).unwrap().kind, BadgeKind::Waiting);
    }

    #[test]
    fn group_badge_none_without_agents_or_projects() {
        let p1 = project(1, Some(1), &["/a"]);
        assert!(group_badge(&[&p1], &[]).is_none());
        assert!(group_badge(&[], &[term(1, "/a", AgentState::Working, false)]).is_none());
        assert!(group_badge(&[&p1], &[term(1, "/a", AgentState::Idle, false)]).is_none());
    }

    #[test]
    fn expand_to_opens_project_and_its_group() {
        let projects = vec![project(1, Some(5), &["/a", "/a-x"]), project(2, Some(6), &["/b"])];
        let mut collapsed: HashSet<ProjectId> = [1, 2].into();
        let mut cg: HashSet<GroupId> = [5, 6].into();
        expand_to(&WorkspaceKey::Worktree("/a-x".into()), &projects, &mut collapsed, &mut cg);
        assert_eq!(collapsed, HashSet::from([2]));
        assert_eq!(cg, HashSet::from([6]));
    }

    fn gs(names: &[&str]) -> Vec<GroupInfo> {
        names.iter().enumerate().map(|(i, n)| group(i as u64 + 1, n)).collect()
    }

    fn ids(v: &[(GroupId, String)]) -> Vec<(u64, &str)> {
        v.iter().map(|(i, n)| (*i, n.as_str())).collect()
    }

    #[test]
    fn tree_roots_nesting_and_labels() {
        let groups = gs(&["game", "work", "game/minecraft", "game/unity", "game/unity/mods"]);
        let projects = vec![
            project(1, Some(4), &["/a"]),
            project(2, None, &["/b"]),
            project(3, Some(1), &["/c"]),
            project(4, Some(3), &["/d"]),
            project(5, Some(4), &["/e"]),
            project(6, Some(99), &["/f"]),
        ];
        let tree = build_tree(&projects, &groups);
        assert_eq!(tree.roots.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["game", "work"]);
        let game = &tree.roots[0];
        assert_eq!(game.children.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["minecraft", "unity"]);
        assert_eq!(game.children[1].children[0].label, "mods");
        assert_eq!(game.children[1].children[0].depth, 2);
        assert_eq!(game.projects.iter().map(|p| p.id).collect::<Vec<_>>(), [3]);
        assert_eq!(game.children[1].projects.iter().map(|p| p.id).collect::<Vec<_>>(), [1, 5]);
        assert_eq!(tree.ungrouped.iter().map(|p| p.id).collect::<Vec<_>>(), [2, 6]);
    }

    #[test]
    fn tree_uses_longest_prefix_and_orphans_stay_roots() {
        let groups = gs(&["a/b/c", "a", "x/y", "a/b"]);
        let tree = build_tree(&[], &groups);
        // "a/b/c" is a child of "a/b" (longest prefix), not of "a"; "x/y" is an orphan root.
        assert_eq!(tree.roots.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["a", "x/y"]);
        assert_eq!(tree.roots[0].children.len(), 1);
        assert_eq!(tree.roots[0].children[0].label, "b");
        assert_eq!(tree.roots[0].children[0].children[0].label, "c");
        // Missing middle group: "a/b/c" with only "a" shows "b/c" under "a".
        let groups = gs(&["a", "a/b/c"]);
        let tree = build_tree(&[], &groups);
        assert_eq!(tree.roots[0].children[0].label, "b/c");
        // Prefix match is exact case and needs the separator.
        let groups = gs(&["a", "A/b", "ab/c"]);
        let tree = build_tree(&[], &groups);
        assert_eq!(tree.roots.len(), 3);
    }

    #[test]
    fn tree_keeps_daemon_order_and_children_before_projects_in_flatten() {
        let groups = gs(&["z", "z/b", "z/a"]);
        let projects = vec![project(1, Some(1), &["/a"]), project(2, Some(2), &["/b"]), project(3, None, &["/c"])];
        let tree = build_tree(&projects, &groups);
        assert_eq!(tree.roots[0].children.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        let flat = tree.flatten_projects();
        assert_eq!(flat.iter().map(|(p, _)| p.id).collect::<Vec<_>>(), [2, 1, 3]);
        assert_eq!(flat[0].1, [1, 2]);
        assert_eq!(flat[1].1, [1]);
        assert!(flat[2].1.is_empty());
    }

    #[test]
    fn tree_ordered_groups_is_depth_first() {
        let groups = gs(&["a", "b", "a/x", "b/y", "a/x/z"]);
        let names: Vec<&str> = tree_ordered_groups(&groups).iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["a", "a/x", "a/x/z", "b", "b/y"]);
    }

    #[test]
    fn subtree_badge_rolls_up_nested_projects() {
        let groups = gs(&["game", "game/unity"]);
        let projects = vec![project(1, Some(1), &["/a"]), project(2, Some(2), &["/b"])];
        let tree = build_tree(&projects, &groups);
        let infos = vec![term(1, "/b", AgentState::Waiting, false)];
        let sub = tree.roots[0].subtree_projects();
        assert_eq!(sub.len(), 2);
        assert_eq!(group_badge(&sub, &infos).unwrap().kind, BadgeKind::Waiting);
        assert!(group_badge(&tree.roots[0].projects, &infos).is_none());
    }

    #[test]
    fn expand_to_opens_all_ancestor_groups() {
        let groups = gs(&["game", "game/unity", "game/unity/mods", "work"]);
        let projects = vec![project(1, Some(3), &["/a", "/a-x"])];
        let mut collapsed: HashSet<ProjectId> = [1].into();
        let mut cg: HashSet<GroupId> = [1, 2, 3, 4].into();
        expand_to_in(&WorkspaceKey::Worktree("/a-x".into()), &projects, &groups, &mut collapsed, &mut cg);
        assert!(collapsed.is_empty());
        assert_eq!(cg, HashSet::from([4]));
        assert_eq!(ancestor_ids(&groups, 3), [2, 1]);
        assert!(ancestor_ids(&groups, 1).is_empty());
        assert!(ancestor_ids(&groups, 99).is_empty());
    }

    #[test]
    fn validate_name_trims_and_rejects_empty_and_separator() {
        assert_eq!(validate_group_name("  game "), Ok("game".into()));
        assert_eq!(validate_group_name(" \t"), Err(GroupNameError::Empty));
        assert_eq!(validate_group_name("a/b"), Err(GroupNameError::HasSeparator));
        assert_eq!(validate_group_name(" / "), Err(GroupNameError::HasSeparator));
    }

    #[test]
    fn path_label_spaces_the_separator() {
        assert_eq!(path_label("game/minecraft"), "game / minecraft");
        assert_eq!(path_label("solo"), "solo");
        assert_eq!(group_label(&gs(&["a", "a/b"]), 2).as_deref(), Some("b"));
        assert_eq!(group_label(&gs(&["a"]), 9), None);
    }

    #[test]
    fn rename_cascades_to_descendants_parent_first() {
        let groups = gs(&["game", "game/unity/mods", "game/unity", "gamer", "work"]);
        let plan = rename_plan(&groups, 1, " play ").unwrap();
        assert_eq!(ids(&plan), [(1, "play"), (3, "play/unity"), (2, "play/unity/mods")]);
        // A nested group keeps its parent prefix.
        let plan = rename_plan(&groups, 3, "engine").unwrap();
        assert_eq!(ids(&plan), [(3, "game/engine"), (2, "game/engine/mods")]);
    }

    #[test]
    fn rename_case_only_and_same_name() {
        let groups = gs(&["game", "game/unity"]);
        let plan = rename_plan(&groups, 1, "Game").unwrap();
        assert_eq!(ids(&plan), [(1, "Game"), (2, "Game/unity")]);
        assert!(rename_plan(&groups, 1, "game").unwrap().is_empty());
    }

    #[test]
    fn rename_collisions_and_errors() {
        let groups = gs(&["game", "game/unity", "work", "game/work"]);
        assert_eq!(rename_plan(&groups, 1, "WORK"), Err(GroupPlanError::Taken));
        assert_eq!(rename_plan(&groups, 2, "WORK"), Err(GroupPlanError::Taken));
        assert_eq!(rename_plan(&groups, 2, "a/b"), Err(GroupPlanError::Name(GroupNameError::HasSeparator)));
        assert_eq!(rename_plan(&groups, 2, " "), Err(GroupPlanError::Name(GroupNameError::Empty)));
        assert_eq!(rename_plan(&groups, 9, "x"), Err(GroupPlanError::UnknownGroup));
        // Same leaf under different parents is fine.
        let groups = gs(&["game", "work", "game/unity"]);
        assert!(rename_plan(&groups, 3, "unity").unwrap().is_empty());
    }

    #[test]
    fn move_targets_exclude_self_descendants_and_parent() {
        let groups = gs(&["a", "a/b", "a/b/c", "d", "d/e"]);
        let names = |id| group_move_targets(&groups, id).iter().map(|g| g.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(2), ["d", "d/e"]);
        assert_eq!(names(1), ["d", "d/e"]);
        assert_eq!(names(4), ["a", "a/b", "a/b/c"]);
        assert_eq!(names(5), ["a", "a/b", "a/b/c"]);
        assert!(group_move_targets(&groups, 99).is_empty());
        assert!(can_move_to_top_level(&groups, 2));
        assert!(!can_move_to_top_level(&groups, 1));
        assert!(!can_move_to_top_level(&groups, 99));
    }

    #[test]
    fn move_plan_under_target_and_to_top_level() {
        let groups = gs(&["a", "a/b", "a/b/c", "d"]);
        let plan = move_plan(&groups, 2, Some(4)).unwrap();
        assert_eq!(ids(&plan), [(2, "d/b"), (3, "d/b/c")]);
        let plan = move_plan(&groups, 2, None).unwrap();
        assert_eq!(ids(&plan), [(2, "b"), (3, "b/c")]);
        let plan = move_plan(&groups, 4, Some(3)).unwrap();
        assert_eq!(ids(&plan), [(4, "a/b/c/d")]);
    }

    #[test]
    fn move_plan_rejects_invalid_targets_and_collisions() {
        let groups = gs(&["a", "a/b", "a/b/c", "d", "d/b", "b"]);
        assert_eq!(move_plan(&groups, 1, Some(1)), Err(GroupPlanError::InvalidTarget));
        assert_eq!(move_plan(&groups, 1, Some(3)), Err(GroupPlanError::InvalidTarget));
        assert_eq!(move_plan(&groups, 2, Some(1)), Err(GroupPlanError::InvalidTarget));
        assert_eq!(move_plan(&groups, 1, None), Err(GroupPlanError::InvalidTarget));
        assert_eq!(move_plan(&groups, 2, Some(4)), Err(GroupPlanError::Taken));
        assert_eq!(move_plan(&groups, 2, None), Err(GroupPlanError::Taken));
        assert_eq!(move_plan(&groups, 9, None), Err(GroupPlanError::UnknownGroup));
    }

    #[test]
    fn create_name_under_parent_and_collisions() {
        let groups = gs(&["game", "game/unity"]);
        assert_eq!(create_name(&groups, Some(1), " mc "), Ok("game/mc".into()));
        assert_eq!(create_name(&groups, None, "work"), Ok("work".into()));
        assert_eq!(create_name(&groups, Some(1), "UNITY"), Err(GroupPlanError::Taken));
        assert_eq!(create_name(&groups, None, "Game"), Err(GroupPlanError::Taken));
        assert_eq!(create_name(&groups, Some(1), "a/b"), Err(GroupPlanError::Name(GroupNameError::HasSeparator)));
        assert_eq!(create_name(&groups, Some(9), "x"), Err(GroupPlanError::UnknownGroup));
    }

    #[test]
    fn delete_plan_is_deepest_first() {
        let groups = gs(&["a", "a/b", "a/b/c", "ab", "a/d"]);
        let plan = delete_plan(&groups, 1);
        assert_eq!(plan.len(), 4);
        assert_eq!(plan[0], 3);
        assert_eq!(*plan.last().unwrap(), 1);
        assert!(!plan.contains(&4));
        assert_eq!(delete_plan(&groups, 4), [4]);
        assert!(delete_plan(&groups, 9).is_empty());
        assert!(has_subgroups(&groups, 1));
        assert!(!has_subgroups(&groups, 4));
    }

    #[test]
    fn expand_to_ignores_home_and_ungrouped_projects() {
        let projects = vec![project(1, None, &["/a"])];
        let mut collapsed: HashSet<ProjectId> = [1].into();
        let mut cg: HashSet<GroupId> = [5].into();
        expand_to(&WorkspaceKey::Home, &projects, &mut collapsed, &mut cg);
        assert_eq!(collapsed.len(), 1);
        expand_to(&WorkspaceKey::Worktree("/a".into()), &projects, &mut collapsed, &mut cg);
        assert!(collapsed.is_empty());
        assert_eq!(cg, HashSet::from([5]));
    }
}
