use super::*;

#[derive(Default)]
struct CommitResult {
    committed: Vec<PathBuf>,
    count: usize,
    error: Option<(PathBuf, String)>,
    conflicts: Vec<PathBuf>,
    cancelled: bool,
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn commit(&mut self) -> Result<(), String> {
        if self.generation.is_some() {
            return Err(ui::localized_text(self.chinese, "commitGenerationBusy").into());
        }
        self.require_idle()?;
        let plan = self.commit_selection()?;
        let message = self.message.trim().to_owned();
        if message.is_empty() {
            return Err(self.tr("Enter a commit message", "请输入提交说明").into());
        }
        let file_count: usize = plan.values().map(BTreeSet::len).sum();
        let text = |key| ui::localized_text(self.chinese, key);
        let title = text("confirmCommitChanges");
        let label = text("confirmCommit");
        let repositories = plan
            .keys()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let detail = format!(
            "{} {}\n{} {}\n\n{repositories}\n\n{message}",
            text("confirmRepositories"),
            plan.len(),
            text("confirmSelectedPaths"),
            file_count
        );
        if !self.confirmed(title, &detail, label, false)? {
            return Ok(());
        }
        let total = plan.len();
        let draft = self.message.clone();
        let written = message.clone();
        self.start_job(
            self.tr("Committing", "正在提交"),
            move |worker| {
                let mut result = CommitResult::default();
                // Validate every selected repo before staging or committing changes.
                let preflight = plan
                    .into_iter()
                    .map(|(root, selected)| {
                        let changes =
                            current_status(worker, &root).map_err(|error| (root.clone(), error))?;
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
                    .collect::<Result<Vec<_>, _>>();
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
                                    result.error = Some((root, error));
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

    pub(super) fn commit_selection(&self) -> Result<BTreeMap<PathBuf, BTreeSet<PathBuf>>, String> {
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
        Ok(plan)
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
                self.report_error(&error);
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
        if let Some((root, error)) = result.error {
            let failure = self.svn_operation_failure("svnCommitFailed", &error);
            let summary = if result.count == 0 {
                failure
            } else {
                let committed = self.commit_summary(result.count, total);
                if self.chinese {
                    format!("{committed}。{failure}")
                } else {
                    format!("{committed}. {failure}")
                }
            };
            self.runner
                .record(format!("{summary}\n{}: {error}", root.display()));
            return Err(summary);
        }
        if !result.cancelled || result.count > 0 {
            self.notice(&self.commit_summary(result.count, total), false);
        }
        Ok(())
    }

    fn commit_summary(&self, count: usize, total: usize) -> String {
        match (self.chinese, count == total, count) {
            (true, true, 1) => "SVN 已提交".into(),
            (false, true, 1) => "Committed to SVN".into(),
            (true, true, _) => format!("已提交 {count} 个仓库"),
            (false, true, _) => format!("Committed {count} repositories"),
            (true, false, _) => format!("已提交 {count}/{total} 个仓库"),
            (false, false, _) => format!("Committed {count}/{total} repositories"),
        }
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
    let missing: BTreeSet<_> = changes
        .iter()
        .filter(|change| change.item == "missing" && selected.contains(&change.path))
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
    }
    if !missing.is_empty() {
        // SVN deletes an explicitly selected directory recursively. Only skip
        // descendants when their missing ancestor was also selected.
        let outermost = missing.iter().filter(|path| {
            !path
                .ancestors()
                .skip(1)
                .any(|parent| missing.contains(parent))
        });
        worker.run(
            Some(root),
            // Keep files that reappear between the preflight and this command.
            &args(
                &["delete", "--keep-local"],
                outermost.map(|path| svn::target(path)),
            ),
        )?;
    }
    if !untracked.is_empty() || !missing.is_empty() {
        for change in current_status(worker, root)? {
            if (change.item == "added"
                && untracked
                    .iter()
                    .any(|path| change.path.starts_with(path) || path.starts_with(&change.path)))
                || (change.item == "deleted" && missing.contains(&change.path))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_submission_is_blocked_in_both_generation_phases() {
        use std::io::{BufReader, Seek};

        for generation in [
            generate::Generation::Collecting,
            generate::Generation::Waiting {
                request: 1,
                expires: Instant::now() + Duration::from_secs(30),
                draft: "old draft".into(),
            },
        ] {
            let (_, input) = std::sync::mpsc::channel();
            let mut output = tempfile::tempfile().unwrap();
            let mut app = Workspace::new(Client::new(output.try_clone().unwrap(), input));
            app.generation = Some(generation);
            for chinese in [false, true] {
                app.chinese = chinese;
                app.event(json!({
                    "method":"winc/submit",
                    "params":{"page":"changes","id":"message","value":"old draft"}
                }));
                assert!(app.generation.is_some());
                assert!(app.job.is_none());
            }
            output.rewind().unwrap();
            let mut output = BufReader::new(output);
            for message in [
                "AI is generating the commit message. Wait for it to finish or stop generation before committing.",
                "AI 正在生成提交说明，请等待完成或停止生成后再提交。",
            ] {
                let notice = crate::protocol::read(&mut output).unwrap().unwrap();
                assert_eq!(notice["method"], "winc/notify");
                assert_eq!(notice["params"], json!({"message":message,"level":"error"}));
            }
            assert!(crate::protocol::read(&mut output).unwrap().is_none());
        }
    }

    #[test]
    fn commit_notifications_distinguish_single_multi_and_partial_success() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        for (count, total, english, chinese) in [
            (1, 1, "Committed to SVN", "SVN 已提交"),
            (2, 2, "Committed 2 repositories", "已提交 2 个仓库"),
            (1, 2, "Committed 1/2 repositories", "已提交 1/2 个仓库"),
        ] {
            app.chinese = false;
            assert_eq!(app.commit_summary(count, total), english);
            app.chinese = true;
            assert_eq!(app.commit_summary(count, total), chinese);
        }
    }
}
