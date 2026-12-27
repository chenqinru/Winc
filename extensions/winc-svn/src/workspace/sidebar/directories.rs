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
            if let Some(group) = tree.group.filter(|_| folder.checked.is_some()) {
                tree.actions.insert(
                    id.clone(),
                    Row::Directory {
                        root: tree.root.to_owned(),
                        group: group.clone(),
                        path: tree.root.join(&path),
                    },
                );
            }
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
                "tooltip":path,"icon":"winc:folder","count":count,"expanded":true,"items":children});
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
    group: Option<&'a Group>,
    actions: &'a mut BTreeMap<String, Row>,
}

pub(super) fn items(
    root: &Path,
    group: Option<&Group>,
    rows: Vec<FileRow<'_>>,
    actions: &mut BTreeMap<String, Row>,
) -> Vec<Value> {
    let mut tree = Directory::default();
    for (path, mut row) in rows {
        let folder = path
            .strip_prefix(root)
            .ok()
            .and_then(Path::parent)
            .unwrap_or(Path::new(""));
        let checked = row["checked"].as_bool();
        let mut branch = &mut tree;
        branch.record(checked);
        for part in folder {
            branch = branch.folders.entry(part.to_owned()).or_default();
            branch.record(checked);
        }
        row["detail"] = "".into();
        branch.files.push(row);
    }
    tree.children(
        Path::new(""),
        &mut Tree {
            root,
            group,
            actions,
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
            Some(&Group::Modified),
            vec![
                (&changed, json!({"id":"one","checked":true,"file":"one.rs"})),
                (
                    &unselected,
                    json!({"id":"two","checked":false,"file":"readme.txt"}),
                ),
                (&conflict, json!({"id":"three","file":"conflict.txt"})),
            ],
            &mut actions,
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

        let mut actions = BTreeMap::new();
        let incoming = items(
            root,
            None,
            vec![(&changed, json!({"id":"remote","file":"one.rs"}))],
            &mut actions,
        );
        assert_eq!(incoming[0]["text"], "src/lib/generated");
        assert!(incoming[0].get("checked").is_none());
        assert!(actions.is_empty());
    }
}
