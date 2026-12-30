use roxmltree::{Document, Node};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub item: String,
    pub props: String,
    pub changelist: Option<String>,
    pub tree_conflict: bool,
    pub copied: bool,
}

impl Change {
    pub fn conflict(&self) -> bool {
        self.tree_conflict || self.item == "conflicted" || self.props == "conflicted"
    }

    pub fn committable(&self) -> bool {
        !self.conflict()
            && (matches!(
                self.item.as_str(),
                "modified" | "added" | "deleted" | "replaced"
            ) || self.props == "modified")
    }

    pub fn selectable(&self) -> bool {
        self.committable()
            || matches!(self.item.as_str(), "unversioned" | "missing") && !self.conflict()
    }

    pub fn mark(&self) -> &'static str {
        if self.conflict() {
            "conflict"
        } else {
            match self.item.as_str() {
                "added" => "added",
                "unversioned" => "untracked",
                "deleted" | "missing" => "deleted",
                _ => "modified",
            }
        }
    }
}

pub fn status(xml: &str) -> Result<Vec<Change>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("entry"))
        .filter_map(|entry| {
            let path = PathBuf::from(entry.attribute("path")?);
            let status = child(entry, "wc-status")?;
            let item = if status.attribute("file-external") == Some("true") {
                "external"
            } else {
                status.attribute("item")?
            };
            let props = status.attribute("props").unwrap_or_default();
            let tree_conflict = status.attribute("tree-conflicted") == Some("true");
            if matches!(item, "normal" | "none" | "ignored")
                && props != "modified"
                && props != "conflicted"
                && !tree_conflict
            {
                return None;
            }
            let changelist = entry
                .parent()
                .filter(|node| node.has_tag_name("changelist"))
                .and_then(|node| node.attribute("name"))
                .map(str::to_owned);
            Some(Change {
                path,
                item: item.into(),
                props: props.into(),
                changelist,
                tree_conflict,
                copied: status.attribute("copied") == Some("true"),
            })
        })
        .collect())
}

pub fn changelists(xml: &str) -> Result<BTreeMap<String, Vec<PathBuf>>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("changelist"))
        .filter_map(|list| {
            let name = list.attribute("name")?.to_owned();
            let paths = list
                .children()
                .filter(|node| node.has_tag_name("entry"))
                .filter_map(|node| node.attribute("path").map(PathBuf::from))
                .collect();
            Some((name, paths))
        })
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Incoming {
    Added,
    Modified,
    Deleted,
}

impl Incoming {
    pub fn mark(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

pub fn incoming(xml: &str) -> Result<Vec<(PathBuf, Incoming)>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("entry"))
        .filter_map(|entry| {
            let path = entry.attribute("path")?;
            let status = child(entry, "repos-status")?;
            let remote = match status.attribute("item") {
                Some("added") => Incoming::Added,
                Some("deleted") => Incoming::Deleted,
                Some("modified" | "replaced") => Incoming::Modified,
                _ if status.attribute("props") == Some("modified") => Incoming::Modified,
                _ => return None,
            };
            // SVN may report the target itself for structural changes in its children.
            if remote == Incoming::Modified
                && status.attribute("props") != Some("modified")
                && entry.parent().and_then(|parent| parent.attribute("path")) == Some(path)
            {
                return None;
            }
            if child(entry, "wc-status").is_some_and(|local| {
                local.attribute("item") == Some("external")
                    || local.attribute("file-external") == Some("true")
            }) {
                return None;
            }
            Some((PathBuf::from(path), remote))
        })
        .collect())
}

pub fn parse(xml: &str) -> Result<Document<'_>, String> {
    Document::parse(xml).map_err(|error| error.to_string())
}

pub fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|child| child.has_tag_name(name))
}

pub fn text<'a>(node: Node<'a, '_>, name: &str) -> &'a str {
    child(node, name)
        .and_then(|child| child.text())
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub url: String,
    pub repository: String,
    pub uuid: String,
    pub revision: u64,
    pub file: bool,
}

