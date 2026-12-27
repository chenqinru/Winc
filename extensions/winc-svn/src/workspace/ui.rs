use super::*;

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

    pub(super) fn render_status(&mut self) {
        let (mut changes, mut conflicts) = (0usize, 0usize);
        for (root, repo) in &self.repositories {
            for (path, change) in &repo.changes {
                if self.owner(path) == Some(root.as_path()) {
                    changes += 1;
                    conflicts += usize::from(change.conflict());
                }
            }
        }
        let badge = if changes == 0 {
            json!({"page":"changes","badge":0})
        } else {
            let tooltip = (conflicts > 0).then(|| {
                if self.chinese {
                    format!("{conflicts} 个冲突")
                } else if conflicts == 1 {
                    "1 conflict".into()
                } else {
                    format!("{conflicts} conflicts")
                }
            });
            json!({"page":"changes","badge":changes,"tooltip":tooltip})
        };
        self.client.notify("winc/setBadge", badge);

        if let Some((activity, cancelled)) = self.job_progress() {
            let full = format!("SVN · {activity}…");
            let text = if full.chars().nth(48).is_some() {
                full.chars().take(47).chain(['…']).collect::<String>()
            } else {
                full.clone()
            };
            let tooltip = if cancelled {
                full
            } else {
                format!(
                    "{full}\n{}",
                    self.tr(
                        "Click to cancel the current SVN task",
                        "点击取消当前 SVN 任务"
                    )
                )
            };
            self.client.notify(
                "winc/setStatus",
                json!({"id":"svn","text":text,"tooltip":tooltip}),
            );
            return;
        }
        let count = self.repositories.len();
        if count == 0 && !self.always_visible {
            self.client
                .notify("winc/setStatus", json!({"id":"svn","text":null}));
            return;
        }
        let change_count = if self.chinese {
            format!("{changes} 改动")
        } else if changes == 1 {
            "1 change".into()
        } else {
            format!("{changes} changes")
        };
        let detail = match count {
            0 => self.tr("No repositories", "无仓库").to_owned(),
            1 => {
                let (root, repo) = self.repositories.first_key_value().unwrap();
                let short = name(root);
                repo.branch
                    .label()
                    .map_or_else(|| short.clone(), |label| format!("{short} · {label}"))
            }
            _ if self.chinese => format!("{count} 个仓库"),
            _ => format!("{count} repositories"),
        };
        let full = format!("SVN · {detail} ({change_count})");
        // Preserve the count when the status bar's 48-character limit truncates a long name.
        let suffix = format!(" ({change_count})");
        let room = 48usize.saturating_sub("SVN · ".chars().count() + suffix.chars().count());
        let detail = if detail.chars().count() > room {
            let prefix: String = detail.chars().take(room.saturating_sub(1)).collect();
            format!("{prefix}…")
        } else {
            detail
        };
        self.client.notify("winc/setStatus", json!({"id":"svn","text":format!("SVN · {detail}{suffix}"),
            "tooltip":format!("{full}\n{}",self.tr("Manage SVN working copies","管理 SVN 工作副本"))}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
