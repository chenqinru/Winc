use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

pub fn is_root(path: &Path) -> bool {
    path.join(".svn/wc.db").is_file()
}

pub fn is_candidate(path: &Path) -> bool {
    is_root(path) || path.join(".svn/entries").is_file()
}

pub fn scan(folders: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut pending = folders.to_vec();
    for folder in folders {
        if let Some(root) = folder.ancestors().find(|path| is_candidate(path)) {
            found.insert(root.to_path_buf());
        }
    }
    while let Some(path) = pending.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        if is_candidate(&path) {
            found.insert(path.clone());
            // Pre-1.7 working copies have an administrative directory per subdirectory.
            if !is_root(&path) {
                continue;
            }
        }
        let Ok(entries) = fs::read_dir(path) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && !matches!(
                    entry.file_name().to_str(),
                    Some(".svn" | ".git" | ".hg" | "node_modules" | "target")
                )
            {
                pending.push(entry.path());
            }
        }
    }
    found
}
