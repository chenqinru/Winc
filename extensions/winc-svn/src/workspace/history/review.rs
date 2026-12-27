use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

struct ReviewRepository<'a> {
    entries: Vec<&'a Entry>,
    files: BTreeMap<&'a str, ReviewChange<'a>>,
}

struct ReviewChange<'a> {
    entry: &'a Entry,
    latest: &'a xml::LogChange,
    first: char,
}

impl ReviewChange<'_> {
    fn mark(&self) -> char {
        match (self.first, self.latest.action) {
            (_, 'D') => 'D',
            ('A', _) => 'A',
            _ => 'M',
        }
    }
}

impl<'a> ReviewRepository<'a> {
    fn new(mut entries: Vec<&'a Entry>) -> Self {
        entries.sort_by_key(|entry| entry.commit.revision);
        let mut files = BTreeMap::<_, ReviewChange<'_>>::new();
        for &entry in &entries {
            for change in &entry.commit.changes {
                files
                    .entry(change.path.as_str())
                    .and_modify(|row| {
                        row.entry = entry;
                        row.latest = change;
                    })
                    .or_insert(ReviewChange {
                        entry,
                        latest: change,
                        first: change.action,
                    });
            }
        }
        Self { entries, files }
    }

    fn endpoints(&self) -> (u64, u64) {
        (
            self.entries[0].commit.revision.saturating_sub(1),
            self.entries.last().unwrap().commit.revision,
        )
    }

