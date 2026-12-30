mod changelists;
mod directories;
mod header;

use super::{
    branches::Operation,
    ui::{diff_side_title, icon_button, name, short_repo_names},
    *,
};
use std::{
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::ErrorKind,
    ops::Bound::{Excluded, Unbounded},
};

pub(super) const DEFAULT_WIDTH: u32 = 280;
const QUIET_REPOSITORIES: &str = "quiet-repositories";

#[derive(Clone)]
pub enum Row {
    Repo(PathBuf),
    File(PathBuf),
    Group(PathBuf, Group),
    Directory {
        root: PathBuf,
        group: Group,
        path: PathBuf,
    },
    Incoming(PathBuf, PathBuf, xml::Incoming),
}

fn item(id: &str, title: &str) -> Value {
    json!({"id":id,"title":title})
}

#[cfg(test)]
#[test]
fn changelist_actions_precede_revert_on_eligible_groups() {
    let (_, input) = std::sync::mpsc::channel();
    let mut app = Workspace::new(Client::new(Vec::new(), input));
    assert_eq!(
        Group::Modified.menu(&app),
        [
            item("changelist-group", "Move all to changelist…"),
            item("revert-group", "Revert all changes in this group"),
        ]
    );
    app.chinese = true;
    assert_eq!(
        Group::Changelist("review".into()).menu(&app),
        [
            item("rename-changelist", "重命名变更列表…"),
            item("delete-changelist", "删除变更列表"),
            item("changelist-group", "将此分组移至变更列表…"),
            item("revert-group", "还原此分组全部改动"),
        ]
    );
    assert!(Group::Conflict.menu(&app).is_empty());
    assert_eq!(
        Group::Unversioned.menu(&app),
        [item("add-group", "全部加入版本控制")]
    );
}

