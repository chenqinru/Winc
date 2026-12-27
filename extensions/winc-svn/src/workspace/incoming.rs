use super::{ui::name, *};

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
                        .collect();
                    if let Some(repo) = app.repositories.get_mut(&root) {
                        repo.incoming = incoming;
                    }
                }
                app.render_status();
                app.batch_summary("status -u", total, succeeded, failures, cancelled)
            },
        )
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
        let title = self.tr("Working copy", "工作副本");
        let local = if path.is_file() {
            json!({"title":title,"path":path})
        } else {
            json!({"title":title,"text":""})
        };
        self.client.call(
            "winc/showDiff",
            json!({"title":name(path),"left":local,
            "right":{"title":self.tr("Remote HEAD","远端 HEAD"),"text":remote}}),
        )?;
        Ok(())
    }
}

fn fetch_head<W>(worker: &mut jobs::Worker<W>, root: &Path, path: &Path) -> Result<String, String> {
    let source = path
        .ancestors()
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
        .ok_or("Unable to find the SVN URL for this path")?;
    let output = worker.run(
        Some(root),
        &args(&["cat", "-r", "HEAD"], [format!("{source}@HEAD")]),
    )?;
    output.text().map(str::to_owned)
}
