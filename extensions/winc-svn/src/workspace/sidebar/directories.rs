use super::*;
use std::ffi::OsString;

pub(super) type FileRow<'a> = (&'a Path, Value);

#[derive(Default)]
struct Directory {
    folders: BTreeMap<OsString, Directory>,
    files: Vec<Value>,
    count: usize,
    checked: Option<bool>,
}

impl Directory {
    fn record(&mut self, checked: Option<bool>) {
        self.count += 1;
        if let Some(checked) = checked {
            self.checked = Some(self.checked.unwrap_or(true) && checked);
        }
    }

    fn children(self, parent: &Path, tree: &mut Tree<'_>, depth: usize) -> Vec<Value> {
        let mut items = Vec::with_capacity(self.folders.len() + self.files.len());
        for (name, mut folder) in self.folders {
            let mut chain = PathBuf::from(name);
            while folder.files.is_empty() && folder.folders.len() == 1 {
                let (name, child) = folder.folders.pop_first().unwrap();
                chain.push(name);
                folder = child;
            }
            let path = parent.join(&chain);
            let id = row_id("folder", (tree.root, tree.group, &path));
            tree.actions.insert(
                id.clone(),
                Row::Directory {
                    root: tree.root.to_owned(),
                    group: tree.group.clone(),
                    path: tree.root.join(&path),
                },
            );
            let count = folder.count;
            let checked = folder.checked;
            let children = if depth < 28 {
                folder.children(&path, tree, depth + 1)
            } else {
                // Winc limits the tree depth. Keep files reachable at the deepest level.
                let mut files = Vec::new();
                folder.flatten(Path::new(""), &mut files);
                files
            };
            let mut row = json!({"id":id,"text":chain.components().map(|part|part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"),
                "tooltip":path,"icon":"winc:folder","count":count,"expanded":true,"items":children,"menu":tree.menu});
            if let Some(checked) = checked {
                row["checked"] = checked.into();
            }
            items.push(row);
        }
        items.extend(self.files);
        items
    }

    fn flatten(self, prefix: &Path, files: &mut Vec<Value>) {
        files.extend(self.files.into_iter().map(|mut file| {
            file["detail"] = json!(prefix);
            file
        }));
        for (name, directory) in self.folders {
            directory.flatten(&prefix.join(name), files);
        }
    }
}

struct Tree<'a> {
    root: &'a Path,
    group: &'a Group,
    actions: &'a mut BTreeMap<String, Row>,
    menu: Vec<Value>,
}

pub(super) fn items(
    root: &Path,
    group: &Group,
    rows: Vec<FileRow<'_>>,
    actions: &mut BTreeMap<String, Row>,
    chinese: bool,
) -> Vec<Value> {
    let mut tree = Directory::default();
    let checkable = group.directory_checkable();
    for (path, mut row) in rows {
        let folder = path
            .strip_prefix(root)
            .ok()
            .and_then(Path::parent)
            .unwrap_or(Path::new(""));
        let checked = row["checked"].as_bool().filter(|_| checkable);
        let mut branch = &mut tree;
        branch.record(checked);
        for part in folder {
            branch = branch.folders.entry(part.to_owned()).or_default();
            branch.record(checked);
        }
        row["detail"] = "".into();
        branch.files.push(row);
    }
    let text = |key| ui::localized_text(chinese, key);
    let history = || item("folder-history", text("viewFolderHistory"));
    let menu = match group {
        Group::Modified | Group::Changelist(_) => vec![
            history(),
            item("changelist-group", text("moveFolderToChangelist")),
            item("revert-group", text("revertFolderChanges")),
        ],
        Group::Missing => vec![history(), item("revert-group", text("revertFolderChanges"))],
        Group::Unversioned => vec![item("add-group", text("addFolderItems"))],
        Group::Conflict | Group::Incoming => vec![history()],
    };
    tree.children(
        Path::new(""),
        &mut Tree {
            root,
            group,
            actions,
            menu,
        },
        0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_single_child_chains_without_merging_sibling_checkboxes() {
        let root = Path::new("copy");
        let changed = root.join("src/lib/generated/one.rs");
        let unselected = root.join("src/docs/readme.txt");
        let conflict = root.join("src/docs/conflict.txt");
        let mut actions = BTreeMap::new();
        let rows = items(
            root,
            &Group::Modified,
            vec![
                (&changed, json!({"id":"one","checked":true,"file":"one.rs"})),
                (
                    &unselected,
                    json!({"id":"two","checked":false,"file":"readme.txt"}),
                ),
                (&conflict, json!({"id":"three","file":"conflict.txt"})),
            ],
            &mut actions,
            false,
        );
        let src = &rows[0];
        assert_eq!(src["text"], "src");
        assert_eq!(src["count"], 3);
        assert_eq!(src["checked"], false);
        assert_eq!(src["items"][0]["text"], "docs");
        assert_eq!(src["items"][0]["checked"], false);
        let folded = &src["items"][1];
        assert_eq!(folded["text"], "lib/generated");
        assert_eq!(folded["checked"], true);
        assert_eq!(folded["items"][0]["id"], "one");
        assert!(matches!(actions.get(folded["id"].as_str().unwrap()),
            Some(Row::Directory { group: Group::Modified, path, .. }) if path == &root.join("src/lib/generated")));
    }

    #[test]
    fn directory_menus_and_checkbox_states_follow_the_group() {
        let root = Path::new("copy");
        let folder = root.join("src/config");
        let file = folder.join("settings.toml");
        for (group, menu, checkable) in [
            (
                Group::Modified,
                json!([
                    {"id":"folder-history","title":"查看此目录日志"},
                    {"id":"changelist-group","title":"将此目录移至变更列表…"},
                    {"id":"revert-group","title":"还原此目录改动"}
                ]),
                true,
            ),
            (
                Group::Changelist("review".into()),
                json!([
                    {"id":"folder-history","title":"查看此目录日志"},
                    {"id":"changelist-group","title":"将此目录移至变更列表…"},
                    {"id":"revert-group","title":"还原此目录改动"}
                ]),
                true,
            ),
            (
                Group::Missing,
                json!([
                    {"id":"folder-history","title":"查看此目录日志"},
                    {"id":"revert-group","title":"还原此目录改动"}
                ]),
                true,
            ),
            (
                Group::Unversioned,
                json!([{"id":"add-group","title":"将此目录加入版本控制"}]),
                true,
            ),
            (
                Group::Conflict,
                json!([{"id":"folder-history","title":"查看此目录日志"}]),
                false,
            ),
            (
                Group::Incoming,
                json!([{"id":"folder-history","title":"查看此目录日志"}]),
                false,
            ),
        ] {
            let mut actions = BTreeMap::new();
            let rows = items(
                root,
                &group,
                vec![(&file, json!({"id":"settings","checked":true}))],
                &mut actions,
                true,
            );
            let row = &rows[0];
            assert_eq!(row["text"], "src/config");
            assert_eq!(row["menu"], menu);
            assert_eq!(row["checked"].as_bool(), checkable.then_some(true));
            assert!(matches!(actions.get(row["id"].as_str().unwrap()),
                Some(Row::Directory { path, group: actual, .. }) if path == &folder && actual == &group
            ));
        }
    }
}