#[cfg(test)]
#[test]
fn removal_selection_follows_owned_descendants_and_clears_all_removal_ancestors() {
    let (_, input) = std::sync::mpsc::channel();
    let mut app = Workspace::new(Client::new(Vec::new(), input));
    let root = PathBuf::from("copy");
    let tree = root.join("tree");
    let keep = tree.join("sub/deep/keep.txt");
    let sibling = tree.join("sibling.txt");
    let selected = BTreeSet::from([
        tree.clone(),
        tree.join("sub"),
        tree.join("sub/deep"),
        keep.clone(),
        sibling.clone(),
    ]);

    app.repositories
        .insert(tree.join("other-copy"), Repository::default());
    app.externals.insert(tree.join("external"));
    for status in ["missing", "deleted"] {
        app.selected.clear();
        let changes = [
            ("tree", status, None, false),
            ("tree/sub", "deleted", None, false),
            ("tree/sub/deep", "missing", None, false),
            ("tree/sub/deep/keep.txt", status, Some("review"), false),
            ("tree/sibling.txt", status, None, false),
            ("tree/local.txt", "unversioned", None, false),
            ("tree/edited.txt", "modified", None, false),
            ("tree/conflict.txt", status, None, true),
            ("tree/other-copy/file.txt", status, None, false),
            ("tree/external/file.txt", status, None, false),
            ("tree-extra.txt", status, None, false),
        ]
        .into_iter()
        .map(|(name, item, changelist, tree_conflict)| {
            let path = root.join(name);
            (
                path.clone(),
                Change {
                    path,
                    item: item.into(),
                    props: "none".into(),
                    changelist: changelist.map(str::to_owned),
                    tree_conflict,
                    copied: false,
                },
            )
        })
        .collect();
        app.repositories.insert(
            root.clone(),
            Repository {
                changes,
                ..Repository::default()
            },
        );

        let parent = Row::File(tree.clone());
        app.set_checked(&parent, true);
        assert_eq!(app.selected, selected);
        app.set_checked(&Row::File(keep.clone()), false);
        assert_eq!(app.selected, BTreeSet::from([sibling.clone()]));

        app.set_checked(&parent, true);
        app.set_checked(
            &Row::Directory {
                root: root.clone(),
                group: Group::Changelist("review".into()),
                path: tree.join("sub/deep"),
            },
            false,
        );
        assert_eq!(app.selected, BTreeSet::from([sibling.clone()]));
    }
    app.shutdown();
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Group {
    Conflict,
    Modified,
    Changelist(String),
    Unversioned,
    Incoming,
}

impl Group {
    fn of(change: &Change) -> Self {
        if change.conflict() {
            Self::Conflict
        } else if change.item == "unversioned" {
            Self::Unversioned
        } else if let Some(list) = &change.changelist {
            Self::Changelist(list.clone())
        } else {
            Self::Modified
        }
    }

    fn title<'a, W: Write + 'static>(&'a self, workspace: &Workspace<W>) -> &'a str {
        match self {
            Self::Conflict => workspace.tr("Conflicts", "冲突"),
            Self::Modified => workspace.tr("Changes", "已修改"),
            Self::Changelist(name) => name,
            Self::Unversioned => workspace.tr("Unversioned", "未受控"),
            Self::Incoming => workspace.tr("Incoming", "远端待更新"),
        }
    }

    fn directory_checkable(&self) -> bool {
        matches!(
            self,
            Self::Modified | Self::Changelist(_) | Self::Unversioned
        )
    }

    fn menu<W: Write + 'static>(&self, workspace: &Workspace<W>) -> Vec<Value> {
        let text = |key| ui::localized_text(workspace.chinese, key);
        let move_all = || item("changelist-group", text("moveGroupToChangelist"));
        let revert = || {
            item(
                "revert-group",
                workspace.tr("Revert all changes in this group", "还原此分组全部改动"),
            )
        };
        match self {
            Self::Modified => vec![move_all(), revert()],
            Self::Changelist(_) => vec![
                item("rename-changelist", text("renameChangelistMenu")),
                item("delete-changelist", text("deleteChangelist")),
                move_all(),
                revert(),
            ],
            Self::Unversioned => vec![item(
                "add-group",
                workspace.tr("Add all to SVN", "全部加入版本控制"),
            )],
            Self::Conflict | Self::Incoming => Vec::new(),
        }
    }
}

pub(super) fn row_id(kind: &str, key: impl Hash) -> String {
    let mut hash = DefaultHasher::new();
    key.hash(&mut hash);
    format!("{kind}-{:016x}", hash.finish())
}

fn remove_unversioned_target(target: &Path, kind: fs::FileType) -> std::io::Result<()> {
    #[cfg(windows)]
    if std::os::windows::fs::FileTypeExt::is_symlink_dir(&kind) {
        return fs::remove_dir(target);
    }
    if kind.is_dir() {
        fs::remove_dir_all(target)
    } else {
        fs::remove_file(target)
    }
}

fn apply_folds(
    rows: &mut [Value],
    previous: &BTreeMap<String, bool>,
    current: &mut BTreeMap<String, bool>,
) {
    for row in rows {
        if let Some(children) = row["items"]
            .as_array_mut()
            .filter(|items| !items.is_empty())
        {
            apply_folds(children, previous, current);
            let id = row["id"].as_str().unwrap().to_owned();
            let open = previous
                .get(&id)
                .copied()
                .unwrap_or_else(|| row["expanded"].as_bool().unwrap_or(true));
            row["expanded"] = open.into();
            current.insert(id, open);
        } else if let Some(row) = row.as_object_mut() {
            row.remove("expanded");
        }
    }
}

fn omit_expanded(rows: &mut [Value]) {
    for row in rows {
        if let Some(row) = row.as_object_mut() {
            row.remove("expanded");
            if let Some(children) = row.get_mut("items").and_then(Value::as_array_mut) {
                omit_expanded(children);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn only_branches_keep_fold_state_and_reset_payload_keeps_ids() {
    let mut rows = vec![json!({"id":"repo","items":[
        {"id":"group","items":[{"id":"dir","items":[{"id":"file","checked":true}]}]},
        {"id":"closed","expanded":false,"items":[{"id":"leaf"}]},
        {"id":"opened","expanded":false,"items":[{"id":"other-leaf"}]},
        {"id":"empty","expanded":true,"items":[]}
    ]})];
    let previous = BTreeMap::from([
        ("group".into(), false),
        ("opened".into(), true),
        ("stale".into(), false),
    ]);
    let mut current = BTreeMap::new();
    apply_folds(&mut rows, &previous, &mut current);
    assert_eq!(
        current,
        BTreeMap::from([
            ("repo".into(), true),
            ("group".into(), false),
            ("closed".into(), false),
            ("opened".into(), true),
            ("dir".into(), true)
        ])
    );
    assert_eq!(rows[0]["items"][0]["expanded"], false);
    assert_eq!(rows[0]["items"][1]["expanded"], false);
    assert_eq!(rows[0]["items"][2]["expanded"], true);
    assert!(rows[0]["items"][3].get("expanded").is_none());
    omit_expanded(&mut rows);
    let dir = &rows[0]["items"][0]["items"][0];
    assert_eq!(dir["id"], "dir");
    assert_eq!(dir["items"][0]["checked"], true);
    assert!(dir.get("expanded").is_none());
    assert!(rows[0]["items"][0].get("expanded").is_none());
}

#[cfg(test)]
#[test]
fn quiet_repositories_group_follows_activity_until_the_user_folds_it() {
    use std::io::BufReader;

    let fixture = tempfile::tempdir().unwrap();
    let quiet = fixture.path().join("a-quiet");
    let changed = quiet.join("b-changes");
    let failed = fixture.path().join("c-error");
    let incoming = fixture.path().join("d-incoming");
    let other_quiet = fixture.path().join("z-quiet");
    let file = changed.join("file.txt");
    let change = Change {
        path: file.clone(),
        item: "modified".into(),
        props: "none".into(),
        changelist: None,
        tree_conflict: false,
        copied: false,
    };

    let log = tempfile::NamedTempFile::new().unwrap();
    let mut output = BufReader::new(log.reopen().unwrap());
    let (_, input) = std::sync::mpsc::channel();
    let mut app = Workspace::new(Client::new(log.reopen().unwrap(), input));
    for root in [&quiet, &changed, &failed, &incoming, &other_quiet] {
        app.repositories.insert(root.clone(), Repository::default());
    }
    // The parent can still have a cached status for a file owned by the nested working copy.
    app.repositories
        .get_mut(&quiet)
        .unwrap()
        .changes
        .insert(file.clone(), change.clone());
    app.repositories
        .get_mut(&changed)
        .unwrap()
        .changes
        .insert(file, change);
    app.repositories.get_mut(&failed).unwrap().error = Some("SVN error".into());
    app.repositories
        .get_mut(&incoming)
        .unwrap()
        .incoming
        .insert(incoming.join("remote.txt"), xml::Incoming::Modified);
    app.open.insert("changes".into());

    let render_items = |output: &mut BufReader<std::fs::File>| {
        loop {
            let event = crate::protocol::read(output).unwrap().unwrap();
            if event["method"] == "winc/render" {
                let scroll = event["params"]["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|node| node["id"] == "changes-scroll")
                    .unwrap();
                let children = scroll["children"].as_array().unwrap();
                assert_eq!(children.len(), 1);
                let tree = &children[0];
                assert_eq!(tree["id"], "changes-tree");
                break tree["items"].as_array().unwrap().clone();
            }
        }
    };
    let texts = |rows: &[Value]| {
        rows.iter()
            .map(|row| row["text"].clone())
            .collect::<Vec<_>>()
    };
    app.render_changes();
    let rows = render_items(&mut output);
    assert_eq!(
        texts(&rows),
        [
            "b-changes",
            "c-error",
            "d-incoming",
            "Repositories without changes"
        ]
    );
    assert_eq!(rows[0]["checked"], false);
    assert_eq!(rows[1]["detail"], "SVN error");
    assert_eq!(rows[2]["detail"], "↓ 1");
    assert!(rows[2].get("count").is_none());
    let group = &rows[3];
    assert_eq!(group["id"], "quiet-repositories");
    assert_eq!(group["count"], 2);
    assert_eq!(group["expanded"], false);
    assert!(group.get("checked").is_none());
    let quiet_rows = group["items"].as_array().unwrap();
    assert_eq!(texts(quiet_rows), ["a-quiet", "z-quiet"]);
    for (row, root) in quiet_rows.iter().zip([&quiet, &other_quiet]) {
        assert_eq!(row["icon"], "winc:folder");
        assert_eq!(
            row["menu"],
            json!(app.repository_menu(root, &app.repositories[root]))
        );
        assert!(row.get("checked").is_none());
        assert!(row.get("count").is_none());
        assert!(row.get("expanded").is_none());
        assert!(matches!(
            app.actions.get(row["id"].as_str().unwrap()),
            Some(Row::Repo(path)) if path == root
        ));
    }
    assert!(!app.actions.contains_key("quiet-repositories"));

    app.pick = Some(quiet.clone());
    app.render_changes();
    let picked = render_items(&mut output);
    assert_eq!(picked.len(), 1);
    assert_eq!(picked[0]["id"], "quiet-repositories");
    assert_eq!(picked[0]["expanded"], true);
    assert_eq!(picked[0]["items"], json!([quiet_rows[0]]));
    app.pick = None;
    app.render_changes();
    assert_eq!(render_items(&mut output)[3]["expanded"], false);

    app.repositories.get_mut(&changed).unwrap().changes.clear();
    app.repositories.get_mut(&failed).unwrap().error = None;
    app.repositories
        .get_mut(&incoming)
        .unwrap()
        .incoming
        .clear();
    app.render_changes();
    let clean = render_items(&mut output);
    assert_eq!(clean.len(), 1);
    assert_eq!(clean[0]["id"], "quiet-repositories");
    assert_eq!(clean[0]["count"], 5);
    assert_eq!(clean[0]["expanded"], true);
    let clean_repos = clean[0]["items"].as_array().unwrap();
    assert_eq!(
        texts(clean_repos),
        ["a-quiet", "b-changes", "c-error", "d-incoming", "z-quiet"]
    );
    assert!(
        clean_repos
            .iter()
            .all(|row| row.get("count").is_none() && row.get("expanded").is_none())
    );
    assert_eq!(app.quiet_expanded, None);
    assert_eq!(
        app.changes_expanded,
        BTreeMap::from([("quiet-repositories".into(), true)])
    );

    app.change(&json!({"id":"changes-tree","property":"expanded",
        "item":"quiet-repositories","value":false}));
    app.render_changes();
    assert_eq!(render_items(&mut output)[0]["expanded"], false);
    assert_eq!(app.quiet_expanded, Some(false));
    for open in [true, false] {
        app.toggle_fold_all();
        assert_eq!(render_items(&mut output)[0]["expanded"], open);
        assert_eq!(app.quiet_expanded, Some(open));
    }

    app.reset_scope();
    assert_eq!(app.quiet_expanded, None);
    assert!(app.changes_expanded.is_empty());
    app.shutdown();
}

#[cfg(test)]
#[test]
fn repository_upgrade_precedes_revert_and_remove() {
    let (_, input) = std::sync::mpsc::channel();
    let mut app = Workspace::new(Client::new(Vec::new(), input));
    let copy = tempfile::tempdir().unwrap();
    let repo = Repository {
        error: Some("svn: E155036: working copy needs to be upgraded".into()),
        ..Repository::default()
    };
    let menu = app.repository_menu(copy.path(), &repo);
    assert_eq!(
        &menu[7..],
        &[
            item("upgrade", "Upgrade working copy"),
            item("revert-repo", "Revert all local changes…"),
            item("remove-repo", "Remove from list"),
        ]
    );
    app.shutdown();
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn set_changes_width(&mut self, params: &Value) -> bool {
        let Some(width) = params["width"].as_f64().filter(|&width| width > 0.0) else {
            return false;
        };
        let width = width as u32;
        std::mem::replace(&mut self.changes_width, width) != width
    }

    pub(super) fn sidebar_repositories(&self) -> impl Iterator<Item = (&PathBuf, &Repository)> {
        self.repositories
            .iter()
            .filter(|(root, _)| self.pick.as_ref().is_none_or(|selected| selected == *root))
    }

    fn pending_incoming(&self) -> usize {
        self.sidebar_repositories()
            .map(|(_, repo)| repo.incoming.len())
            .sum()
    }

    fn repository_is_quiet(&self, root: &Path, repo: &Repository) -> bool {
        repo.error.is_none()
            && repo.incoming.is_empty()
            && !repo
                .changes
                .keys()
                .any(|path| self.owner(path) == Some(root))
    }

    pub(super) fn roots(&self) -> Vec<PathBuf> {
        self.pick
            .iter()
            .cloned()
            .chain(
                self.repositories
                    .keys()
                    .filter(|_| self.pick.is_none())
                    .cloned(),
            )
            .collect()
    }

    pub(super) fn render(&mut self) {
        self.render_history();
        self.render_output();
        self.render_changes();
    }

    pub(super) fn render_output(&mut self) {
        if !self.open.contains("output")
            || self.output_revision == Some(self.runner.output_revision)
        {
            return;
        }
        self.output_revision = Some(self.runner.output_revision);
        let total = self.runner.records.len();
        let pages: Vec<_> = self
            .runner
            .records
            .iter()
            .rev()
            .flat_map(|record| {
                // Large merge previews use several bounded pages so Winc can keep
                // every line within its page text budget.
                let mut remaining = record.as_str();
                std::iter::from_fn(move || {
                    if remaining.is_empty() {
                        return None;
                    }
                    let end = remaining.floor_char_boundary(52_000);
                    let end = if end < remaining.len() {
                        remaining[..end]
                            .rfind('\n')
                            .filter(|&at| at > 2000)
                            .map_or(end, |at| at + 1)
                    } else {
                        end
                    };
                    let (chunk, rest) = remaining.split_at(end);
                    remaining = rest;
                    Some(chunk)
                })
            })
            .fold(Vec::<Vec<&str>>::new(), |mut pages, entry| {
                if pages.last().is_none_or(|page| {
                    page.len() >= 30
                        || page.iter().map(|line| line.len()).sum::<usize>() + entry.len() > 60_000
                }) {
                    pages.push(Vec::new());
                }
                pages.last_mut().unwrap().push(entry);
                pages
            });
        self.output_page = self.output_page.min(pages.len().saturating_sub(1));
        let count = if self.chinese {
            format!("{total} 条记录")
        } else {
            format!("{total} entries")
        };
        let mut tools = vec![
            icon_button(
                "clear-output",
                self.tr("Clear output", "清空输出"),
                "winc:clean",
                total == 0,
            ),
            icon_button(
                "history",
                self.tr("Open log", "打开日志"),
                "winc:history",
                self.repositories.is_empty(),
            ),
        ];
        if pages.len() > 1 {
            tools.extend([
                icon_button(
                    "output-newer",
                    self.tr("Newer output", "较新输出"),
                    "winc:upload",
                    self.output_page == 0,
                ),
                icon_button(
                    "output-older",
                    self.tr("Older output", "较早输出"),
                    "winc:download",
                    self.output_page + 1 >= pages.len(),
                ),
            ]);
        }
        tools.push(json!({"type":"text","text":count,"muted":true}));
        let mut nodes =
            vec![json!({"type":"box","direction":"row","center":true,"gap":4,"children":tools})];
        if let Some(page) = pages.get(self.output_page) {
            nodes.extend(page.iter().map(|line| {
                if line.len() > 2000 {
                    json!({"type":"text","mono":true,"text":line})
                } else {
                    json!({"type":"code","text":line})
                }
            }));
        } else {
            nodes.push(json!({"type":"text","muted":true,"text":self.tr(
                "SVN command output will appear here.", "执行 SVN 命令后，输出会显示在这里。"
            )}));
        }
        self.client.notify(
            "winc/render",
            json!({"page":"output","width":"full","nodes":nodes}),
        );
    }

    pub(super) fn render_changes(&mut self) {
        self.render_changes_with_folds(false);
    }

    fn render_changes_with_folds(&mut self, reset_given_folds: bool) {
        if !self.open.contains("changes") {
            return;
        }
        let names = short_repo_names(self.repositories.keys().map(PathBuf::as_path));
        let mut actions = BTreeMap::new();
        let mut rows = Vec::new();
        let mut quiet = Vec::new();
        for (root, repo) in self.sidebar_repositories() {
            let id = row_id("repo", root);
            actions.insert(id.clone(), Row::Repo(root.clone()));
            let mut groups = BTreeMap::<Group, Vec<directories::FileRow<'_>>>::new();
            let mut count = 0;
            let mut checked = true;
            for change in repo.changes.values() {
                if self.owner(&change.path) != Some(root.as_path()) {
                    continue;
                }
                let key = row_id("file", &change.path);
                actions.insert(key.clone(), Row::File(change.path.clone()));
                let group = Group::of(change);
                let open = item("open-file", self.tr("Open file", "打开文件"));
                let history = || item("file-history", self.tr("File history", "文件历史"));
                let revert = || item("revert", self.tr("Revert", "还原"));
                let menu = if change.item == "unversioned" {
                    vec![
                        open,
                        item("add", self.tr("Add to SVN", "加入版本控制")),
                        item("ignore", self.tr("Add to svn:ignore", "添加到 svn:ignore")),
                        item(
                            "delete-unversioned",
                            ui::localized_text(self.chinese, "deleteUnversionedMenu"),
                        ),
                    ]
                } else if change.conflict() {
                    vec![
                        open,
                        item("merge", self.tr("Open conflict", "打开冲突")),
                        item("resolve-local", self.tr("Use local", "采用本地")),
                        item("resolve-remote", self.tr("Use incoming", "采用远端")),
                        item("resolve-working", self.tr("Mark resolved", "标记已解决")),
                        history(),
                        revert(),
                    ]
                } else {
                    let mut menu = vec![item("diff", self.tr("Compare with BASE", "与 BASE 对比"))];
                    if !matches!(change.item.as_str(), "missing" | "deleted") {
                        menu.push(open);
                    }
                    menu.push(history());
                    if matches!(group, Group::Modified | Group::Changelist(_)) {
                        menu.push(item(
                            "changelist",
                            ui::localized_text(self.chinese, "moveToChangelist"),
                        ));
                        if change.changelist.is_some() {
                            menu.push(item(
                                "unchangelist",
                                self.tr("Remove from changelist", "移出变更列表"),
                            ));
                        }
                    }
                    menu.push(revert());
                    if change.item != "deleted" {
                        menu.push(item("delete", self.tr("Schedule deletion", "标记删除")));
                    }
                    menu
                };
                let mut row = json!({
                    "id":key,"text":name(&change.path),"mark":change.mark(),"file":name(&change.path),
                    "detail":change.path.parent().and_then(|path| path.strip_prefix(root).ok()),
                    "tooltip":change.path,"menu":menu
                });
                let chosen = self.selected.contains(&change.path);
                if change.selectable() || change.conflict() && chosen {
                    row["checked"] = chosen.into();
                    checked &= chosen;
                    count += 1;
                }
                groups.entry(group).or_default().push((&change.path, row));
            }
            let mut children: Vec<_> = groups
                .into_iter()
                .map(|(group, items)| {
                    let key = row_id("group", (root, &group));
                    let mut eligible = items
                        .iter()
                        .filter_map(|(_, item)| item["checked"].as_bool())
                        .peekable();
                    let has_eligible = eligible.peek().is_some();
                    let selected = has_eligible && eligible.all(|checked| checked);
                    let count = items.len();
                    let items = if self.preferences.directory_tree {
                        directories::items(root, &group, items, &mut actions, self.chinese)
                    } else {
                        items.into_iter().map(|(_, item)| item).collect()
                    };
                    let mut row = json!({"id":key,"text":group.title(self),"count":count,
                    "expanded":true,"items":items});
                    row["checked"] = selected.into();
                    if !has_eligible {
                        row["tooltip"] = self
                            .tr(
                                "No files in this group can be committed yet",
                                "此分组内暂无可提交文件",
                            )
                            .into();
                    }
                    let menu = group.menu(self);
                    if !menu.is_empty() {
                        row["menu"] = json!(menu);
                    }
                    actions.insert(key, Row::Group(root.clone(), group));
                    row
                })
                .collect();
            if !repo.incoming.is_empty() {
                let items: Vec<_> = repo.incoming.iter().map(|(path,kind)| {
                    let key = row_id("incoming", (root,path));
                    actions.insert(key.clone(), Row::Incoming(root.clone(),path.clone(),*kind));
                    (path.as_path(), json!({"id":key,"text":name(path),"file":name(path),"mark":kind.mark(),
                        "detail":path.parent().and_then(|parent|parent.strip_prefix(root).ok()),"tooltip":path}))
                }).collect();
                let count = items.len();
                let items = if self.preferences.directory_tree {
                    directories::items(root, &Group::Incoming, items, &mut actions, self.chinese)
                } else {
                    items.into_iter().map(|(_, item)| item).collect()
                };
                children.push(
                    json!({"id":row_id("incoming-group", root),"text":Group::Incoming.title(self),
                    "count":count,"expanded":true,"items":items}),
                );
            }
            let menu = self.repository_menu(root, repo);
            let error = repo.error.as_ref().map(|error| {
                if classify(error) == Failure::Authentication {
                    self.tr("Authentication required", "需要认证").to_owned()
                } else {
                    errors::display_error(error, self.chinese)
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                }
            });
            let detail = error
                .as_deref()
                .or_else(|| repo.external.then(|| self.tr("External", "外链")));
            let detail = repo
                .branch
                .label()
                .into_iter()
                .chain((!repo.incoming.is_empty()).then(|| format!("↓ {}", repo.incoming.len())))
                .chain(detail.filter(|text| !text.is_empty()).map(str::to_owned))
                .collect::<Vec<_>>()
                .join(" · ");
            let mut row = json!({
                "id":id,"text":names[root.as_path()],"detail":detail,"tooltip":error
                    .unwrap_or_else(||root.to_string_lossy().into_owned()),
                "icon":"winc:folder","expanded":true,"items":children,"menu":menu
            });
            if self.repository_is_quiet(root, repo) {
                quiet.push(row);
            } else {
                if !repo.changes.is_empty() {
                    row["count"] = repo.changes.len().into();
                }
                if count > 0 {
                    row["checked"] = checked.into();
                }
                rows.push(row);
            }
        }
        let no_repositories = self.repositories.is_empty();
        if !quiet.is_empty() {
            let expanded = self.quiet_expanded.unwrap_or(rows.is_empty());
            rows.push(json!({
                "id":QUIET_REPOSITORIES,
                "text":self.tr("Repositories without changes", "没有更改的仓库"),
                "count":quiet.len(),"expanded":expanded,"items":quiet
            }));
        }
        let mut content = Vec::new();
        if no_repositories {
            let text = self.tr("No SVN working copies", "没有 SVN 工作副本");
            content.push(json!({"type":"text","text":text,"muted":true}));
        }
        if !rows.is_empty() {
            let mut previous = std::mem::take(&mut self.changes_expanded);
            // Until the user chooses a fold, the visible repositories determine the default.
            if self.quiet_expanded.is_none() {
                previous.remove(QUIET_REPOSITORIES);
            }
            apply_folds(&mut rows, &previous, &mut self.changes_expanded);
            let tree = json!({"type":"tree","id":"changes-tree","searchable":true,"items":rows});
            if reset_given_folds {
                // Winc preserves its local fold when the supplied boolean is unchanged.
                // Omitting it keeps the current display but resets the remembered value.
                // The following full render flushes this update before setting the new folds.
                let mut neutral = tree.clone();
                // End speed search so it cannot reopen paths while applying the folds.
                neutral["searchable"] = false.into();
                omit_expanded(neutral["items"].as_array_mut().unwrap());
                self.client.notify(
                    "winc/update",
                    json!({"page":"changes","id":"changes-tree","node":neutral}),
                );
            }
            content.push(tree);
        } else {
            self.changes_expanded.clear();
        }
        self.actions = actions;
        let mut nodes = vec![self.toolbar()];
        nodes.extend(self.branch_bar());
        nodes.push(
            json!({"type":"box","id":"changes-scroll","gap":4,"grow":true,"children":content}),
        );
        if !no_repositories {
            nodes.push(self.commit_card());
        }
        self.client
            .notify("winc/render", json!({"page":"changes","nodes":nodes}));
    }

    fn repository_menu(&self, root: &Path, repo: &Repository) -> Vec<Value> {
        let mut menu = vec![
            item("update", self.tr("Update working copy", "更新工作副本")),
            item("check-incoming", self.tr("Check incoming", "检查远端更新")),
            item("branch-switch", Operation::Switch.title(self)),
            item("branch-copy", Operation::Copy.title(self)),
            item("branch-merge", Operation::Merge.title(self)),
            item("cleanup", self.tr("Cleanup", "清理")),
            item("edit-ignore", self.tr("Edit ignore rules", "编辑忽略规则")),
        ];
        if repo
            .error
            .as_deref()
            .is_some_and(|error| classify(error) == Failure::Upgrade)
            || root.join(".svn/entries").is_file() && !discovery::is_root(root)
        {
            menu.push(item(
                "upgrade",
                self.tr("Upgrade working copy", "升级工作副本"),
            ));
        }
        menu.extend([
            item(
                "revert-repo",
                self.tr("Revert all local changes…", "还原全部本地改动…"),
            ),
            item("remove-repo", self.tr("Remove from list", "从列表移除")),
        ]);
        menu
    }

    fn change_at(&self, path: &Path) -> Option<&Change> {
        self.repositories.get(self.owner(path)?)?.changes.get(path)
    }

    fn set_checked(&mut self, row: &Row, checked: bool) {
        let paths: Vec<_> = match row {
            Row::Incoming(..) => return,
            Row::File(path) => self
                .change_at(path)
                .filter(|change| change.selectable() || !checked && change.conflict())
                .map(|change| change.path.clone())
                .into_iter()
                .collect(),
            Row::Repo(root) | Row::Group(root, _) | Row::Directory { root, .. } => self
                .repositories
                .get(root)
                .into_iter()
                .flat_map(|repo| repo.changes.values())
                .filter(|change| {
                    (change.selectable() || !checked && change.conflict())
                        && self.owner(&change.path) == Some(root.as_path())
                })
                .filter(|change| match row {
                    Row::Group(_, group) => Group::of(change) == *group,
                    Row::Directory { group, path, .. } => {
                        group.directory_checkable()
                            && Group::of(change) == *group
                            && change
                                .path
                                .parent()
                                .is_some_and(|parent| parent.starts_with(path))
                    }
                    _ => true,
                })
                .map(|change| change.path.clone())
                .collect(),
        };
        let is_removal = |change: &Change| matches!(change.item.as_str(), "missing" | "deleted");
        let mut descendants = BTreeSet::new();
        for path in paths {
            let Some(root) = self.owner(&path) else {
                continue;
            };
            let changes = &self.repositories[root].changes;
            if checked {
                // SVN commits directory removals recursively. Check the affected
                // descendants in every group belonging to this working copy.
                if !descendants.contains(&path) && changes.get(&path).is_some_and(is_removal) {
                    descendants.extend(
                        changes
                            .range::<Path, _>((Excluded(path.as_path()), Unbounded))
                            .take_while(|(other, _)| other.starts_with(&path))
                            .filter(|(_, other)| {
                                is_removal(other)
                                    && other.selectable()
                                    && self.owner(&other.path) == Some(root)
                            })
                            .map(|(other, _)| other.clone()),
                    );
                }
                self.selected.insert(path);
            } else {
                self.selected.remove(&path);
                for ancestor in path
                    .ancestors()
                    .skip(1)
                    .take_while(|&ancestor| ancestor != root)
                {
                    if changes.get(ancestor).is_some_and(is_removal) {
                        self.selected.remove(ancestor);
                    }
                }
            }
        }
        self.selected.extend(descendants);
    }

    pub(super) fn change(&mut self, params: &Value) {
        if params["id"] == "repository" && params["property"] == "value" {
            self.pick = self.repository_at(&params["value"]);
        } else if params["id"] == "changes-tree" && params["property"] == "expanded" {
            let was_open = self.any_changes_expanded();
            if let Some((id, open)) = params["item"].as_str().zip(params["value"].as_bool())
                && let Some(expanded) = self.changes_expanded.get_mut(id)
            {
                *expanded = open;
                if id == QUIET_REPOSITORIES {
                    self.quiet_expanded = Some(open);
                }
            }
            if was_open != self.any_changes_expanded() {
                let toolbar = self.toolbar();
                self.client.notify(
                    "winc/update",
                    json!({"page":"changes","id":"changes-toolbar","node":toolbar}),
                );
            }
            return;
        } else if params["id"] == "changes-tree" && params["property"] == "checked" {
            let Some((row, checked)) = params["item"]
                .as_str()
                .and_then(|id| self.actions.get(id))
                .cloned()
                .zip(params["value"].as_bool())
            else {
                return;
            };
            self.set_checked(&row, checked);
        } else {
            return;
        }
        self.render_changes();
    }

    pub(super) fn manage(&mut self) -> Result<(), String> {
        let mut choices = vec![
            self.tr("Checkout", "检出"),
            self.tr("Add working copy…", "添加工作副本…"),
            self.tr("Manage an external…", "独立管理外链…"),
            self.tr("Restore removed working copies", "恢复已移除的工作副本"),
            self.tr("Cleanup visible repositories", "清理当前仓库"),
            self.tr("SVN log", "SVN 日志"),
            self.tr("SVN output", "SVN 输出"),
            self.tr("Remove a working copy from the list", "从列表移除工作副本"),
            self.tr("Check incoming", "检查远端更新"),
            self.tr("Edit ignore rules", "编辑忽略规则"),
            Operation::Switch.title(self),
            Operation::Copy.title(self),
            Operation::Merge.title(self),
            self.tr("Continue branch operation…", "继续分支操作…"),
        ];
        if !self.toolbar_shows_update() {
            choices.push(self.tr("Update", "更新"));
        }
        match self
            .client
            .pick(self.tr("SVN working copies", "SVN 工作副本"), choices)?
        {
            Some(0) => self.checkout(),
            Some(1) => self.add_repo(),
            Some(2) => {
                let external: Vec<_> = self
                    .externals
                    .iter()
                    .filter(|path| {
                        discovery::is_root(path) && !self.preferences.manual.contains(*path)
                    })
                    .cloned()
                    .collect();
                if external.is_empty() {
                    self.notice(
                        self.tr(
                            "There are no external working copies to add",
                            "没有可添加的外链工作副本",
                        ),
                        false,
                    );
                } else if let Some(index) = self.client.pick(
                    self.tr(
                        "Choose an external working copy",
                        "选择要独立管理的外链工作副本",
                    ),
                    external.iter().map(|path| path.to_string_lossy()),
                )? && let Some(path) = external.get(index)
                {
                    self.preferences.manual.insert(path.clone());
                    self.preferences.hidden.remove(path);
                    self.save_preferences()?;
                    self.refresh(true);
                }
                Ok(())
            }
            Some(3) => {
                self.preferences.hidden.clear();
                self.save_preferences()?;
                self.refresh(true);
                Ok(())
            }
            Some(4) => self.batch("cleanup", self.roots()),
            Some(5) => self.open_repository_history(),
            Some(6) => self.open_page("output"),
            Some(7) => {
                if let Some(root) =
                    self.pick_working_copy(self.tr("Remove working copy", "移除工作副本"))?
                {
                    self.remove_repo(&root)?;
                }
                Ok(())
            }
            Some(8) => self.check_incoming(self.roots()),
            Some(9) => {
                if let Some(root) =
                    self.pick_working_copy(self.tr("Edit ignore rules", "编辑忽略规则"))?
                {
                    self.edit_ignore(&root)?;
                }
                Ok(())
            }
            Some(index @ (10..=12)) => {
                let operation = [Operation::Switch, Operation::Copy, Operation::Merge][index - 10];
                if let Some(root) = self.pick_working_copy(operation.title(self))? {
                    self.branch_action(operation, root)?;
                }
                Ok(())
            }
            Some(13) => self.resume_branch(),
            Some(14) if !self.toolbar_shows_update() => self.batch("update", self.roots()),
            _ => Ok(()),
        }
    }

    fn toggle_path_layout(&mut self) -> Result<(), String> {
        self.preferences
            .toggle_directory_tree()
            .map_err(|error| error.to_string())?;
        if self.preferences.log_directory_tree.is_none() {
            self.render_history();
        }
        self.render_changes();
        Ok(())
    }

    fn any_changes_expanded(&self) -> bool {
        self.changes_expanded.values().any(|&open| open)
    }

    fn toggle_fold_all(&mut self) {
        if !self.changes_expanded.is_empty() {
            let open = !self.any_changes_expanded();
            if self.changes_expanded.contains_key(QUIET_REPOSITORIES) {
                self.quiet_expanded = Some(open);
            }
            self.changes_expanded
                .values_mut()
                .for_each(|fold| *fold = open);
            self.render_changes_with_folds(true);
        }
    }

    fn open_repository_picker(&mut self) -> Result<(), String> {
        let names = short_repo_names(self.repositories.keys().map(PathBuf::as_path));
        let options = std::iter::once(self.tr("All repositories", "全部仓库"))
            .chain(names.values().map(String::as_str));
        if let Some(index) = self
            .client
            .pick(self.tr("SVN working copies", "SVN 工作副本"), options)?
        {
            self.pick = self.repository_at(&json!(index));
            self.render_changes();
        }
        Ok(())
    }

    fn pick_working_copy(&mut self, title: &str) -> Result<Option<PathBuf>, String> {
        let roots = self.roots();
        match roots.as_slice() {
            [] => Ok(None),
            [root] => Ok(Some(root.clone())),
            _ => {
                let names = short_repo_names(roots.iter().map(PathBuf::as_path));
                Ok(self
                    .client
                    .pick(title, names.values())?
                    .and_then(|at| roots.get(at).cloned()))
            }
        }
    }

    fn add_repo(&mut self) -> Result<(), String> {
        let default = self
            .root
            .as_deref()
            .and_then(Path::to_str)
            .unwrap_or("")
            .to_owned();
        let Some(text) = self.client.input(
            self.tr("Add SVN working copy", "添加 SVN 工作副本"),
            self.tr("Working copy path", "工作副本路径"),
            self.tr(
                "Enter the absolute path to the working copy",
                "请输入工作副本的绝对路径",
            ),
            &default,
        )?
        else {
            return Ok(());
        };
        let path = PathBuf::from(text.trim());
        let root = path
            .ancestors()
            .find(|root| root.is_absolute() && discovery::is_candidate(root))
            .map(svn::normalize)
            .ok_or_else(|| {
                self.tr(
                    "No SVN working copy at this path",
                    "该路径下没有 SVN 工作副本",
                )
                .to_owned()
            })?;
        self.preferences.hidden.remove(&root);
        self.preferences.manual.insert(root);
        self.save_preferences()?;
        self.refresh(true);
        Ok(())
    }

    fn checkout(&mut self) -> Result<(), String> {
        let Some(url) = self.client.input(
            self.tr("Check out from SVN", "从 SVN 检出"),
            self.tr("Repository URL", "仓库地址"),
            self.tr(
                "e.g. https://svn.example.com/repo/trunk",
                "例如 https://svn.example.com/repo/trunk",
            ),
            "",
        )?
        else {
            return Ok(());
        };
        let url = url.trim();
        if !["https://", "http://", "svn://", "file://"]
            .iter()
            .any(|prefix| url.starts_with(prefix))
            || url.split_once("://").is_some_and(|(_, rest)| {
                rest.split('/')
                    .next()
                    .is_some_and(|authority| authority.contains('@'))
            })
        {
            return Err(self
                .tr(
                    "Enter an SVN URL without credentials",
                    "请输入不含用户名或密码的 SVN 仓库地址",
                )
                .into());
        }
        let default = self
            .root
            .as_deref()
            .and_then(Path::to_str)
            .unwrap_or("")
            .to_owned();
        let Some(destination) = self.client.input(
            self.tr("Choose checkout directory", "选择检出目录"),
            self.tr("Destination directory", "目标目录"),
            self.tr(
                "Enter an absolute path to a new or empty directory",
                "请输入新目录或空目录的绝对路径",
            ),
            &default,
        )?
        else {
            return Ok(());
        };
        let destination = PathBuf::from(destination.trim());
        if !destination.is_absolute()
            || discovery::is_candidate(&destination)
            || destination.exists()
                && !std::fs::read_dir(&destination)
                    .is_ok_and(|mut entries| entries.next().is_none())
        {
            return Err(self
                .tr("Choose a new or empty directory", "请选择新目录或空目录")
                .into());
        }
        let command = args(
            &["checkout"],
            [svn::peg(url), destination.to_string_lossy().into_owned()],
        );
        self.start_job(
            self.tr("Checking out", "正在检出"),
            move |worker| {
                let result = worker.run(None, &command);
                (result, destination, worker.cancelled())
            },
            |app, (result, destination, cancelled)| {
                if result.is_ok() || discovery::is_root(&destination) {
                    app.preferences.manual.insert(svn::normalize(&destination));
                    app.save_preferences()?;
                    app.refresh(true);
                }
                if cancelled {
                    Ok(())
                } else {
                    result.map(|_| ())
                }
            },
        )
    }

    fn remove_repo(&mut self, root: &Path) -> Result<(), String> {
        self.preferences.manual.remove(root);
        self.preferences.hidden.insert(root.to_path_buf());
        self.save_preferences()?;
        self.refresh(true);
        Ok(())
    }

    pub(super) fn open_file(&mut self, path: &Path) {
        self.client.notify("winc/openFile", json!({"path":path}));
    }

    fn click_file(&mut self, path: &Path) -> Result<(), String> {
        let Some(change) = self.change_at(path) else {
            return Ok(());
        };
        if change.conflict() {
            self.open_conflict(path)
        } else if change.item == "unversioned" {
            self.open_file(path);
            Ok(())
        } else {
            self.diff(path)
        }
    }

    fn folder_command(&mut self, action: &str, folder: &Path) -> Result<(), String> {
        let folder = svn::normalize(folder);
        let Some(root) = self.owner(&folder).map(Path::to_path_buf) else {
            return Err(self
                .tr(
                    "This folder is outside a managed SVN working copy",
                    "该目录不在已管理的 SVN 工作副本中",
                )
                .into());
        };
        if action == "folder-history" {
            return self.open_path_history(folder);
        }
        let command = action.strip_prefix("folder-").unwrap_or(action);
        if folder == root {
            return self.batch(command, vec![root]);
        }
        self.batch_on(command, vec![(root, folder)])
    }

    pub(super) fn action(&mut self, params: &Value) -> Result<(), String> {
        let action = params["action"]
            .as_str()
            .or_else(|| params["id"].as_str())
            .unwrap_or_default();
        let row = params["item"]
            .as_str()
            .and_then(|id| self.actions.get(id))
            .cloned();
        let history = history::Page::from_params(params).is_some();
        if history && !self.active_history_event(params) {
            return Ok(());
        }
        if history && action == "log-move-view" {
            return self.move_history_page();
        }
        if params["page"] == "changes" && action == "generate-message" {
            return self.toggle_generation();
        }
        if action == "cancel-job" {
            self.cancel_job();
            return Ok(());
        }
        if params["page"] == "changes" && action == "path-layout" {
            return self.toggle_path_layout();
        }
        if params["page"] == "changes" && action == "toggle-fold-all" {
            self.toggle_fold_all();
            return Ok(());
        }
        if self.job.is_some() {
            if action == "open-file"
                && let Some(Row::File(path)) = row
            {
                self.open_file(&path);
                return Ok(());
            }
            if history
                && ((params["id"] == "log-entries" && action == "log-entries")
                    || action == "log-clear-search"
                    || history::is_revision_diff_action(params, action))
            {
                return self.history_action(params, action);
            }
            return self.require_idle();
        }
        if history {
            return self.history_action(params, action);
        }
        let file = match &row {
            Some(Row::File(path)) => Some(path.clone()),
            _ => path(&params["context"]).map(|path| {
                if params["context"]["target"] == "folder" {
                    return path;
                }
                svn::normalize_parent(path)
            }),
        };
        match (action, row) {
            ("repository-picker", _) => self.open_repository_picker(),
            ("branch-switch", Some(Row::Repo(root))) => self.branch_action(Operation::Switch, root),
            ("branch-copy", Some(Row::Repo(root))) => self.branch_action(Operation::Copy, root),
            ("branch-merge", Some(Row::Repo(root))) => self.branch_action(Operation::Merge, root),
            ("branch-continue", _) => self.resume_branch(),
            ("branch-dismiss", _) => {
                self.pending_branch = None;
                self.render();
                Ok(())
            }
            ("output-newer" | "output-older", _) => {
                if action == "output-newer" {
                    self.output_page = self.output_page.saturating_sub(1);
                } else {
                    self.output_page += 1;
                }
                self.output_revision = None;
                self.render_output();
                Ok(())
            }
            ("history", _) => self.open_repository_history(),
            ("file-history", _) => file.map_or(Ok(()), |path| self.open_path_history(path)),
            ("folder-history", Some(Row::Directory { group, path, .. }))
                if group != Group::Unversioned =>
            {
                self.open_path_history(path)
            }
            ("folder-update" | "folder-cleanup" | "folder-history", _) => {
                file.map_or(Ok(()), |path| self.folder_command(action, &path))
            }
            ("clear-output", _) => {
                self.runner.clear_output();
                self.render_output();
                Ok(())
            }
            ("blame", _) => file.map_or(Ok(()), |path| self.blame_file(&path)),
            ("merge", _) => file.map_or(Ok(()), |path| self.open_conflict(&path)),
            ("resolve-local", Some(Row::File(path))) => self.resolve(&path, 1),
            ("resolve-remote", Some(Row::File(path))) => self.resolve(&path, 2),
            ("resolve-working", Some(Row::File(path))) => self.resolve(&path, 3),
            ("refresh", _) => {
                self.runner.version = None;
                self.refresh(true);
                Ok(())
            }
            ("manage", _) => self.manage(),
            ("checkout", _) => self.checkout(),
            ("add-repo", _) => self.add_repo(),
            ("check-incoming", Some(Row::Repo(root))) => self.check_incoming(vec![root]),
            ("incoming-check", _) if self.pending_incoming() > 0 => {
                self.batch("update", self.roots())
            }
            ("check-incoming" | "incoming-check", _) => self.check_incoming(self.roots()),
            ("changes-tree", Some(Row::Incoming(root, path, kind))) => {
                self.show_incoming_diff(root, path, kind)
            }
            ("update", Some(Row::Repo(root))) => self.batch("update", vec![root]),
            ("update", _) => self.batch("update", self.roots()),
            ("cleanup" | "upgrade", Some(Row::Repo(root))) => self.batch(action, vec![root]),
            ("remove-repo", Some(Row::Repo(root))) => self.remove_repo(&root),
            ("revert-repo", Some(Row::Repo(root))) => self.revert_all(root),
            ("edit-ignore", Some(Row::Repo(root))) => self.edit_ignore(&root),
            (
                "add-group" | "revert-group" | "changelist-group" | "rename-changelist"
                | "delete-changelist",
                Some(Row::Group(root, group)),
            ) => self.group_action(action, &root, &group, None),
            (
                "add-group" | "revert-group" | "changelist-group",
                Some(Row::Directory { root, group, path }),
            ) => self.group_action(action, &root, &group, Some(&path)),
            ("commit", _) => self.commit(),
            ("messages", _) => {
                let options = self.preferences.messages.iter().map(|message| {
                    let mut lines = message
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty());
                    let label = lines.next().unwrap_or(message);
                    let detail = lines.collect::<Vec<_>>().join(" · ");
                    (label, (!detail.is_empty()).then_some(detail))
                });
                if !self.preferences.messages.is_empty()
                    && let Some(index) = self
                        .client
                        .pick_detailed(self.tr("Recent commit messages", "历史提交说明"), options)?
                    && let Some(message) = self.preferences.messages.get(index)
                {
                    self.message.clone_from(message);
                    self.client.notify(
                        "winc/setInput",
                        json!({"page":"changes","id":"message","value":self.message}),
                    );
                }
                Ok(())
            }
            ("changes-tree", Some(Row::File(path))) => self.click_file(&path),
            ("open-file", Some(Row::File(path))) => {
                self.open_file(&path);
                Ok(())
            }
            ("diff", _) => file.map_or(Ok(()), |path| self.diff(&path)),
            ("revert", None) if params["context"]["target"] == "file" => {
                file.map_or(Ok(()), |path| self.file_action("revert", &path))
            }
            (action, Some(Row::File(path))) => self.file_action(action, &path),
            _ => Ok(()),
        }
    }

    pub(super) fn confirmed(
        &mut self,
        title: &str,
        detail: &str,
        confirm_label: &str,
        destructive: bool,
    ) -> Result<bool, String> {
        if self.show_confirm {
            return self.client.call("winc/showConfirm", json!({
                "title":title,"detail":detail,"confirm":confirm_label,"destructive":destructive
            })).map(|reply| reply["confirmed"] == true);
        }
        self.client
            .call(
                "winc/showPick",
                json!({
                    "title":title,"items":[
                        {"label":self.tr("Cancel", "取消")},
                        {"label":confirm_label,"detail":detail}
                    ]
                }),
            )
            .map(|reply| reply["index"].as_u64() == Some(1))
    }

    fn revert_all(&mut self, root: PathBuf) -> Result<(), String> {
        let text = |key| ui::localized_text(self.chinese, key);
        let detail = format!("{}\n\n{}", root.display(), text("confirmDiscardChanges"));
        if !self.confirmed(
            text("confirmRevertRepository"),
            &detail,
            text("confirmRevert"),
            true,
        )? {
            return Ok(());
        }
        let command = args(&["revert", "-R"], [svn::target(&root)]);
        self.run_group_command(self.tr("Reverting changes", "正在还原改动"), root, command)
    }

    fn group_action(
        &mut self,
        action: &str,
        root: &Path,
        group: &Group,
        directory: Option<&Path>,
    ) -> Result<(), String> {
        let Some(repo) = self.repositories.get(root) else {
            return Ok(());
        };
        let mut paths: Vec<_> = repo
            .changes
            .values()
            .filter(|change| {
                self.owner(&change.path) == Some(root)
                    && Group::of(change) == *group
                    && directory.is_none_or(|dir| change.path.starts_with(dir))
            })
            .map(|change| change.path.as_path())
            .collect();
        if matches!(
            action,
            "changelist-group" | "rename-changelist" | "delete-changelist"
        ) {
            let source = match group {
                Group::Modified => None,
                Group::Changelist(name) => Some(name.as_str()),
                _ => return Ok(()),
            };
            let paths = paths.into_iter().map(Path::to_path_buf).collect();
            return self.changelist_action(action, root, source, paths);
        }
        if paths.is_empty() {
            return Ok(());
        }
        let (label, command) = if action == "add-group" && *group == Group::Unversioned {
            (
                self.tr("Adding files", "正在加入版本控制"),
                args(&["add", "--parents"], paths.into_iter().map(svn::target)),
            )
        } else if action == "revert-group"
            && matches!(group, Group::Modified | Group::Changelist(_))
        {
            let text = |key| ui::localized_text(self.chinese, key);
            let detail = format!(
                "{}\n{} ({})\n\n{}",
                directory.unwrap_or(root).display(),
                group.title(self),
                paths.len(),
                text("confirmDiscardChanges"),
            );
            let options = if directory.is_some() {
                // Clear scheduled child additions before reverting their parent.
                // Explicit targets protect changes in other groups under that parent.
                paths.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
                &["revert", "--depth", "empty"][..]
            } else {
                &["revert"][..]
            };
            let command = args(options, paths.into_iter().map(svn::target));
            if !self.confirmed(
                text(if directory.is_some() {
                    "confirmRevertFolder"
                } else {
                    "confirmRevertGroup"
                }),
                &detail,
                text("confirmRevert"),
                true,
            )? {
                return Ok(());
            }
            (self.tr("Reverting changes", "正在还原改动"), command)
        } else {
            return Ok(());
        };
        self.run_group_command(label, root.to_path_buf(), command)
    }

    fn run_group_command(
        &mut self,
        label: &str,
        root: PathBuf,
        command: Vec<String>,
    ) -> Result<(), String> {
        let reverting = command.first().is_some_and(|action| action == "revert");
        self.start_job(
            label,
            move |worker| {
                let result = worker.run(Some(&root), &command).map(|_| ());
                (!worker.cancelled()).then_some(result)
            },
            move |app, result| {
                app.refresh(false);
                match result {
                    Some(result) if reverting => app.report_revert(result),
                    Some(result) => result,
                    None => Ok(()),
                }
            },
        )
    }

    fn report_revert(&mut self, result: Result<(), String>) -> Result<(), String> {
        if let Err(error) = result {
            let message = self.svn_operation_failure("svnRevertFailed", &error);
            self.runner.record(format!("{message}\n{error}"));
            return Err(message);
        }
        self.notice(self.tr("Changes reverted", "已还原改动"), false);
        Ok(())
    }

    fn batch(&mut self, command: &str, roots: Vec<PathBuf>) -> Result<(), String> {
        self.batch_on(
            command,
            roots.into_iter().map(|root| (root.clone(), root)).collect(),
        )
    }

    fn batch_on(&mut self, command: &str, targets: Vec<(PathBuf, PathBuf)>) -> Result<(), String> {
        if targets.is_empty() {
            return Ok(());
        }
        let updating = command == "update";
        let total = targets.len();
        let commands: Vec<_> = targets
            .into_iter()
            .map(|(root, path)| {
                let mut options = vec![command];
                if updating
                    && self.repositories.iter().any(|(other, repo)| {
                        repo.external && other != &root && other.starts_with(&path)
                    })
                {
                    options.push("--ignore-externals");
                }
                let command = args(&options, [svn::target(&path)]);
                (root, path, command)
            })
            .collect();
        let (activity, completed, single, failed) = match command {
            "update" => (
                self.tr("Updating", "正在更新"),
                self.tr("Updated", "已更新"),
                self.tr("Updated the working copy", "已更新工作副本"),
                self.tr("Couldn't update from SVN", "未能更新"),
            ),
            "cleanup" => (
                self.tr("Cleaning up", "正在清理"),
                self.tr("Cleaned up", "已清理"),
                self.tr("Cleaned up the working copy", "已清理工作副本"),
                self.tr("Couldn't clean up the working copy", "未能清理工作副本"),
            ),
            _ => (
                self.tr("Upgrading", "正在升级工作副本"),
                self.tr("Upgraded", "已升级"),
                self.tr("Upgraded the working copy", "已升级工作副本"),
                self.tr("Couldn't upgrade the working copy", "未能升级工作副本"),
            ),
        };
        self.start_job(
            activity,
            move |worker| {
                let (mut successes, mut failures) = (Vec::new(), Vec::new());
                for (root, path, command) in commands {
                    if worker.cancelled() {
                        break;
                    }
                    match worker.run(Some(&root), &command) {
                        Ok(_) => successes.push((root, path)),
                        Err(error) if !worker.cancelled() => failures.push((path, error)),
                        Err(_) => break,
                    }
                }
                (successes, failures, worker.cancelled())
            },
            move |app, (successes, failures, cancelled)| {
                if updating {
                    app.incoming_diff = None;
                    for (root, path) in &successes {
                        if let Some(repo) = app.repositories.get_mut(root) {
                            repo.incoming.retain(|file, _| !file.starts_with(path));
                        }
                    }
                }
                app.refresh(true);
                let succeeded = successes.len();
                let summary = match (succeeded, total) {
                    (0, _) => failed.to_owned(),
                    (1, 1) => single.to_owned(),
                    _ => {
                        let count = if succeeded == total {
                            succeeded.to_string()
                        } else {
                            format!("{succeeded}/{total}")
                        };
                        format!(
                            "{completed} {count} {}",
                            app.tr("working copies", "个工作副本")
                        )
                    }
                };
                app.batch_summary(summary, succeeded, failures, cancelled)
            },
        )
    }

    pub(super) fn batch_summary(
        &mut self,
        summary: String,
        succeeded: usize,
        failures: Vec<(PathBuf, String)>,
        cancelled: bool,
    ) -> Result<(), String> {
        if failures.is_empty() {
            if !cancelled || succeeded > 0 {
                self.notice(&summary, false);
            }
            return Ok(());
        }
        let details: Vec<_> = failures
            .iter()
            .map(|(path, error)| format!("{}: {}", path.display(), error.trim()))
            .collect();
        self.runner
            .record(format!("{summary}\n{}", details.join("\n")));
        self.render_output();
        let names = short_repo_names(failures.iter().map(|(path, _)| path.as_path()));
        let list = failures
            .iter()
            .map(|(path, _)| names[path.as_path()].as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let list: String = if list.chars().count() > 360 {
            format!("{}…", list.chars().take(359).collect::<String>())
        } else {
            list
        };
        let prefix = if succeeded > 0 {
            self.tr(". Failed: ", "。未完成：")
        } else {
            self.tr(": ", "：")
        };
        let details = failures.iter().map(|(_, error)| error.as_str());
        if let Some(reason) = errors::common_svn_error_summary(details, self.chinese) {
            let (open, close) = if self.chinese {
                ("（", "）")
            } else {
                (" (", ")")
            };
            return Err(format!("{summary}{prefix}{list}{open}{reason}{close}"));
        }
        let separator = self.tr(". ", "。");
        let fallback = ui::localized_text(self.chinese, "svnSeeOutput");
        Err(format!("{summary}{prefix}{list}{separator}{fallback}"))
    }

    fn file_action(&mut self, action: &str, path: &Path) -> Result<(), String> {
        let Some(root) = self.owner(path).map(Path::to_path_buf) else {
            return Ok(());
        };
        if matches!(action, "changelist" | "unchangelist") {
            let source = match self.change_at(path).map(Group::of) {
                Some(Group::Modified) => None,
                Some(Group::Changelist(name)) => Some(name),
                _ => return Ok(()),
            };
            return self.changelist_action(
                action,
                &root,
                source.as_deref(),
                vec![path.to_path_buf()],
            );
        }
        let target = svn::target(path);
        let operands = [target];
        let command = match action {
            "add" => args(&["add", "--parents"], operands),
            "delete-unversioned" => return self.delete_unversioned(&root, path),
            "delete"
                if self
                    .change_at(path)
                    .is_some_and(|change| change.item == "deleted") =>
            {
                return Ok(());
            }
            "delete" | "revert" => {
                if path == root {
                    return Err(self
                        .tr("Choose a file or subdirectory", "请选择文件或子目录")
                        .into());
                }
                let text = |key| ui::localized_text(self.chinese, key);
                let (title, action_label, impact) = if action == "delete" {
                    (
                        text("confirmDeleteItem"),
                        text("confirmDelete"),
                        text("confirmDeleteImpact"),
                    )
                } else {
                    (
                        text("confirmRevertItem"),
                        text("confirmRevert"),
                        text("confirmDiscardChanges"),
                    )
                };
                let detail = format!("{}\n\n{impact}", path.display());
                if !self.confirmed(title, &detail, action_label, true)? {
                    return Ok(());
                }
                args(&[action], operands)
            }
            "ignore" => return self.ignore_path(&root, path),
            _ => return Ok(()),
        };
        let result = self.run(Some(&root), &command).map(|_| ());
        self.refresh(false);
        if action == "revert" {
            self.report_revert(result)
        } else {
            result
        }
    }

    fn delete_unversioned(&mut self, root: &Path, path: &Path) -> Result<(), String> {
        if !self.repositories[root]
            .changes
            .get(path)
            .is_some_and(|change| change.item == "unversioned" && !change.conflict())
        {
            return Ok(());
        }
        self.require_idle()?;
        let known: BTreeSet<_> = self
            .repositories
            .keys()
            .chain(&self.externals)
            .cloned()
            .collect();
        let Some((target, kind)) = Self::unversioned_deletion_target(root, path, &known)? else {
            self.refresh(false);
            return Ok(());
        };
        let text = |key| ui::localized_text(self.chinese, key);
        let impact = if kind.is_dir() {
            text("confirmDeleteUnversionedFolderImpact")
        } else {
            text("confirmDeleteUnversionedItemImpact")
        };
        let detail = format!("{}\n\n{impact}", path.display());
        if !self.confirmed(
            text("confirmDeleteUnversionedItem"),
            &detail,
            text("confirmDelete"),
            true,
        )? {
            return Ok(());
        }

        let root = root.to_path_buf();
        let path = path.to_path_buf();
        let selected = path.clone();
        self.start_job(
            self.tr("Deleting unversioned item", "正在删除未受控项"),
            move |worker| {
                // SVN follows a directory symlink passed as a target. Query its parent.
                let command = args(
                    &[
                        "status",
                        "--xml",
                        "--depth",
                        "immediates",
                        "--ignore-externals",
                    ],
                    [svn::target(target.parent().unwrap_or(&root))],
                );
                let output = worker.run(Some(&root), &command);
                if worker.cancelled() {
                    return Ok(false);
                }
                let still_unversioned = xml::status(output?.text()?)?.into_iter().any(|change| {
                    change.item == "unversioned"
                        && !change.conflict()
                        && root.join(change.path) == target
                });
                if !still_unversioned {
                    return Ok(false);
                }
                let Some((current_target, current_kind)) =
                    Self::unversioned_deletion_target(&root, &path, &known)?
                else {
                    return Ok(false);
                };
                if current_target != target || current_kind != kind || worker.cancelled() {
                    return Ok(false);
                }
                match remove_unversioned_target(&target, kind) {
                    Err(error) if error.kind() != ErrorKind::NotFound => Err(error.to_string()),
                    _ => Ok(true),
                }
            },
            move |app, result| {
                if matches!(result, Ok(true)) {
                    app.selected.remove(&selected);
                }
                app.refresh(false);
                result.map(|_| ())
            },
        )
    }

    fn unversioned_deletion_target(
        root: &Path,
        path: &Path,
        known: &BTreeSet<PathBuf>,
    ) -> Result<Option<(PathBuf, fs::FileType)>, String> {
        let kind = match path.symlink_metadata() {
            Ok(metadata) => metadata.file_type(),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let target = if kind.is_symlink() {
            svn::normalize_parent(path.to_path_buf())
        } else {
            svn::normalize(path)
        };
        if target == root
            || !target.starts_with(root)
            || target
                .ancestors()
                .take_while(|ancestor| *ancestor != root)
                .any(|ancestor| known.contains(ancestor))
            || kind.is_dir()
                && (discovery::is_candidate(&target)
                    || known.iter().any(|path| path.starts_with(&target)))
        {
            return Ok(None);
        }
        Ok(Some((target, kind)))
    }

    fn diff(&mut self, path: &Path) -> Result<(), String> {
        let Some(root) = self.owner(path).map(Path::to_path_buf) else {
            return Ok(());
        };
        let change = self.repositories[&root].changes.get(path);
        let added = change.is_some_and(|change| change.item == "added" && !change.copied);
        let text = if added {
            String::new()
        } else {
            self.run(
                Some(&root),
                &args(&["cat", "-r", "BASE"], [svn::target(path)]),
            )?
            .text()?
            .to_owned()
        };
        let file_name = name(path);
        let working_copy = self.tr("Working copy", "工作副本");
        let (left, right) = if path.is_file() {
            (
                json!({"text":text,"title":"BASE"}),
                json!({"path":path,"title":working_copy}),
            )
        } else {
            (
                json!({"text":text,"title":diff_side_title("BASE", &file_name)}),
                json!({"text":"","title":diff_side_title(working_copy, &file_name)}),
            )
        };
        self.client.call(
            "winc/showDiff",
            json!({"title":file_name,"left":left,"right":right}),
        )?;
        Ok(())
    }
}
