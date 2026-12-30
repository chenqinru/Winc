use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

const PATCH_PAGE_BYTES: usize = 60_000;

#[derive(Clone)]
pub(super) struct Revision {
    root: PathBuf,
    info: xml::Info,
    number: u64,
}

impl From<&Entry> for Revision {
    fn from(entry: &Entry) -> Self {
        Self {
            root: entry.root.clone(),
            info: entry.info.clone(),
            number: entry.commit.revision,
        }
    }
}

impl Revision {
    fn compare_with(&self, entry: &Entry) -> bool {
        self.info.uuid == entry.info.uuid && self.number != entry.commit.revision
    }
}

struct Snapshot {
    uuid: String,
    url: String,
    number: u64,
}

impl Snapshot {
    fn file(&self, path: &str) -> RevisionFile {
        let url = if path.is_empty() {
            self.url.clone()
        } else {
            svn::url_path(&self.url, &format!("/{path}"))
        };
        RevisionFile {
            uuid: self.uuid.clone(),
            url,
            revision: self.number,
        }
    }
}

pub(super) struct Comparison {
    index: usize,
    root: PathBuf,
    base: Snapshot,
    target: Snapshot,
    changes: Vec<xml::LogChange>,
}

pub(super) enum Extra {
    Compare(Comparison),
    Patch {
        index: usize,
        text: String,
        page: usize,
    },
}