pub fn info(xml: &str) -> Result<Info, String> {
    let doc = parse(xml)?;
    let entry = child(doc.root_element(), "entry").ok_or("Empty SVN info")?;
    let repository = child(entry, "repository").ok_or("Missing SVN repository")?;
    Ok(Info {
        url: text(entry, "url").into(),
        repository: text(repository, "root").into(),
        uuid: text(repository, "uuid").into(),
        revision: entry
            .attribute("revision")
            .and_then(|n| n.parse().ok())
            .unwrap_or(0),
        file: entry.attribute("kind") == Some("file"),
    })
}

pub fn info_file_paths(xml: &str) -> Result<Vec<PathBuf>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("entry") && node.attribute("kind") == Some("file"))
        .filter_map(|node| node.attribute("path").map(PathBuf::from))
        .collect())
}

pub fn directories(xml: &str) -> Result<Vec<String>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("entry") && node.attribute("kind") == Some("dir"))
        .map(|node| text(node, "name"))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

pub fn diff_summary(xml: &str) -> Result<Vec<LogChange>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("path"))
        .filter_map(|node| {
            let action = match node.attribute("item") {
                Some("added") => 'A',
                Some("deleted") => 'D',
                Some("modified" | "replaced") => 'M',
                _ if node.attribute("props") == Some("modified") => 'M',
                _ => return None,
            };
            Some(LogChange {
                path: node.text()?.to_owned(),
                action,
                props_modified: node.attribute("props") == Some("modified"),
                kind: if node.attribute("kind") == Some("file") {
                    PathKind::File
                } else {
                    PathKind::Directory
                },
                copy: None,
            })
        })
        .collect())
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub revision: u64,
    pub author: String,
    pub date: String,
    pub message: String,
    pub changes: Vec<LogChange>,
}

#[derive(Clone, Debug)]
pub struct LogChange {
    pub path: String,
    pub action: char,
    pub props_modified: bool,
    pub kind: PathKind,
    pub copy: Option<(String, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    File,
    Directory,
    Unknown,
}

impl PathKind {
    fn read(kind: Option<&str>) -> Self {
        match kind {
            Some("file") => Self::File,
            Some("dir") => Self::Directory,
            _ => Self::Unknown,
        }
    }
}

impl LogChange {
    /// Older log responses may omit the kind. Preserve the history viewer's file fallback.
    pub fn file(&self) -> bool {
        self.kind != PathKind::Directory
    }
}

pub fn log(xml: &str) -> Result<Vec<LogEntry>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("logentry"))
        .filter_map(|node| {
            Some(LogEntry {
                revision: node.attribute("revision")?.parse().ok()?,
                author: text(node, "author").into(),
                date: text(node, "date").into(),
                message: text(node, "msg").into(),
                changes: child(node, "paths")
                    .into_iter()
                    .flat_map(|node| node.children())
                    .filter(|path| path.has_tag_name("path"))
                    .filter_map(|path| {
                        Some(LogChange {
                            path: path.text()?.into(),
                            action: path.attribute("action")?.chars().next()?,
                            props_modified: path.attribute("prop-mods") == Some("true"),
                            kind: PathKind::read(path.attribute("kind")),
                            copy: path
                                .attribute("copyfrom-path")
                                .zip(path.attribute("copyfrom-rev"))
                                .and_then(|(source, rev)| Some((source.into(), rev.parse().ok()?))),
                        })
                    })
                    .collect(),
            })
        })
        .collect())
}

pub struct Blame {
    pub line: usize,
    pub revision: u64,
    pub author: String,
    pub date: String,
}

