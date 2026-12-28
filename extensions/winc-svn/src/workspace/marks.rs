use super::*;
use similar::{DiffTag, TextDiff};

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn file_marks(&mut self) {
        let marks: Vec<_> = self
            .repositories
            .iter()
            .flat_map(|(root, repo)| {
                repo.changes.values().filter(|change| {
                    self.owner(&change.path) == Some(root.as_path())
                        && !self.git_owned(&change.path)
                })
            })
            .take(10_000)
            .map(|change| json!({"path":change.path,"kind":change.mark()}))
            .collect();
        self.client
            .notify("winc/setFileMarks", json!({"replace":true,"marks":marks}));
    }

    pub(super) fn document_event(&mut self, method: &str, params: &Value) {
        let Some(id) = params["document"].as_u64() else {
            return;
        };
        match method {
            "winc/documentOpened" => {
                let Some(path) = path(params) else { return };
                self.documents.insert(
                    id,
                    OpenDocument {
                        path,
                        text: params["text"].as_str().unwrap_or_default().into(),
                        revision: params["revision"].as_u64().unwrap_or(0),
                        baseline: None,
                        modified: params["modified"] == true,
                        marked: false,
                        sent_baseline: false,
                    },
                );
            }
            "winc/documentClosed" => {
                self.documents.remove(&id);
                self.blamed.remove(&id);
                self.merges.remove(&id);
                self.dirty_documents.remove(&id);
                return;
            }
            "winc/documentChanged" => {
                let Some(doc) = self.documents.get_mut(&id) else {
                    return;
                };
                if let Some(text) = params["text"].as_str() {
                    doc.text = text.to_owned();
                } else if let Some(changes) = params["changes"].as_array() {
                    for change in changes {
                        if let Some(range) = offset(&doc.text, &change["start"])
                            .zip(offset(&doc.text, &change["end"]))
                            .and_then(|(start, end)| (start <= end).then_some(start..end))
                        {
                            doc.text
                                .replace_range(range, change["text"].as_str().unwrap_or_default());
                        }
                    }
                }
                doc.revision = params["revision"].as_u64().unwrap_or(doc.revision);
                doc.modified = params["modified"] == true;
            }
            "winc/documentSaved" => {
                if let Some(doc) = self.documents.get_mut(&id) {
                    doc.modified = false;
                }
                self.schedule_refresh(false);
            }
            _ => {}
        }
        self.dirty_documents.insert(id);
        if let Some(file) = path(params).map(|path| svn::normalize(&path))
            && self.pending_blame.remove(&file)
            && let Err(error) = self.blame_file(&file)
        {
            self.notice(&error, true);
        }
    }

    pub(super) fn mark_document(&mut self, id: u64) {
        let Some(doc) = self.documents.get(&id) else {
            return;
        };
        let path = svn::normalize(&doc.path);
        let root = self
            .owner(&path)
            .filter(|_| !self.git_owned(&path))
            .map(Path::to_path_buf);
        if root.is_none() && !doc.marked {
            return;
        }
        let known = root
            .as_ref()
            .and_then(|root| self.repositories[root].changes.get(&path));
        let added = known.is_some_and(|change| change.item == "added" && !change.copied);
        let unversioned = known.is_some_and(|change| change.item == "unversioned");
        let baseline = if let Some(root) = root.filter(|_| !unversioned) {
            doc.baseline.clone().or_else(|| {
                if added {
                    return Some(String::new());
                }
                self.runner
                    .run(
                        Some(&root),
                        &args(&["cat", "-r", "BASE"], [svn::target(&path)]),
                        &Auth::default(),
                    )
                    .text()
                    .ok()
                    .map(str::to_owned)
            })
        } else {
            None
        };
        let doc = self.documents.get_mut(&id).unwrap();
        let interactive = baseline.as_ref().filter(|base| {
            self.line_baseline_limit != 0
                && base.len() <= self.line_baseline_limit
                && !base.contains('\0')
        });
        if interactive.is_some() && doc.sent_baseline && doc.baseline.is_some() {
            return;
        }
        let marks = if interactive.is_some() {
            Vec::new()
        } else {
            baseline
                .as_ref()
                .map_or_else(Vec::new, |base| line_marks(base, &doc.text))
        };
        let mut params = json!({"document":id,"revision":doc.revision,"marks":marks});
        if let Some(base) = interactive {
            params["baseline"] = json!({"text":base,"title":"SVN BASE"});
        } else if doc.sent_baseline {
            params["baseline"] = Value::Null;
        }
        doc.sent_baseline = interactive.is_some();
        doc.marked = doc.sent_baseline || !marks.is_empty();
        doc.baseline = baseline;
        self.client.notify("winc/setLineMarks", params);
    }
}

fn offset(text: &str, position: &Value) -> Option<usize> {
    let line = usize::try_from(position["line"].as_u64()?.checked_sub(1)?).ok()?;
    let column = usize::try_from(position["column"].as_u64()?.checked_sub(1)?).ok()?;
    let start = if line == 0 {
        0
    } else {
        text.match_indices('\n').nth(line - 1)?.0 + 1
    };
    let row = text[start..].split('\n').next()?;
    if column == row.chars().count() {
        return Some(start + row.len());
    }
    row.char_indices().nth(column).map(|(at, _)| start + at)
}

pub fn line_marks(base: &str, current: &str) -> Vec<Value> {
    if base == current {
        return Vec::new();
    }
    let base = base.replace("\r\n", "\n");
    let current = current.replace("\r\n", "\n");
    let deadline = Instant::now() + Duration::from_millis(110);
    TextDiff::configure()
        .deadline(deadline)
        .diff_lines(&base, &current)
        .ops()
        .iter()
        .filter_map(|op| {
            let kind = match op.tag() {
                DiffTag::Equal => return None,
                DiffTag::Delete => "deleted",
                DiffTag::Insert => "added",
                DiffTag::Replace => "modified",
            };
            let range = op.new_range();
            let start = range.start + 1;
            let end = range.end.max(start);
            Some(json!({"kind":kind,"start":start,"end":end}))
        })
        .take(10_000)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_added_modified_and_deleted_lines() {
        assert_eq!(
            line_marks("a\r\nb\r\nc\r\n", "a\nx\nc\n"),
            [json!({"kind":"modified","start":2,"end":2})]
        );
        assert_eq!(line_marks("a\nb\n", "b\n")[0]["kind"], "deleted");
        assert_eq!(line_marks("a\n", "a\n测试\n")[0]["kind"], "added");
        assert_eq!(offset("中文\n行", &json!({"line":1,"column":3})), Some(6));
    }
}