impl Extra {
    pub(super) fn index(&self) -> usize {
        match self {
            Self::Compare(compared) => compared.index,
            Self::Patch { index, .. } => *index,
        }
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn revision_menu(&self, entry: &Entry) -> Vec<Value> {
        let mut menu =
            vec![json!({"id":"log-base","title":self.tr("Set as comparison base","设为对比基准")})];
        if let Some(base) = &self.history.base
            && base.compare_with(entry)
        {
            let title = format!(
                "{} r{}",
                self.tr("Compare with base", "与基准对比"),
                base.number
            );
            menu.push(json!({"id":"log-compare","title":title}));
        }
        menu.push(json!({"id":"log-patch","title":self.tr("View commit patch","查看提交补丁")}));
        menu.push(json!({"id":"log-reverse-merge","title":ui::localized_text(self.chinese, "reverseMergeRevision")}));
        menu
    }

    pub(super) fn revision_action(&mut self, item: &str, action: &str) -> Result<(), String> {
        let Some(index) = item
            .strip_prefix("rev:")
            .and_then(|suffix| suffix.parse::<usize>().ok())
            .filter(|at| *at < self.history.entries.len())
        else {
            return Ok(());
        };
        let entry = &self.history.entries[index];
        match action {
            "log-base" => {
                self.history.base = Some(Revision::from(entry));
                self.render_history();
                Ok(())
            }
            "log-patch" => self.open_revision_patch(index),
            "log-reverse-merge" => self.reverse_merge_revision(index),
            "log-compare" => {
                let Some(base) = self
                    .history
                    .base
                    .clone()
                    .filter(|base| base.compare_with(entry))
                else {
                    return Ok(());
                };
                let target = Revision::from(entry);
                self.start_job(
                    self.tr("Comparing revisions", "正在比较修订"),
                    move |worker| {
                        let result = compare(worker, index, base, target);
                        (result, worker.cancelled())
                    },
                    move |app, (result, cancelled)| {
                        if !cancelled {
                            app.history.extra = Some(Extra::Compare(result?));
                            app.history.select_only(index);
                        }
                        Ok(())
                    },
                )
            }
            _ => Ok(()),
        }
    }

    fn reverse_merge_revision(&mut self, index: usize) -> Result<(), String> {
        let text = |key| ui::localized_text(self.chinese, key);
        let entry = &self.history.entries[index];
        let revision = entry.commit.revision;
        if revision == 0 {
            return Err(text("reverseMergeInvalidRevision").into());
        }
        let (info, target) = if entry.info.file {
            if !entry.scope.is_file() {
                return Err(self.missing_working_history_file().into());
            }
            (&entry.info, entry.scope.clone())
        } else {
            (
                self.history_worktree_info(entry).unwrap_or(&entry.info),
                entry.root.clone(),
            )
        };
        let root = entry.root.clone();
        let source = format!("{}@HEAD", info.url);
        let summary = entry.commit.message.lines().next().unwrap_or_default();
        let detail = format!(
            "{}\nr{revision} · {summary}\n\n{}",
            target.display(),
            text("confirmReverseMergeImpact")
        );
        if !self.confirmed(
            text("confirmReverseMergeRevision"),
            &detail,
            text("confirmReverseMerge"),
            true,
        )? {
            return Ok(());
        }

        let command = args(
            &[
                "merge",
                "--accept",
                "postpone",
                "-c",
                &format!("-{revision}"),
            ],
            [source, svn::target(&target)],
        );
        let working_copy = root.clone();
        self.start_job(
            ui::localized_text(self.chinese, "reverseMergingRevision"),
            move |worker| {
                let result = worker.run(Some(&working_copy), &command);
                (result, worker.cancelled())
            },
            move |app, (result, cancelled)| {
                app.refresh(true);
                if cancelled {
                    return Ok(());
                }
                result?;
                let conflicted = app.repositories.get(&root).is_some_and(|repo| {
                    repo.changes.values().any(|change| {
                        change.conflict()
                            && change.path.starts_with(&target)
                            && app.owner(&change.path) == Some(root.as_path())
                    })
                });
                let key = if conflicted {
                    "reverseMergeConflicts"
                } else {
                    "reverseMergeDone"
                };
                app.notice(ui::localized_text(app.chinese, key), false);
                Ok(())
            },
        )
    }

    pub(super) fn open_revision_patch(&mut self, index: usize) -> Result<(), String> {
        let Some(entry) = self.history.entries.get(index) else {
            return Ok(());
        };
        let target = Revision::from(entry);
        self.start_job(
            self.tr("Loading patch", "正在加载补丁"),
            move |worker| {
                let rev = target.number.to_string();
                let repository = format!("{}@{}", target.info.repository, target.number);
                let command = args(&["diff", "--internal-diff", "-c", &rev], [repository]);
                let result = worker
                    .run(Some(&target.root), &command)
                    .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
                (result, worker.cancelled())
            },
            move |app, (result, cancelled)| {
                if !cancelled {
                    app.history.extra = Some(Extra::Patch {
                        index,
                        text: result?,
                        page: 0,
                    });
                    app.history.select_only(index);
                }
                Ok(())
            },
        )
    }

    pub(super) fn revision_extra_nodes(&self, extra: &Extra) -> Vec<Value> {
        let close = || {
            icon_button(
                "log-back-detail",
                self.tr("Back to commit", "返回提交详情"),
                "winc:history",
                false,
            )
        };
        match extra {
            Extra::Compare(compare) => {
                let mut nodes = vec![
                    json!({"type":"heading","text":format!("r{} ↔ r{}",compare.base.number,compare.target.number)}),
                    close(),
                    json!({"type":"separator"}),
                ];
                if compare.changes.is_empty() {
                    nodes.push(json!({"type":"text","muted":true,"text":self.tr("No differences","没有差异")}));
                } else {
                    let url = &compare.base.url;
                    let scope_name = svn::decode_url(url.rsplit('/').next().unwrap_or(url));
                    let items = compare.changes.iter().enumerate().map(|(at, file)| {
                        // Diff summaries already store paths relative to the two snapshots.
                        let path = if !file.path.is_empty() { &file.path } else if file.file() { scope_name.as_str() } else { "." };
                        let mut row = change_row(format!("comparison:{at}"), file, path);
                        if file.file() {
                            row.node["menu"] = json!([{"id":"log-compared-diff","title":self.tr("Open file diff","打开文件对比")}]);
                        }
                        row
                    }).collect::<Vec<_>>();
                    nodes.push(self.history_paths_button());
                    let items = file_rows(items, self.preferences.log_tree(), None);
                    nodes.push(json!({"type":"tree","id":"log-comparison","searchable":true,"items":items}));
                }
                nodes
            }
            Extra::Patch { index, text, page } => {
                let revision = self.history.entries[*index].commit.revision;
                let mut nodes = vec![
                    json!({"type":"heading","text":format!("{} · r{revision}",self.tr("Patch","提交补丁"))}),
                    close(),
                    json!({"type":"separator"}),
                ];
                if text.is_empty() {
                    nodes.push(json!({"type":"text","muted":true,"text":self.tr("This revision has no patch","此修订没有补丁内容")}));
                } else {
                    let count = text.len().div_ceil(PATCH_PAGE_BYTES);
                    if count > 1 {
                        nodes.push(json!({"type":"box","direction":"row","center":true,"gap":4,"children":[
                            icon_button("log-patch-previous", self.tr("Previous patch page", "上一页补丁"), "winc:upload", *page == 0),
                            {"type":"text","text":format!("{} / {count}", page + 1),"muted":true},
                            icon_button("log-patch-next", self.tr("Next patch page", "下一页补丁"), "winc:download", page + 1 >= count)
                        ]}));
                    }
                    let start = text.floor_char_boundary(page * PATCH_PAGE_BYTES);
                    let end = text.floor_char_boundary((page + 1) * PATCH_PAGE_BYTES);
                    let mut remaining = &text[start..end];
                    while !remaining.is_empty() {
                        let max = remaining.floor_char_boundary(1900);
                        let split = if max < remaining.len() {
                            remaining[..max]
                                .rfind('\n')
                                .filter(|&at| at > 0)
                                .map_or(max, |at| at + 1)
                        } else {
                            max
                        };
                        let (section, rest) = remaining.split_at(split);
                        nodes.push(json!({"type":"code","language":"diff","text":section}));
                        remaining = rest;
                    }
                }
                nodes
            }
        }
    }

    pub(super) fn turn_patch_page(&mut self, forward: bool) {
        if let Some(Extra::Patch { page, text, .. }) = &mut self.history.extra {
            *page = if forward {
                (*page + 1).min(text.len().div_ceil(PATCH_PAGE_BYTES).saturating_sub(1))
            } else {
                page.saturating_sub(1)
            };
            self.render_history();
        }
    }

    pub(super) fn compare_file(&mut self, item: &str) -> Result<(), String> {
        let Some(at) = item
            .strip_prefix("comparison:")
            .and_then(|suffix| suffix.parse::<usize>().ok())
        else {
            return Ok(());
        };
        let Some(Extra::Compare(compared)) = &self.history.extra else {
            return Ok(());
        };
        let Some(change) = compared.changes.get(at).filter(|file| file.file()) else {
            return Ok(());
        };
        let (base, target) = (&compared.base, &compared.target);
        let files = [
            (change.action != 'A').then(|| base.file(&change.path)),
            (change.action != 'D').then(|| target.file(&change.path)),
        ];
        let file = if change.path.is_empty() {
            svn::decode_url(base.url.rsplit('/').next().unwrap_or(&base.url))
        } else {
            change.path.clone()
        };
        let (old, new) = (base.number, target.number);
        let root = compared.root.clone();
        self.schedule_revision_diff(item, root, files, false, move |left, right| {
            revision_diff_params(&file, old, new, left, right)
        })
    }
}

fn historical_url<W>(
    worker: &mut jobs::Worker<W>,
    revision: &Revision,
) -> Result<Snapshot, String> {
    let number = revision.number.to_string();
    let peg = if revision.info.file {
        revision.info.revision.to_string()
    } else {
        "HEAD".into()
    };
    let target = format!("{}@{peg}", revision.info.url);
    let spec = args(&["info", "--xml", "-r", &number], [target]);
    let output = worker.run(Some(&revision.root), &spec)?;
    let at = xml::info(output.text()?)?;
    Ok(Snapshot {
        uuid: at.uuid,
        url: at.url,
        number: revision.number,
    })
}

fn compare<W>(
    worker: &mut jobs::Worker<W>,
    index: usize,
    base: Revision,
    target: Revision,
) -> Result<Comparison, String> {
    let old = historical_url(worker, &base)?;
    let new = historical_url(worker, &target)?;
    let old_at = format!("{}@{}", old.url, old.number);
    let new_at = format!("{}@{}", new.url, new.number);
    let command = args(
        &[
            "diff",
            "--summarize",
            "--xml",
            "--old",
            &old_at,
            "--new",
            &new_at,
        ],
        [],
    );
    let out = worker.run(Some(&target.root), &command)?;
    let changes = xml::diff_summary(out.text()?)?
        .into_iter()
        .filter_map(|mut change| {
            let relative = svn::relative_url(&old.url, &change.path)
                .or_else(|| svn::relative_url(&new.url, &change.path))?;
            change.path = svn::decode_url(relative);
            Some(change)
        })
        .collect();
    Ok(Comparison {
        index,
        root: target.root,
        base: old,
        target: new,
        changes,
    })
}

pub(super) fn working_copy_prefix(info: &xml::Info) -> Option<String> {
    svn::relative_url(&info.repository, &info.url)
        .map(|path| svn::decode_url(path.trim_end_matches('/')))
}

pub(super) fn display_path<'a>(path: &'a str, worktree: Option<&str>) -> &'a str {
    let Some(worktree) = worktree else {
        return path;
    };
    let relative = path.strip_prefix('/').unwrap_or(path);
    let relative = if worktree.is_empty() {
        relative
    } else if relative == worktree {
        ""
    } else {
        let Some(relative) = relative
            .strip_prefix(worktree)
            .and_then(|tail| tail.strip_prefix('/'))
        else {
            return path;
        };
        relative
    };
    if relative.is_empty() { "." } else { relative }
}

