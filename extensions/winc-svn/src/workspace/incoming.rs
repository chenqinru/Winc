use super::{
    ui::{diff_side_title, name},
    *,
};

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn check_incoming(&mut self, roots: Vec<PathBuf>) -> Result<(), String> {
        if roots.is_empty() {
            return Ok(());
        }
        let total = roots.len();
        self.start_job(
            self.tr("Checking incoming changes", "正在检查远端更新"),
            move |worker| {
                let (mut updates, mut failures) = (Vec::new(), Vec::new());
                for root in roots {
                    if worker.cancelled() {
                        break;
                    }
                    let result = worker
                        .run(
                            Some(&root),
                            &args(
                                &["status", "-u", "--xml", "--ignore-externals"],
                                [svn::target(&root)],
                            ),
                        )
                        .and_then(|output| xml::incoming(output.text()?));
                    match result {
                        Ok(changes) => updates.push((root, changes)),
                        Err(error) if !worker.cancelled() => failures.push((root, error)),
                        Err(_) => break,
                    }
                }
                (updates, failures, worker.cancelled())
            },
            move |app, (updates, failures, cancelled)| {
                let succeeded = updates.len();
                let mut pending = 0;
                app.incoming_diff = None;
                for (root, changes) in updates {
                    let incoming = changes
                        .into_iter()
                        .map(|(path, kind)| {
                            (
                                if path.is_absolute() {
                                    path
                                } else {
                                    root.join(path)
                                },
                                kind,
                            )
                        })
                        .filter(|(path, _)| {
                            path.starts_with(&root) && app.owner(path) == Some(root.as_path())
                        })
                        .collect::<BTreeMap<_, _>>();
                    if let Some(repo) = app.repositories.get_mut(&root) {
                        pending += incoming.len();
                        repo.incoming = incoming;
                    }
                }
                app.render_status();
                let summary = app.incoming_summary(succeeded, total, pending);
                app.batch_summary(summary, succeeded, failures, cancelled)
            },
        )
    }

    fn incoming_summary(&self, checked: usize, total: usize, pending: usize) -> String {
        if checked == 0 {
            self.tr("Couldn't check for incoming changes", "未能检查远端更新")
                .into()
        } else if pending > 0 {
            match (self.chinese, pending) {
                (true, _) => format!("发现 {pending} 处远端更新"),
                (false, 1) => "Found 1 incoming change".into(),
                (false, _) => format!("Found {pending} incoming changes"),
            }
        } else if checked < total {
            self.tr(
                "No incoming changes in the repositories checked",
                "已检查的仓库没有待更新项",
            )
            .into()
        } else if checked == 1 {
            self.tr("Up to date", "已是最新").into()
        } else if self.chinese {
            format!("{checked} 个仓库均已是最新")
        } else {
            format!("All {checked} repositories are up to date")
        }
    }

    pub(super) fn show_incoming_diff(
        &mut self,
        root: PathBuf,
        path: PathBuf,
        kind: xml::Incoming,
    ) -> Result<(), String> {
        if path.is_dir()
            || self.repositories[&root]
                .incoming
                .keys()
                .any(|entry| entry != &path && entry.starts_with(&path))
        {
            return Err(self
                .tr(
                    "Choose a file to compare its contents",
                    "请选择文件查看内容差异",
                )
                .into());
        }
        if kind == xml::Incoming::Deleted {
            return self.open_incoming_diff(&path, "");
        }
        if let Some((_, text)) = self.incoming_diff.take_if(|(cached, _)| cached == &path) {
            return self.open_incoming_diff(&path, &text);
        }
        let clicked = Instant::now();
        self.start_job(
            self.tr("Reading remote file", "正在读取远端文件"),
            move |worker| {
                let result = fetch_head(worker, &root, &path);
                (path, result, worker.cancelled())
            },
            move |app, (path, result, cancelled)| {
                if cancelled {
                    return Ok(());
                }
                let text = result?;
                // Winc gives page clicks a short-lived, one-use grant to open editor tabs.
                // Slow fetches keep the snapshot ready for a fresh click on the same row.
                if clicked.elapsed() < Duration::from_secs(4)
                    && app.open_incoming_diff(&path, &text).is_ok()
                {
                    return Ok(());
                }
                app.incoming_diff = Some((path, text));
                app.notice(
                    app.tr(
                        "Remote content ready. Click the incoming file again to open the diff.",
                        "远端内容已就绪，再点一次该文件即可打开对比。",
                    ),
                    false,
                );
                Ok(())
            },
        )
    }

    fn open_incoming_diff(&mut self, path: &Path, remote: &str) -> Result<(), String> {
        let file_name = name(path);
        let local_title = self.tr("Working copy", "工作副本");
        let remote_title = self.tr("Remote HEAD", "远端 HEAD");
        let (left, right) = if path.is_file() {
            (
                json!({"title":local_title,"path":path}),
                json!({"title":remote_title,"text":remote}),
            )
        } else {
            (
                json!({"title":diff_side_title(local_title, &file_name),"text":""}),
                json!({"title":diff_side_title(remote_title, &file_name),"text":remote}),
            )
        };
        self.client.call(
            "winc/showDiff",
            json!({"title":file_name,"left":left,"right":right}),
        )?;
        Ok(())
    }
}

fn fetch_head<W>(worker: &mut jobs::Worker<W>, root: &Path, path: &Path) -> Result<String, String> {
    let source =
        working_copy_url(worker, root, path).ok_or("Unable to find the SVN URL for this path")?;
    let output = worker.run(
        Some(root),
        &args(&["cat", "-r", "HEAD"], [format!("{source}@HEAD")]),
    )?;
    output.text().map(str::to_owned)
}

pub(super) fn working_copy_url<W>(
    worker: &mut jobs::Worker<W>,
    root: &Path,
    path: &Path,
) -> Option<String> {
    path.ancestors()
        .take_while(|path| path.starts_with(root))
        .find_map(|base| {
            // Local info yields the proper URL for switched paths. New paths use the nearest versioned parent.
            let output = worker.runner.run(
                Some(root),
                &args(&["info", "--xml"], [svn::target(base)]),
                &Auth::default(),
            );
            let info = xml::info(output.text().ok()?).ok()?;
            let relative = path
                .strip_prefix(base)
                .ok()?
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            Some(if relative.is_empty() {
                info.url
            } else {
                svn::url_path(&info.url, &format!("/{relative}"))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_notifications_describe_only_what_was_checked() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        for (checked, total, pending, english, chinese) in [
            (1, 1, 0, "Up to date", "已是最新"),
            (
                2,
                2,
                0,
                "All 2 repositories are up to date",
                "2 个仓库均已是最新",
            ),
            (1, 1, 1, "Found 1 incoming change", "发现 1 处远端更新"),
            (2, 2, 3, "Found 3 incoming changes", "发现 3 处远端更新"),
            (
                1,
                2,
                0,
                "No incoming changes in the repositories checked",
                "已检查的仓库没有待更新项",
            ),
            (
                0,
                2,
                0,
                "Couldn't check for incoming changes",
                "未能检查远端更新",
            ),
        ] {
            app.chinese = false;
            assert_eq!(app.incoming_summary(checked, total, pending), english);
            app.chinese = true;
            assert_eq!(app.incoming_summary(checked, total, pending), chinese);
        }
    }
}