pub fn blame(xml: &str) -> Result<Vec<Blame>, String> {
    let doc = parse(xml)?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("entry"))
        .filter_map(|node| {
            let commit = child(node, "commit")?;
            Some(Blame {
                line: node.attribute("line-number")?.parse().ok()?,
                revision: commit.attribute("revision")?.parse().ok()?,
                author: text(commit, "author").into(),
                date: text(commit, "date").into(),
            })
        })
        .collect())
}

#[derive(Default)]
pub struct Conflict {
    pub ours: Option<PathBuf>,
    pub theirs: Option<PathBuf>,
    pub base: Option<PathBuf>,
    pub text_conflict: bool,
    pub property_conflict: bool,
    pub tree_action: Option<String>,
    pub tree_reason: Option<String>,
}

pub fn conflict(xml: &str) -> Result<Conflict, String> {
    let doc = parse(xml)?;
    let entry = child(doc.root_element(), "entry").ok_or("Empty SVN info")?;
    let mut result = Conflict::default();
    for node in entry.children() {
        if node.has_tag_name("tree-conflict") {
            result.tree_action = node.attribute("action").map(str::to_owned);
            result.tree_reason = node.attribute("reason").map(str::to_owned);
        } else if node.has_tag_name("conflict") {
            let marker = |name| {
                child(node, name)
                    .and_then(|child| child.text())
                    .filter(|path| !path.trim().is_empty())
                    .map(PathBuf::from)
            };
            result.ours = marker("prev-wc-file").or(result.ours);
            result.theirs = marker("cur-base-file").or(result.theirs);
            result.base = marker("prev-base-file").or(result.base);
            result.text_conflict |= node.attribute("type") == Some("text")
                || result.ours.is_some()
                || result.theirs.is_some()
                || result.base.is_some();
            result.property_conflict |=
                node.attribute("type") == Some("property") || child(node, "prop-file").is_some();
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_text_markers_alongside_a_property_conflict() {
        let text = r#"<conflict operation="update" type="text">
            <prev-base-file>/copy/文件.txt.r1</prev-base-file>
            <prev-wc-file>/copy/文件.txt.mine</prev-wc-file>
            <cur-base-file>/copy/文件.txt.r2</cur-base-file>
        </conflict>"#;
        let property = r#"<conflict operation="update" type="property">
            <prop-file>/copy/文件.txt.prej</prop-file>
        </conflict>"#;
        for (first, second) in [(text, property), (property, text)] {
            let info = conflict(&format!("<info><entry>{first}{second}</entry></info>")).unwrap();
            assert_eq!(info.ours, Some(PathBuf::from("/copy/文件.txt.mine")));
            assert_eq!(info.theirs, Some(PathBuf::from("/copy/文件.txt.r2")));
            assert_eq!(info.base, Some(PathBuf::from("/copy/文件.txt.r1")));
            assert!(info.text_conflict && info.property_conflict);
        }
        let info = conflict(&format!("<info><entry>{property}</entry></info>")).unwrap();
        assert!(info.property_conflict);
        assert!(!info.text_conflict);
        assert!(info.ours.is_none() && info.theirs.is_none() && info.base.is_none());
    }

    #[test]
    fn parses_changelists_externals_and_tree_conflicts() {
        let changes = status(
            r#"<status><target path=".">
            <entry path="vendor"><wc-status item="external" props="none"/></entry>
            <entry path="冲突"><wc-status item="missing" tree-conflicted="true"/></entry>
            <entry path="丢失"><wc-status item="missing"/></entry>
            </target><changelist name="待提交">
            <entry path="目录/文件"><wc-status item="normal" props="modified"/></entry>
            </changelist></status>"#,
        )
        .unwrap();
        assert_eq!(changes[0].item, "external");
        assert!(changes[1].conflict());
        assert!(!changes[1].selectable());
        assert!(changes[2].selectable());
        assert!(!changes[2].committable());
        assert_eq!(changes[3].changelist.as_deref(), Some("待提交"));
        assert!(changes[3].committable());
    }
}