pub(super) struct ChangeRow<'a> {
    path: &'a str,
    file: bool,
    fold_action: Option<char>,
    pub node: Value,
}

impl ChangeRow<'_> {
    pub(super) fn with_mark(mut self, action: char) -> Self {
        let mark = revision_mark(action);
        self.node["mark"] = mark.into();
        self.fold_action = self
            .fold_action
            .filter(|original| revision_mark(*original) == mark);
        self
    }
}

pub(super) fn change_row<'a>(id: String, change: &xml::LogChange, path: &'a str) -> ChangeRow<'a> {
    let (detail, text) = match path.rsplit_once('/') {
        Some(("", "")) => ("", "/"),
        Some(("", text)) => ("/", text),
        Some(parts) => parts,
        None => ("", path),
    };
    let tooltip = if change.path.is_empty() {
        path
    } else {
        &change.path
    };
    let mut row = json!({"id":id,"text":text,"detail":detail,"tooltip":tooltip,"mark":revision_mark(change.action)});
    let file = change.file();
    if file {
        row["file"] = text.into();
    } else {
        row["icon"] = "winc:folder".into();
    }
    ChangeRow {
        path,
        file,
        // Preserve property edits and copies as separate rows, even when their display marks agree.
        fold_action: (!file
            && matches!(change.action, 'A' | 'D' | 'R')
            && !change.props_modified
            && change.copy.is_none())
        .then_some(change.action),
        node: row,
    }
}

