use super::*;
use std::sync::LazyLock;

pub(super) fn localized_text(chinese: bool, key: &str) -> &'static str {
    static LOCALES: LazyLock<[BTreeMap<String, String>; 2]> = LazyLock::new(|| {
        [
            include_str!("../../locales/en-US.json"),
            include_str!("../../locales/zh-CN.json"),
        ]
        .map(|source| serde_json::from_str(source).expect("valid bundled SVN translations"))
    });
    LOCALES[usize::from(chinese)][key].as_str()
}

pub(super) fn icon_button(id: &str, label: &str, icon: &str, disabled: bool) -> Value {
    json!({"type":"button","id":id,"text":label,"tooltip":label,"icon":icon,
        "compact":true,"disabled":disabled})
}

pub(super) fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub(super) fn diff_side_title(label: &str, file_name: &str) -> String {
    // The host detects the language of text-only diffs from the side titles.
    format!("{label} · {file_name}")
}

/// Use the fewest trailing components needed to distinguish each working copy.
pub(super) fn short_repo_names<'a>(
    roots: impl IntoIterator<Item = &'a Path>,
) -> BTreeMap<&'a Path, String> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for root in roots {
        groups.entry(name(root)).or_default().push(root);
    }

    let mut names = BTreeMap::new();
    for (short, group) in groups {
        if group.len() == 1 {
            names.insert(group[0], short);
            continue;
        }
        for root in &group {
            let needed = group
                .iter()
                .filter(|other| *other != root)
                .map(|other| {
                    root.components()
                        .rev()
                        .zip(other.components().rev())
                        .take_while(|(own, other)| own == other)
                        .count()
                        + 1
                })
                .max()
                .unwrap_or(1);
            let tail: Vec<_> = root.components().rev().take(needed).collect();
            let path: PathBuf = tail
                .iter()
                .rev()
                .filter(|part| !matches!(part, std::path::Component::RootDir))
                .map(|part| part.as_os_str())
                .collect();
            names.insert(*root, path.to_string_lossy().into_owned());
        }
    }
    names
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn repository_select(&self, id: &str, picked: Option<&Path>) -> Value {
        let names = short_repo_names(self.repositories.keys().map(PathBuf::as_path));
        let selected = picked
            .and_then(|picked| names.keys().position(|root| *root == picked))
            .map_or(0, |index| index + 1);
        let options: Vec<_> = std::iter::once(self.tr("All repositories", "全部仓库").to_owned())
            .chain(names.into_values())
            .collect();
        json!({"type":"select","id":id,"options":options,"value":selected,
            "compact":true,"icon":"winc:folder"})
    }

    pub(super) fn repository_at(&self, value: &Value) -> Option<PathBuf> {
        let index = usize::try_from(value.as_u64()?).ok()?.checked_sub(1)?;
        self.repositories.keys().nth(index).cloned()
    }

    pub(super) fn active_editor_changed(&mut self, params: &Value) {
        let file = path(params)
            .filter(|_| params["document"].as_u64().is_some() && params["remote"].is_null())
            .map(|file| {
                if self.owner(&file).is_some() {
                    file
                } else {
                    svn::normalize_parent(file)
                }
            });
        let previous = std::mem::replace(&mut self.active_file, file);
        if previous.as_deref().and_then(|file| self.owner(file))
            != self
                .active_file
                .as_deref()
                .and_then(|file| self.owner(file))
        {
            self.render_status();
        }
    }

    fn conflict_count(&self, count: usize) -> String {
        match (self.chinese, count) {
            (true, _) => format!("{count} 冲突"),
            (false, 1) => "1 conflict".into(),
            (false, _) => format!("{count} conflicts"),
        }
    }

    fn change_count(&self, count: usize) -> String {
        match (self.chinese, count) {
            (true, _) => format!("{count} 改动"),
            (false, 1) => "1 change".into(),
            (false, _) => format!("{count} changes"),
        }
    }

    pub(super) fn render_status(&mut self) {
        let names = short_repo_names(self.repositories.keys().map(PathBuf::as_path));
        let summaries: BTreeMap<_, _> = self
            .repositories
            .iter()
            .map(|(root, repo)| {
                let mut counts = StatusCounts::default();
                for (path, change) in &repo.changes {
                    if self.owner(path) == Some(root.as_path()) {
                        counts.changes += 1;
                        counts.conflicts += usize::from(change.conflict());
                    }
                }
                counts.incoming = repo
                    .incoming
                    .keys()
                    .filter(|path| self.owner(path) == Some(root.as_path()))
                    .count();
                let mut label = names[root.as_path()].clone();
                if let Some(branch) = repo.branch.label() {
                    label.push_str(&format!(" · {branch}"));
                } else if let Some(info) = repo.branch.info() {
                    label.push_str(&format!(" · r{}", info.revision));
                }
                (root.as_path(), (label, counts))
            })
            .collect();
        let totals = summaries
            .values()
            .fold(StatusCounts::default(), |mut total, (_, repo)| {
                total.changes += repo.changes;
                total.conflicts += repo.conflicts;
                total.incoming += repo.incoming;
                total
            });

        let badge_tooltip = (totals.conflicts > 0).then(|| {
            if self.chinese {
                format!("{} 个冲突", totals.conflicts)
            } else {
                self.conflict_count(totals.conflicts)
            }
        });
        let badge = if totals.changes == 0 {
            json!({"page":"changes","badge":0})
        } else {
            json!({"page":"changes","badge":totals.changes,"tooltip":badge_tooltip})
        };
        self.client.notify("winc/setBadge", badge);

        let activity = self
            .job_progress()
            .map(|(activity, _)| format!("{activity}…"));
        if activity.is_none() && summaries.is_empty() && !self.always_visible {
            self.client
                .notify("winc/setStatus", json!({"id":"svn","text":null}));
            return;
        }

        let selected = if summaries.len() == 1 {
            summaries.values().next()
        } else {
            self.active_file
                .as_deref()
                .and_then(|file| self.owner(file))
                .and_then(|root| summaries.get(root))
        };
        let mut lines = Vec::new();
        let (text, hint) = if let Some(activity) = activity {
            let text = elide(&activity, 48);
            lines.push(activity);
            (
                text,
                self.tr(
                    "Click to cancel the current SVN task",
                    "点击取消当前 SVN 任务",
                ),
            )
        } else {
            let fallback = if summaries.is_empty() {
                self.tr("No repositories", "无仓库").to_owned()
            } else {
                let count = summaries.len();
                let unit = self.tr("repos", "仓");
                format!("{count} {unit}")
            };
            let (label, counts) = selected
                .map_or((fallback.as_str(), totals), |(label, counts)| {
                    (label.as_str(), *counts)
                });
            let mut suffix = String::new();
            if counts.incoming > 0 {
                suffix.push_str(&format!(" ↓{}", counts.incoming));
            }
            if counts.conflicts > 0 {
                suffix.push_str(&format!(" · {}", self.conflict_count(counts.conflicts)));
            } else if counts.changes > 0 {
                if selected.is_some() {
                    suffix.push_str(&format!(" ({})", counts.changes));
                } else {
                    suffix.push_str(&format!(" · {}", self.change_count(counts.changes)));
                }
            }
            // Preserve counts when the host's 48-character limit truncates a long branch or name.
            let label = elide(label, 48usize.saturating_sub(suffix.chars().count()));
            (
                format!("{label}{suffix}"),
                self.tr(
                    "Click to manage SVN working copies",
                    "点击管理 SVN 工作副本",
                ),
            )
        };
        for (label, counts) in summaries.values() {
            let changes = self.change_count(counts.changes);
            let conflicts = self.conflict_count(counts.conflicts);
            let incoming = counts.incoming;
            lines.push(format!("{label} · {changes} · {conflicts} · ↓{incoming}"));
        }
        if lines.is_empty() {
            lines.push(text.clone());
        }
        let tooltip = status_tooltip(&lines, hint);
        self.client.notify(
            "winc/setStatus",
            json!({"id":"svn","text":text,"tooltip":tooltip,"icon":"icons/svn.svg"}),
        );
    }
}

