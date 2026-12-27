use super::*;

#[derive(Default)]
struct CommitResult {
    committed: Vec<PathBuf>,
    count: usize,
    error: Option<String>,
    conflicts: Vec<PathBuf>,
    cancelled: bool,
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn commit(&mut self) -> Result<(), String> {
        self.require_idle()?;
        let conflicts: Vec<_> = self
            .selected
            .iter()
            .filter(|path| {
                self.owner(path)
                    .and_then(|root| self.repositories[root].changes.get(*path))
                    .is_some_and(Change::conflict)
            })
            .cloned()
            .collect();
        if !conflicts.is_empty() {
            return Err(self.conflict_message(&conflicts));
        }
        let mut plan = BTreeMap::<PathBuf, BTreeSet<PathBuf>>::new();
        for path in &self.selected {
            if let Some(root) = self.owner(path) {
                let repo = &self.repositories[root];
                if repo.error.is_none() && repo.changes.get(path).is_some_and(Change::selectable) {
                    plan.entry(root.to_path_buf())
                        .or_default()
                        .insert(path.clone());
                }
            }
        }
        if plan.is_empty() {
            return Err(self
                .tr("Select files to commit", "请勾选要提交的文件")
                .into());
        }
        let message = self.message.trim().to_owned();
        if message.is_empty() {
            return Err(self.tr("Enter a commit message", "请输入提交说明").into());
        }
        let file_count: usize = plan.values().map(BTreeSet::len).sum();
        let title = format!(
            "{} · {} / {}",
            self.tr("Commit repositories / paths", "提交仓库 / 路径"),
            plan.len(),
            file_count
        );
        if !self.confirmed(&title)? {
            return Ok(());
        }
        let total = plan.len();
        let draft = self.message.clone();
        let written = message.clone();
        self.start_job(
            self.tr("Committing", "正在提交"),
            move |worker| {
                let mut result = CommitResult::default();
                // Validate every selected repo before any add or commit can have side effects.
                let preflight = plan
                    .into_iter()
                    .map(|(root, selected)| {
                        let changes = current_status(worker, &root)?;
                        result.conflicts.extend(
                            changes
                                .iter()
                                .filter(|change| {
                                    change.conflict()
                                        && selected.iter().any(|path| change.path.starts_with(path))
                                })
                                .map(|change| change.path.clone()),
                        );
                        Ok((root, selected, changes))
                    })
                    .collect::<Result<Vec<_>, String>>();
                match preflight {
                    Ok(plan) if result.conflicts.is_empty() => {
                        for (root, selected, changes) in plan {
                            if worker.cancelled() {
                                break;
                            }
                            if let Err(error) =
                                commit_repository(worker, &root, &selected, &changes, &written)
                            {
                                if !worker.cancelled() {
                                    result.error = Some(format!(
                                        "SVN commit {}/{total} · {} · {error}",
                                        result.count,
                                        root.display()
                                    ));
                                }
                                break;
                            }
                            result.count += 1;
                            result.committed.extend(selected);
                        }
                    }
                    Err(error) if !worker.cancelled() => result.error = Some(error),
                    _ => {}
                }
                result.cancelled = worker.cancelled();
                result
            },
            move |app, result| app.finish_commit(result, total, draft, message),
        )
    }

    fn conflict_message(&self, paths: &[PathBuf]) -> String {
        let paths = paths
            .iter()
            .take(4)
            .map(|path| {
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{} · {paths}",
            self.tr(
                "Resolve selected conflicts before committing",
                "请先解决勾选范围内的冲突，再提交"
            )
        )
    }

    fn finish_commit(
        &mut self,
        result: CommitResult,
        total: usize,
        draft: String,
        message: String,
    ) -> Result<(), String> {
        for path in result.committed {
            self.selected.remove(&path);
        }
        if result.count > 0 {
            self.preferences.messages.retain(|old| old != &message);
            self.preferences.messages.insert(0, message);
            self.preferences.messages.truncate(30);
            if let Err(error) = self.save_preferences() {
                self.notice(&error, true);
            }
        }
        if result.count == total && self.message == draft {
            self.message.clear();
            self.client.notify(
                "winc/setInput",
                json!({"page":"changes","id":"message","value":""}),
            );
        }
        self.refresh(true);
        if !result.conflicts.is_empty() {
            return Err(self.conflict_message(&result.conflicts));
        }
        if let Some(error) = result.error {
            return Err(error);
        }
        if !result.cancelled || result.count > 0 {
            self.notice(&format!("SVN commit · {}/{total}", result.count), false);
        }
        Ok(())
    }
}

fn current_status<W>(worker: &mut jobs::Worker<W>, root: &Path) -> Result<Vec<Change>, String> {
    let out = worker.run(
        Some(root),
        &args(
            &["status", "--xml", "--ignore-externals"],
            [svn::target(root)],
        ),
    )?;
    xml::status(out.text()?).map(|mut changes| {
        for change in &mut changes {
            if !change.path.is_absolute() {
                change.path = root.join(&change.path);
            }
        }
        changes
    })
}

fn commit_repository<W>(
    worker: &mut jobs::Worker<W>,
    root: &Path,
    selected: &BTreeSet<PathBuf>,
    changes: &[Change],
    message: &str,
) -> Result<(), String> {
    let untracked: BTreeSet<_> = changes
        .iter()
        .filter(|change| change.item == "unversioned" && selected.contains(&change.path))
        .map(|change| change.path.clone())
        .collect();
    let mut targets: BTreeSet<_> = changes
        .iter()
        .filter(|change| change.committable() && selected.contains(&change.path))
        .map(|change| change.path.clone())
        .collect();
    // If a previous attempt staged an ancestor, Subversion still requires
    // committing that parent to commit any selected added child.
    let parents: Vec<_> = changes
        .iter()
        .filter(|change| {
            change.item == "added"
                && targets
                    .iter()
                    .any(|target| target.starts_with(&change.path))
        })
        .map(|change| change.path.clone())
        .collect();
    targets.extend(parents);
    if !untracked.is_empty() {
        worker.run(
            Some(root),
            &args(
                &["add", "--parents"],
                untracked.iter().map(|path| svn::target(path)),
            ),
        )?;
        for change in current_status(worker, root)? {
            if change.item == "added"
                && untracked
                    .iter()
                    .any(|path| change.path.starts_with(path) || path.starts_with(&change.path))
            {
                targets.insert(change.path);
            }
        }
    }
    if targets.is_empty() {
        return Err("The selected paths no longer have any changes to commit".into());
    }
    worker.run(
        Some(root),
        &args(
            &["commit", "--depth", "empty", "--message", message],
            targets.iter().map(|path| svn::target(path)),
        ),
    )?;
    Ok(())
}