#[derive(Default)]
struct Directory {
    row: Option<Value>,
    fold_action: Option<char>,
    files: Vec<Value>,
    folders: BTreeMap<String, Directory>,
}

pub(super) fn file_rows(
    rows: Vec<ChangeRow<'_>>,
    tree_paths: bool,
    worktree: Option<&str>,
) -> Vec<Value> {
    if !tree_paths {
        return rows.into_iter().map(|row| row.node).collect();
    }
    let mut root = Directory::default();
    for ChangeRow {
        path,
        file,
        fold_action,
        node,
    } in rows
    {
        // Leave the first slash in absolute paths. This keeps /src separate from a WC-relative src.
        let path_start = usize::from(path.starts_with('/'));
        let parts: Vec<_> = path[path_start..]
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let depth = parts.len().saturating_sub(usize::from(file));
        let mut folder = &mut root;
        for (index, part) in parts[..depth].iter().enumerate() {
            let key = if index == 0 && path_start != 0 {
                format!("/{part}")
            } else {
                (*part).to_owned()
            };
            folder = folder.folders.entry(key).or_default();
        }
        if file || depth == 0 {
            folder.files.push(node);
        } else {
            folder.row = Some(node);
            folder.fold_action = fold_action;
        }
    }
    fold_tree(root, "", worktree, 0)
}