#[derive(Clone, Copy, Default)]
struct StatusCounts {
    changes: usize,
    conflicts: usize,
    incoming: usize,
}

fn elide(text: &str, limit: usize) -> String {
    if limit == 0 {
        String::new()
    } else if text.chars().nth(limit).is_none() {
        text.to_owned()
    } else {
        text.chars().take(limit - 1).chain(['…']).collect()
    }
}

fn status_tooltip(lines: &[String], hint: &str) -> String {
    // Reserve the last line for the click action even when repository summaries overflow.
    let summary = elide(&lines.join("\n"), 499 - hint.chars().count());
    format!("{summary}\n{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_status_summary_preserves_the_action_and_the_character_limit() {
        let hint = "点击管理 SVN 工作副本";
        let rows = ["仓 · r42 · 0 改动 · 0 冲突 · ↓0", "分支"].map(str::to_owned);
        let tooltip = status_tooltip(&rows, hint);
        assert_eq!(
            tooltip.lines().collect::<Vec<_>>(),
            [&rows[0], &rows[1], hint]
        );
        let tooltip = status_tooltip(&[rows[0].clone(), "目录".repeat(300)], hint);
        assert_eq!(tooltip.chars().count(), 500);
        assert_eq!(tooltip.lines().next(), Some(rows[0].as_str()));
        assert!(tooltip.ends_with(&format!("…\n{hint}")));
        assert_eq!(elide("正在更新 (admin)…", 7), "正在更新 (…");
    }

    #[test]
    fn repository_names_only_add_ancestors_when_needed() {
        let shallow = Path::new("/one/demo");
        let nested = Path::new("/two/one/demo");
        let distinct = Path::new("/other/demo");
        let unique = Path::new("/one/only");
        let names = short_repo_names([shallow, nested, distinct, unique]);
        let label = |parts: &[&str]| {
            parts
                .iter()
                .collect::<PathBuf>()
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(names[nested], label(&["two", "one", "demo"]));
        assert_eq!(names[shallow], label(&["one", "demo"]));
        assert_eq!(names[distinct], label(&["other", "demo"]));
        assert_eq!(names[unique], "only");
    }
}