    fn range(&self) -> String {
        let revisions: Vec<_> = self
            .entries
            .iter()
            .map(|entry| entry.commit.revision)
            .collect();
        if revisions.len() > 1
            && revisions
                .windows(2)
                .all(|pair| pair[0].checked_add(1) == Some(pair[1]))
        {
            format!("r{}–r{}", revisions[0], revisions.last().unwrap())
        } else {
            revisions
                .iter()
                .map(|revision| format!("r{revision}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    fn file_id(&self, change: &ReviewChange<'_>) -> String {
        let mut hash = DefaultHasher::new();
        (
            &change.entry.info.uuid,
            self.endpoints(),
            &change.latest.path,
        )
            .hash(&mut hash);
        format!("review-file:{:016x}", hash.finish())
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn review_details(&self) -> Vec<Value> {
        let groups = self.review_repositories();
        let multiple = groups.len() > 1;
        let names = short_repo_names(
            groups
                .iter()
                .flat_map(|group| group.entries.iter().map(|entry| entry.root.as_path()))
                .collect::<BTreeSet<_>>(),
        );
        let group_name = |group: &ReviewRepository<'_>| {
            names[group.entries.last().unwrap().root.as_path()].as_str()
        };
        let range = groups
            .iter()
            .map(|group| {
                let range = group.range();
                if multiple {
                    format!("{} · {range}", group_name(group))
                } else {
                    range
                }
            })
            .collect::<Vec<_>>()
            .join(" / ");
        let count = self.history.selected.len();
        let title = if self.chinese {
            format!("已选 {count} 条修订")
        } else {
            format!("{count} revisions selected")
        };
        let commits: Vec<_> = self.history.selected.iter().filter_map(|&index| self.history.entries.get(index)).map(|entry| {
            let commit = &entry.commit;
            let summary = commit.message.lines().next().unwrap_or_default();
            let date = local_date(&commit.date, "%Y-%m-%d %H:%M");
            let mut detail = format!("{} · {date}", commit.author);
            if multiple { detail.push_str(&format!(" · {}", names[entry.root.as_path()])); }
            json!({"id":format!("review-revision:{}:{}", entry.info.uuid, commit.revision),
                "text":format!("r{} · {summary}", commit.revision),"detail":detail,"icon":"winc:git-commit"})
        }).collect();
        let mut files = Vec::new();
        let mut file_count = 0;
        for (index, group) in groups.iter().enumerate() {
            let (old, new) = group.endpoints();
            let prefix = self
                .history_worktree_info(group.entries.last().unwrap())
                .and_then(revisions::working_copy_prefix);
            let mut rows = Vec::new();
            for change in group.files.values() {
                let mut display = change.latest.clone();
                display.action = change.mark();
                let path = revisions::display_path(&change.latest.path, prefix.as_deref());
                let mut row = revisions::change_row(group.file_id(change), &display, path);
                if display.file() {
                    file_count += 1;
                    row.node["menu"] = self.history_file_menu(
                        display.action == 'D' && change.entry.commit.revision == new,
                    );
                }
                rows.push(row);
            }
            let children =
                revisions::file_rows(rows, self.preferences.log_tree(), prefix.as_deref());
            if multiple {
                files.push(json!({"id":format!("review-repo:{index}"),"text":group_name(group),
                    "detail":format!("r{old} ↔ r{new}"),"icon":"winc:folder","expanded":true,"items":children}));
            } else {
                files.extend(children);
            }
        }
        // Tree item IDs are unique across repository groups, including synthetic directory rows.
        if multiple {
            for group in &mut files {
                let prefix = group["id"].as_str().unwrap().to_owned();
                if let Some(items) = group["items"].as_array_mut() {
                    namespace_directories(items, &prefix);
                }
            }
        }
        vec![
            json!({"type":"heading","text":title}),
            json!({"type":"text","muted":true,"text":range}),
            json!({"type":"tree","id":"log-review-revisions","items":commits}),
            json!({"type":"separator"}),
            self.history_files_header(file_count, false),
            json!({"type":"tree","id":"log-review-files","searchable":true,"items":files}),
        ]
    }

    fn review_repositories(&self) -> Vec<ReviewRepository<'_>> {
        if self.history.selected.len() < 2 {
            return Vec::new();
        }
        self.selected_revisions()
            .into_values()
            .map(ReviewRepository::new)
            .collect()
    }

    pub(super) fn selected_revisions(&self) -> BTreeMap<&str, Vec<&Entry>> {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for entry in self
            .history
            .selected
            .iter()
            .filter_map(|&at| self.history.entries.get(at))
        {
            groups
                .entry(entry.info.uuid.as_str())
                .or_default()
                .push(entry);
        }
        groups
    }

    pub(super) fn review_file_action(&mut self, item: &str, action: &str) -> Result<(), String> {
        let Some((entry, file, (old, new), local)) =
            self.review_repositories().iter().find_map(|group| {
                let change = group
                    .files
                    .values()
                    .find(|change| change.latest.file() && group.file_id(change) == item)?;
                let local = group
                    .entries
                    .iter()
                    .rev()
                    .find_map(|entry| self.local_history_file(entry, change.latest));
                Some((
                    change.entry.clone(),
                    change.latest.clone(),
                    group.endpoints(),
                    local,
                ))
            })
        else {
            return Ok(());
        };
        if matches!(action, "log-local" | "log-restore") {
            return self.review_local_action(action, &entry, &file, new, local);
        }
        let left = self.review_revision_text(&entry, &file.path, old)?;
        let right = self.review_revision_text(&entry, &file.path, new)?;
        self.show_revision_diff(&file.path, old, new, left, right)
    }

    fn review_revision_text(
        &mut self,
        entry: &Entry,
        path: &str,
        revision: u64,
    ) -> Result<String, String> {
        if revision == 0 {
            return Ok(String::new());
        }
        match self.cat_revision(entry, path, revision) {
            // For a non-contiguous selection, a path may be added or deleted in an intervening revision.
            Err(error) if missing_revision_path(&error) => Ok(String::new()),
            result => result,
        }
    }
}

fn namespace_directories(items: &mut [Value], prefix: &str) {
    for item in items {
        if let Some(id) = item["id"]
            .as_str()
            .filter(|id| id.starts_with("directory:"))
        {
            item["id"] = format!("{prefix}:{id}").into();
        }
        if let Some(children) = item["items"].as_array_mut() {
            namespace_directories(children, prefix);
        }
    }
}

fn missing_revision_path(error: &str) -> bool {
    error.lines().any(|line| {
        let line = line
            .strip_prefix("svn: warning: ")
            .unwrap_or_else(|| line.strip_prefix("svn: ").unwrap_or(line));
        ["E160013:", "W160013:", "E170000:", "W170000:"]
            .iter()
            .any(|code| line.starts_with(code))
            && (line.contains("not found")
                || line.contains("does not exist")
                || line.contains("non-existent"))
    })
}