fn fold_tree(folder: Directory, parent: &str, worktree: Option<&str>, depth: usize) -> Vec<Value> {
    if depth == 31 {
        // Winc allows 32 levels. Retain the complete flat rows below that limit.
        let mut rows = Vec::new();
        let mut folders = vec![folder];
        while let Some(folder) = folders.pop() {
            rows.extend(folder.row);
            rows.extend(folder.files);
            folders.extend(folder.folders.into_values().rev());
        }
        return rows;
    }
    let mut rows: Vec<_> = folder
        .folders
        .into_iter()
        .map(|(name, mut child)| {
            let mut chain = name;
            while child.files.is_empty() && child.folders.len() == 1 {
                let (_, next) = child.folders.first_key_value().unwrap();
                if child.row.is_some()
                    && (child.fold_action.is_none() || child.fold_action != next.fold_action)
                {
                    break;
                }
                let (name, next) = child.folders.pop_first().unwrap();
                chain.push('/');
                chain.push_str(&name);
                child = next;
            }
            let path = if parent.is_empty() {
                chain.clone()
            } else {
                format!("{parent}/{chain}")
            };
            let mut row = child.row.take().unwrap_or_else(|| {
                let tooltip = match worktree {
                    Some("") if !path.starts_with('/') => format!("/{path}"),
                    Some(prefix) if !path.starts_with('/') => format!("/{prefix}/{path}"),
                    _ => path.clone(),
                };
                let mut hash = DefaultHasher::new();
                tooltip.hash(&mut hash);
                let id = format!("directory:{:016x}", hash.finish());
                json!({"id":id,"icon":"winc:folder","tooltip":tooltip})
            });
            row["text"] = chain.into();
            row["detail"] = "".into();
            row["expanded"] = true.into();
            row["items"] = fold_tree(child, &path, worktree, depth + 1).into();
            row
        })
        .collect();
    rows.extend(folder.files.into_iter().map(|mut row| {
        if !parent.is_empty() {
            row["detail"] = "".into();
        }
        row
    }));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, action: char, file: bool) -> xml::LogChange {
        xml::LogChange {
            path: path.into(),
            action,
            props_modified: false,
            kind: if file {
                xml::PathKind::File
            } else {
                xml::PathKind::Directory
            },
            copy: None,
        }
    }

    #[test]
    fn strips_only_the_decoded_working_copy_prefix() {
        let mut info = xml::Info {
            url: "https://server/svn/repo/ghhy/admin%20code%40%E7%9B%AE%E5%BD%95".into(),
            repository: "https://server/svn/repo".into(),
            uuid: "repo".into(),
            revision: 1,
            file: false,
        };
        let prefix = working_copy_prefix(&info);
        assert_eq!(prefix.as_deref(), Some("ghhy/admin code@目录"));
        let in_scope = change("/ghhy/admin code@目录/src/api/%2F.txt", 'M', true);
        let path = display_path(&in_scope.path, prefix.as_deref());
        assert_eq!(path, "src/api/%2F.txt");
        let row = change_row("local".into(), &in_scope, path).node;
        assert_eq!(row["detail"], "src/api");
        assert_eq!(row["tooltip"], in_scope.path);
        for outside in [
            "/ghhy/admin code@目录-extra/src/file",
            "/tags/v1/src/file",
            "/src/api/%2F.txt",
        ] {
            assert_eq!(display_path(outside, prefix.as_deref()), outside);
        }
        assert_eq!(
            display_path("/ghhy/admin code@目录", prefix.as_deref()),
            "."
        );
        info.url = info.repository.clone();
        assert_eq!(
            display_path("/src/api/file", working_copy_prefix(&info).as_deref()),
            "src/api/file"
        );
    }

    #[test]
    fn folded_paths_keep_marked_directories_and_distinct_roots() {
        let prefix = Some("ghhy/admin_code");
        let worktree = change("/ghhy/admin_code/src/api/welfare/equipment", 'D', false);
        let changed_file = change(
            "/ghhy/admin_code/src/api/welfare/equipment/a.txt",
            'M',
            true,
        );
        let historical = change("/src/api/welfare/equipment/a.txt", 'A', true);
        let rows = [
            ("marked-dir", &worktree),
            ("worktree-file", &changed_file),
            ("outside-file", &historical),
        ]
        .into_iter()
        .map(|(id, change)| change_row(id.into(), change, display_path(&change.path, prefix)))
        .collect();
        let tree = file_rows(rows, true, prefix);
        assert_eq!(tree.len(), 2);
        let outside = &tree[0];
        assert_eq!(outside["text"], "/src/api/welfare/equipment");
        assert_eq!(outside["items"][0]["id"], "outside-file");
        let folded = &tree[1];
        assert_eq!(folded["text"], "src/api/welfare/equipment");
        assert_eq!(folded["tooltip"], worktree.path);
        assert_eq!(folded["id"], "marked-dir");
        assert_eq!(folded["mark"], "deleted");
        assert_eq!(folded["items"][0]["id"], "worktree-file");
        assert_eq!(folded["items"][0]["tooltip"], changed_file.path);

        let added = change("/ghhy/admin_code/src/api", 'A', false);
        let deep_path = (0..35)
            .map(|index| format!("dir{index}"))
            .collect::<Vec<_>>()
            .join("/");
        let leaf = change(
            &format!("/ghhy/admin_code/src/api/{deep_path}/leaf.txt"),
            'A',
            true,
        );
        let rows = [(&added, "added-dir"), (&leaf, "leaf")]
            .into_iter()
            .map(|(change, id)| change_row(id.into(), change, display_path(&change.path, prefix)))
            .collect();
        let tree = file_rows(rows, true, prefix);
        assert_eq!(tree[0]["id"], "added-dir");
        assert_eq!(tree[0]["text"], "src/api");
        assert_eq!(tree[0]["mark"], "added");
        let next = &tree[0]["items"][0];
        assert_eq!(next["text"], deep_path);
        assert_eq!(
            next["tooltip"],
            format!("/ghhy/admin_code/src/api/{deep_path}")
        );
        assert_eq!(next["items"][0]["id"], "leaf");
    }

    #[test]
    fn folds_plain_directory_chains_with_the_same_action() {
        let prefix = Some("ghhy/admin_code");
        for (action, mark) in [('A', "added"), ('D', "deleted"), ('R', "modified")] {
            let changes = [
                change("/ghhy/admin_code/src", action, false),
                change("/ghhy/admin_code/src/main", action, false),
                change("/ghhy/admin_code/src/main/java", action, false),
                change("/ghhy/admin_code/src/main/java/Main.java", action, true),
            ];
            let rows = changes
                .iter()
                .enumerate()
                .map(|(index, change)| {
                    change_row(
                        format!("change:{index}"),
                        change,
                        display_path(&change.path, prefix),
                    )
                })
                .collect();
            let tree = file_rows(rows, true, prefix);
            assert_eq!(tree.len(), 1);
            assert_eq!(tree[0]["text"], "src/main/java");
            assert_eq!(tree[0]["id"], "change:2");
            assert_eq!(tree[0]["tooltip"], changes[2].path);
            assert_eq!(tree[0]["mark"], mark);
            assert_eq!(tree[0]["items"][0]["id"], "change:3");
        }
    }

    #[test]
    fn keeps_directory_rows_with_different_actions_or_property_edits() {
        for (parent, child) in [('M', 'A'), ('A', 'D'), ('M', 'R')] {
            let parent = change("/src", parent, false);
            let child = change("/src/main", child, false);
            let rows = vec![
                change_row("parent".into(), &parent, "src"),
                change_row("child".into(), &child, "src/main"),
            ];
            let tree = file_rows(rows, true, Some(""));
            assert_eq!(tree[0]["text"], "src");
            assert_eq!(tree[0]["mark"], revision_mark(parent.action));
            assert_eq!(tree[0]["items"][0]["id"], "child");
            assert_eq!(tree[0]["items"][0]["mark"], revision_mark(child.action));
        }

        let log = xml::log(
            r#"
            <log><logentry revision="1"><paths>
                <path kind="dir" action="A" prop-mods="false">/src</path>
                <path kind="dir" action="A" prop-mods="true">/src/main</path>
                <path kind="dir" action="A" prop-mods="false">/src/main/java</path>
                <path kind="dir" action="A" prop-mods="false">/src/main/java/backend</path>
            </paths></logentry></log>
        "#,
        )
        .unwrap();
        let rows = log[0]
            .changes
            .iter()
            .map(|change| {
                change_row(
                    change.path.clone(),
                    change,
                    display_path(&change.path, Some("")),
                )
            })
            .collect();
        let tree = file_rows(rows, true, Some(""));
        assert_eq!(tree[0]["text"], "src");
        let main = &tree[0]["items"][0];
        assert_eq!(main["id"], "/src/main");
        assert_eq!(main["text"], "main");
        assert_eq!(main["mark"], "added");
        assert_eq!(main["items"][0]["text"], "java/backend");
        assert_eq!(main["items"][0]["tooltip"], "/src/main/java/backend");
    }
}
