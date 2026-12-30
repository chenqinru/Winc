use serde_json::Value;
use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

pub const DEFAULT_SCAN_DEPTH: usize = 3;
const MIN_SCAN_DEPTH: usize = 1;
const MAX_SCAN_DEPTH: usize = 8;

pub fn parse_scan_depth(value: &Value) -> usize {
    value
        .as_f64()
        .filter(|depth| depth.is_finite() && *depth > 0.0 && depth.fract() == 0.0)
        .map_or(DEFAULT_SCAN_DEPTH, |depth| {
            depth.clamp(MIN_SCAN_DEPTH as f64, MAX_SCAN_DEPTH as f64) as usize
        })
}

pub fn is_root(path: &Path) -> bool {
    path.join(".svn/wc.db").is_file()
}

pub fn is_candidate(path: &Path) -> bool {
    is_root(path) || path.join(".svn/entries").is_file()
}

pub fn scan(folders: &[PathBuf], max_depth: usize) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut pending: VecDeque<_> = folders.iter().cloned().map(|path| (path, 0)).collect();
    for folder in folders {
        if let Some(root) = folder.ancestors().find(|path| is_candidate(path)) {
            found.insert(root.to_path_buf());
        }
    }
    while let Some((path, depth)) = pending.pop_front() {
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
        if depth >= max_depth {
            continue;
        }
        let Ok(entries) = fs::read_dir(path) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && !matches!(
                    entry.file_name().to_str(),
                    Some(".svn" | ".git" | ".hg" | "node_modules" | "target" | "vendor")
                )
            {
                pending.push_back((entry.path(), depth + 1));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn working_copy(path: PathBuf) -> PathBuf {
        let admin = path.join(".svn");
        fs::create_dir_all(&admin).unwrap();
        fs::write(admin.join("wc.db"), []).unwrap();
        path
    }

    #[test]
    fn scan_depth_accepts_whole_positive_numbers_and_clamps_the_maximum() {
        for (value, depth) in [
            (Value::Null, DEFAULT_SCAN_DEPTH),
            (json!(true), DEFAULT_SCAN_DEPTH),
            (json!("2"), DEFAULT_SCAN_DEPTH),
            (json!(0), DEFAULT_SCAN_DEPTH),
            (json!(-1), DEFAULT_SCAN_DEPTH),
            (json!(1.5), DEFAULT_SCAN_DEPTH),
            (json!(1), 1),
            (json!(2.0), 2),
            (json!(8), 8),
            (json!(9), 8),
            (json!(1e100), 8),
        ] {
            assert_eq!(parse_scan_depth(&value), depth, "{value}");
        }
    }

    #[test]
    fn scan_includes_working_copies_at_the_depth_limit() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().to_path_buf();
        let copies = [
            working_copy(folder.join("one")),
            working_copy(folder.join("group/two")),
            working_copy(folder.join("group/subgroup/three")),
            working_copy(folder.join("group/subgroup/fourth/four")),
        ];
        for depth in 1..=3 {
            assert_eq!(
                scan(std::slice::from_ref(&folder), depth),
                BTreeSet::from_iter(copies[..depth].iter().cloned()),
            );
        }
    }

    #[test]
    fn scan_skips_vendor_and_finds_ancestor_working_copies_beyond_the_limit() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().to_path_buf();
        working_copy(folder.join("vendor/copy"));
        let copy = working_copy(folder.join("copy"));
        let subdirectory = copy.join("a/b/c");
        fs::create_dir_all(&subdirectory).unwrap();

        assert_eq!(scan(&[folder], 3), BTreeSet::from([copy.clone()]));
        assert_eq!(scan(&[subdirectory], 1), BTreeSet::from([copy]));
    }
}
