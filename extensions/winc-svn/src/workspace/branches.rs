use super::*;
use std::time::SystemTime;

#[derive(Default)]
pub(super) struct BranchCache {
    stamp: [Option<SystemTime>; 2],
    info: Option<xml::Info>,
}

impl BranchCache {
    pub fn refresh(&mut self, runner: &mut Runner, root: &Path) {
        let stamp = ["wc.db", "wc.db-wal"].map(|file| {
            std::fs::metadata(root.join(".svn").join(file))
                .ok()?
                .modified()
                .ok()
        });
        if self.info.is_some() && self.stamp == stamp {
            return;
        }
        self.info = runner
            .run(
                Some(root),
                &args(&["info", "--xml"], [svn::target(root)]),
                &Auth::default(),
            )
            .text()
            .ok()
            .and_then(|text| xml::info(text).ok());
        self.stamp = stamp;
    }

    pub fn label(&self) -> Option<String> {
        self.info.as_ref().and_then(branch_label)
    }

    pub fn info(&self) -> Option<&xml::Info> {
        self.info.as_ref()
    }
}

fn branch_label(info: &xml::Info) -> Option<String> {
    let relative = svn::relative_url(&info.repository, &info.url).unwrap_or(&info.url);
    if relative.is_empty() {
        return None;
    }
    let mut parts = relative.split('/');
    while let Some(part) = parts.next() {
        match part {
            "trunk" => return Some("trunk".into()),
            area @ ("branches" | "tags") => {
                if let Some(name) = parts.next() {
                    return Some(format!("{area}/{}", svn::decode_url(name)));
                }
            }
            _ => {}
        }
    }
    Some(svn::decode_url(relative))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_root_has_no_branch_label() {
        let mut info = xml::Info {
            url: "file:///repo".into(),
            repository: "file:///repo".into(),
            uuid: "x".into(),
            revision: 1,
            file: false,
        };
        for (path, label) in [
            ("", None),
            ("/", None),
            ("/trunk", Some("trunk")),
            (
                "/project/branches/next%20release/src",
                Some("branches/next release"),
            ),
            ("/tags/v2", Some("tags/v2")),
            ("/custom/path", Some("custom/path")),
        ] {
            info.url = format!("{}{path}", info.repository);
            assert_eq!(branch_label(&info).as_deref(), label);
        }
    }

    #[test]
    fn branch_card_identifies_the_pending_repository_and_uses_localized_actions() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        assert!(app.branch_bar().is_none());
        let root = Path::new("team-a").join("api");
        let other = Path::new("team-b").join("api");
        for path in [&root, &other] {
            app.repositories.insert(path.clone(), Repository::default());
        }
        app.pick = Some(other);
        let info = xml::Info {
            url: "file:///repo/trunk".into(),
            repository: "file:///repo".into(),
            uuid: "repo".into(),
            revision: 1,
            file: false,
        };
        for (pending, chinese, title, summary, label, icon) in [
            (
                Pending::Choose {
                    operation: Operation::Switch,
                    root: root.clone(),
                    info: info.clone(),
                    candidates: Vec::new(),
                },
                false,
                "Switch branch / tag",
                None,
                "Choose…",
                "winc:git-branch",
            ),
            (
                Pending::Preview {
                    plan: MergePlan {
                        root: root.clone(),
                        source: "file:///repo/branches/test".into(),
                        changes: None,
                        target: info,
                    },
                    summary: "1 个冲突".into(),
                },
                true,
                "合并预演已就绪",
                Some("1 个冲突"),
                "确认合并…",
                "winc:diff",
            ),
            (
                Pending::SwitchAfterCopy {
                    root: root.clone(),
                    url: "file:///repo/branches/created".into(),
                },
                true,
                "分支或标签已创建",
                None,
                "立即切换…",
                "winc:sync",
            ),
        ] {
            app.pending_branch = Some(pending);
            app.chinese = chinese;
            let card = app.branch_bar().unwrap();
            assert_eq!(card["style"], "card");
            assert_eq!(card["gap"], 6);
            let children = card["children"].as_array().unwrap();
            assert_eq!(children[0]["text"], format!("{} · {title}", root.display()));
            assert_eq!(children.len(), 2 + usize::from(summary.is_some()));
            if let Some(summary) = summary {
                assert_eq!(
                    children[1],
                    json!({"type":"text","muted":true,"text":summary})
                );
            }
            assert_eq!(
                children.last().unwrap(),
                &json!({"type":"box","direction":"row","center":true,"gap":6,"children":[
                    {"type":"button","id":"branch-continue","text":label,"icon":icon,"primary":true},
                    {"type":"button","id":"branch-dismiss","text":if chinese { "取消" } else { "Cancel" }}
                ]})
            );
        }
    }

    #[test]
    fn branch_card_is_a_fallback_for_elapsed_grants_and_picker_errors() {
        for elapsed in [Duration::ZERO, Duration::from_secs(4)] {
            let log = tempfile::NamedTempFile::new().unwrap();
            let mut output = std::io::BufReader::new(log.reopen().unwrap());
            let (reply, input) = std::sync::mpsc::channel();
            let mut app = Workspace::new(Client::new(log.reopen().unwrap(), input));
            app.open.insert("changes".into());
            let root = PathBuf::from("copy");
            app.repositories.insert(root.clone(), Repository::default());
            let pending = Pending::SwitchAfterCopy {
                root,
                url: "file:///repo/branches/created".into(),
            };
            reply
                .send(json!({"id":1,"error":{"message":"Picker unavailable"}}))
                .unwrap();
            let result = app.branch_pending(pending, Instant::now() - elapsed);

            let mut next = || crate::protocol::read(&mut output).unwrap();
            if elapsed.is_zero() {
                assert_eq!(result.unwrap_err(), "Picker unavailable");
                assert_eq!(next().unwrap()["method"], "winc/showPick");
            } else {
                result.unwrap();
            }
            let frame = next().unwrap();
            assert_eq!(frame["method"], "winc/render");
            let card = app.branch_bar().unwrap();
            assert!(frame["params"]["nodes"].as_array().unwrap().contains(&card));
            if !elapsed.is_zero() {
                let notice = next().unwrap();
                assert_eq!(notice["method"], "winc/notify");
                assert_eq!(
                    notice["params"]["message"],
                    "Continue the branch operation from the SVN sidebar"
                );
            }
            assert!(next().is_none());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Switch,
    Copy,
    Merge,
}

impl Operation {
    pub fn title<W: Write + 'static>(self, app: &Workspace<W>) -> &'static str {
        match self {
            Self::Switch => app.tr("Switch branch / tag", "切换分支 / 标签"),
            Self::Copy => app.tr("Create branch / tag", "创建分支 / 标签"),
            Self::Merge => app.tr("Merge branch", "合并分支"),
        }
    }
}

pub(super) enum Pending {
    Choose {
        operation: Operation,
        root: PathBuf,
        info: xml::Info,
        candidates: Vec<(String, String)>,
    },
    Preview {
        plan: MergePlan,
        summary: String,
    },
    SwitchAfterCopy {
        root: PathBuf,
        url: String,
    },
}

pub(super) struct MergePlan {
    root: PathBuf,
    source: String,
    changes: Option<String>,
    target: xml::Info,
}

impl MergePlan {
    fn command(&self, preview: bool) -> Vec<String> {
        let mut options = vec!["merge", "--accept", "postpone"];
        if preview {
            options.push("--dry-run");
        }
        if let Some(changes) = &self.changes {
            options.extend(["-c", changes]);
        }
        args(&options, [self.source.clone(), svn::target(&self.root)])
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn branch_action(
        &mut self,
        operation: Operation,
        root: PathBuf,
    ) -> Result<(), String> {
        if !self.repositories.contains_key(&root) {
            return Ok(());
        }
        self.pending_branch = None;
        let started = Instant::now();
        self.start_job(
            if operation == Operation::Copy {
                self.tr("Preparing branch creation", "正在准备创建分支")
            } else {
                self.tr("Loading branches", "正在加载分支列表")
            },
            move |worker| {
                let result = worker
                    .run(Some(&root), &args(&["info", "--xml"], [svn::target(&root)]))
                    .and_then(|out| xml::info(out.text()?))
                    .map(|info| {
                        let candidates = if operation == Operation::Copy {
                            Vec::new()
                        } else {
                            candidates(worker, &root, &info)
                        };
                        (info, candidates)
                    });
                (root, result, worker.cancelled())
            },
            move |app, (root, result, cancelled)| {
                if cancelled {
                    return Ok(());
                }
                let (info, candidates) = result?;
                app.branch_pending(
                    Pending::Choose {
                        operation,
                        root,
                        info,
                        candidates,
                    },
                    started,
                )
            },
        )
    }

    fn branch_pending(&mut self, pending: Pending, started: Instant) -> Result<(), String> {
        // The host's UI grant may expire during a network request.
        if started.elapsed() < Duration::from_secs(4) {
            return self.run_branch_step(pending);
        }
        self.defer_branch_step(pending);
        Ok(())
    }

    fn defer_branch_step(&mut self, pending: Pending) {
        self.pending_branch = Some(pending);
        self.render();
        self.notice(
            self.tr(
                "Continue the branch operation from the SVN sidebar",
                "请在 SVN 侧栏继续分支操作",
            ),
            false,
        );
    }

    pub(super) fn branch_bar(&self) -> Option<Value> {
        let pending = self.pending_branch.as_ref()?;
        let (root, title, label, icon, summary) = match pending {
            Pending::Choose {
                operation, root, ..
            } => (
                root,
                operation.title(self),
                self.tr("Choose…", "选择…"),
                "winc:git-branch",
                None,
            ),
            Pending::Preview { plan, summary } => (
                &plan.root,
                ui::localized_text(self.chinese, "branchMergePreviewReady"),
                self.tr("Review merge…", "确认合并…"),
                "winc:diff",
                Some(summary),
            ),
            Pending::SwitchAfterCopy { root, .. } => (
                root,
                self.tr("Branch or tag created", "分支或标签已创建"),
                self.tr("Switch…", "立即切换…"),
                "winc:sync",
                None,
            ),
        };
        let names = ui::short_repo_names(self.repositories.keys().map(PathBuf::as_path));
        let name = names
            .get(root.as_path())
            .cloned()
            .unwrap_or_else(|| ui::name(root));
        let mut children = vec![json!({"type":"text","text":format!("{name} · {title}")})];
        if let Some(summary) = summary {
            children.push(json!({"type":"text","muted":true,"text":summary}));
        }
        children.push(json!({"type":"box","direction":"row","center":true,"gap":6,"children":[
            {"type":"button","id":"branch-continue","text":label,"icon":icon,"primary":true},
            {"type":"button","id":"branch-dismiss","text":ui::localized_text(self.chinese,"branchCancel")}
        ]}));
        Some(
            json!({"type":"box","id":"svn-branch-step","style":"card","gap":6,"children":children}),
        )
    }

    pub(super) fn resume_branch(&mut self) -> Result<(), String> {
        let Some(pending) = self.pending_branch.take() else {
            return Ok(());
        };
        self.render();
        self.run_branch_step(pending)
    }

    fn run_branch_step(&mut self, pending: Pending) -> Result<(), String> {
        let response = match &pending {
            Pending::Choose {
                operation,
                candidates,
                ..
            } if *operation != Operation::Copy => self.client.pick_with_error(
                operation.title(self),
                std::iter::once(self.tr("Enter URL manually…", "手动输入仓库地址…"))
                    .chain(candidates.iter().map(|(label, _)| label.as_str())),
            ),
            Pending::Choose { operation, .. } => self.client.pick_with_error(
                operation.title(self),
                [
                    self.tr("Branch under branches/", "创建分支（branches/）"),
                    self.tr("Tag under tags/", "创建标签（tags/）"),
                    self.tr("Custom URL…", "自定义仓库地址…"),
                ],
            ),
            Pending::Preview { summary, .. } => self.client.pick_with_error(
                self.tr("Apply SVN merge?", "确认执行 SVN 合并？"),
                [
                    self.tr("Cancel", "取消").into(),
                    format!("{} · {summary}", self.tr("Apply merge", "执行合并")),
                    self.tr("View full SVN output", "查看完整 SVN 输出").into(),
                ],
            ),
            Pending::SwitchAfterCopy { .. } => self.client.pick_with_error(
                self.tr("Branch or tag created", "分支或标签已创建"),
                [
                    self.tr("Keep current working copy", "保持当前工作副本"),
                    self.tr("Switch now", "立即切换"),
                ],
            ),
        };
        let index = match response {
            Ok(value) => value,
            Err(error) if error.is_no_interaction() => {
                self.defer_branch_step(pending);
                return Ok(());
            }
            Err(error) => {
                self.pending_branch = Some(pending);
                self.render();
                return Err(error.message);
            }
        };
        let Some(index) = index else {
            self.render();
            return Ok(());
        };
        let result = (|| match pending {
            Pending::Choose {
                operation: Operation::Copy,
                root,
                info,
                ..
            } => self.copy_branch(root, info, index),
            Pending::Choose {
                operation,
                root,
                info,
                candidates,
            } => {
                let url = if index == 0 {
                    self.prompt_url(&info.url)?
                } else {
                    candidates.get(index - 1).map(|(_, url)| url.clone())
                };
                if let Some(url) = url {
                    match operation {
                        Operation::Switch => self.switch_branch(root, url),
                        Operation::Merge => self.preview_merge(root, info, url),
                        Operation::Copy => unreachable!(),
                    }
                } else {
                    Ok(())
                }
            }
            Pending::Preview { plan, summary } if index == 2 => {
                self.pending_branch = Some(Pending::Preview { plan, summary });
                self.output_page = 0;
                self.output_revision = None;
                self.open_page("output")
            }
            Pending::Preview { plan, .. } if index == 1 => self.apply_merge(plan),
            Pending::SwitchAfterCopy { root, url } if index == 1 => self.switch_branch(root, url),
            _ => Ok(()),
        })();
        self.render();
        result
    }

    fn prompt_url(&mut self, default: &str) -> Result<Option<String>, String> {
        let value = self.client.input(
            self.tr("Enter repository URL", "输入仓库地址"),
            self.tr("Repository URL", "仓库地址"),
            self.tr(
                "e.g. https://svn.example.com/repo/trunk",
                "例如 https://svn.example.com/repo/trunk",
            ),
            default,
        )?;
        value
            .map(|text| {
                let url = text.trim();
                if valid_url(url) {
                    Ok(url.into())
                } else {
                    Err(self
                        .tr(
                            "Enter an SVN URL without credentials",
                            "请输入不含用户名或密码的 SVN 仓库地址",
                        )
                        .into())
                }
            })
            .transpose()
    }

    fn switch_branch(&mut self, root: PathBuf, url: String) -> Result<(), String> {
        if !self.repositories.contains_key(&root) {
            return Ok(());
        }
        // Include changes written since the repository row was drawn.
        let status = self.runner.run(
            Some(&root),
            &args(
                &["status", "--xml", "--ignore-externals"],
                [svn::target(&root)],
            ),
            &Auth::default(),
        );
        let modified = xml::status(status.text()?)?
            .iter()
            .any(|change| change.item != "external")
            || self
                .documents
                .values()
                .any(|doc| doc.modified && doc.path.starts_with(&root));
        if modified {
            let text = |key| ui::localized_text(self.chinese, key);
            let detail = format!(
                "{}\n{url}\n\n{}",
                root.display(),
                text("confirmSwitchImpact")
            );
            if !self.confirmed(
                text("confirmSwitchDirty"),
                &detail,
                text("confirmSwitch"),
                false,
            )? {
                return Ok(());
            }
        }
        let command = args(
            &["switch", "--accept", "postpone"],
            [svn::peg(&url), svn::target(&root)],
        );
        self.start_job(
            self.tr("Switching branch", "正在切换分支"),
            move |worker| {
                let result = worker.run(Some(&root), &command);
                (root, result, worker.cancelled())
            },
            |app, (root, result, cancelled)| {
                if let Some(repo) = app.repositories.get_mut(&root) {
                    repo.branch = BranchCache::default();
                    if result.is_ok() {
                        repo.incoming.clear();
                    }
                }
                app.incoming_diff = None;
                app.refresh(true);
                if cancelled {
                    return Ok(());
                }
                result?;
                app.notice(app.tr("Working copy switched", "工作副本已切换"), false);
                app.refresh_switched_history(&root)
            },
        )
    }

    fn copy_branch(&mut self, root: PathBuf, info: xml::Info, index: usize) -> Result<(), String> {
        let url = if index < 2 {
            let area = ["branches", "tags"][index];
            let (title, label, placeholder) = if index == 0 {
                (
                    self.tr("Name the new branch", "为新分支命名"),
                    self.tr("Branch name", "分支名称"),
                    self.tr("e.g. feature-login", "例如 feature-login"),
                )
            } else {
                (
                    self.tr("Name the new tag", "为新标签命名"),
                    self.tr("Tag name", "标签名称"),
                    self.tr("e.g. v1.2.0", "例如 v1.2.0"),
                )
            };
            let Some(label) = self.client.input(title, label, placeholder, "")? else {
                return Ok(());
            };
            let label = label.trim();
            if label.is_empty()
                || matches!(label, "." | "..")
                || label.contains(['/', '\\'])
                || label.chars().any(char::is_control)
            {
                return Err(self
                    .tr(
                        "Enter a single branch or tag name",
                        "请输入单个分支或标签名称",
                    )
                    .into());
            }
            svn::url_path(&info.repository, &format!("/{area}/{label}"))
        } else {
            let Some(url) = self.prompt_url(&info.repository)? else {
                return Ok(());
            };
            url
        };
        let Some(message) = self.client.input(
            self.tr("Describe this change", "填写提交说明"),
            self.tr("Commit message", "提交说明"),
            self.tr(
                "Briefly explain why you are creating it",
                "简要说明创建原因",
            ),
            "",
        )?
        else {
            return Ok(());
        };
        if message.trim().is_empty() {
            return Err(self.tr("Enter a commit message", "请输入提交说明").into());
        }
        let command = args(
            &["copy", "--parents", "--message", &message],
            [format!("{}@HEAD", info.url), svn::peg(&url)],
        );
        let started = Instant::now();
        let already_exists = self.tr(
            "The destination already exists. Choose a new branch or tag URL.",
            "目标地址已存在，请为分支或标签选择新地址。",
        );
        self.start_job(
            self.tr("Creating branch or tag", "正在创建分支或标签"),
            move |worker| {
                let result = worker.run(
                    Some(&root),
                    &args(&["info", "--xml", "-r", "HEAD"], [format!("{url}@HEAD")]),
                );
                let result = match result {
                    Ok(_) => Err(already_exists.into()),
                    Err(error)
                        if ["W170000", "E170000", "W160013", "E160013"]
                            .iter()
                            .any(|code| error.contains(code)) =>
                    {
                        worker.run(Some(&root), &command)
                    }
                    Err(error) => Err(error),
                };
                (root, url, result, worker.cancelled())
            },
            move |app, (root, url, result, cancelled)| {
                if cancelled {
                    return Ok(());
                }
                result?;
                app.branch_pending(Pending::SwitchAfterCopy { root, url }, started)
            },
        )
    }

    fn preview_merge(
        &mut self,
        root: PathBuf,
        target: xml::Info,
        source: String,
    ) -> Result<(), String> {
        if target.url.trim_end_matches('/') == source.trim_end_matches('/') {
            return Err(self
                .tr("Choose a different source branch", "请选择其他源分支")
                .into());
        }
        let mode = self.client.pick(
            self.tr("Choose revisions to merge", "选择要合并的修订"),
            [
                self.tr("All eligible revisions", "合并全部未合入修订"),
                self.tr("Specify revisions…", "指定修订号…"),
            ],
        )?;
        let changes = match mode {
            Some(0) => None,
            Some(1) => {
                let Some(text) = self.client.input(
                    self.tr("Revisions to merge", "要合并的修订"),
                    self.tr("Revisions", "修订号"),
                    self.tr("e.g. 123,125 or 120-125", "例如 123,125 或 120-125"),
                    "",
                )?
                else {
                    return Ok(());
                };
                Some(merge_revisions(&text).ok_or_else(|| {
                    self.tr(
                        "Enter revision numbers greater than zero, or ranges like 120-125",
                        "请输入大于 0 的修订号，或像 120-125 这样的范围",
                    )
                    .to_owned()
                })?)
            }
            _ => return Ok(()),
        };
        let started = Instant::now();
        self.start_job(
            self.tr("Previewing merge", "正在预览合并"),
            move |worker| {
                let result = (|| {
                    let head = format!("{source}@HEAD");
                    let resolved =
                        worker.run(Some(&root), &args(&["info", "--xml", "-r", "HEAD"], [head]))?;
                    let resolved = xml::info(resolved.text()?)?;
                    let plan = MergePlan {
                        root,
                        source: format!("{}@{}", resolved.url, resolved.revision),
                        changes,
                        target,
                    };
                    let preview = worker.run(Some(&plan.root), &plan.command(true))?;
                    let (paths, conflicts) = preview_summary(preview.text()?);
                    Ok::<_, String>((plan, paths, conflicts))
                })();
                (result, worker.cancelled())
            },
            move |app, (result, cancelled)| {
                if cancelled {
                    return Ok(());
                }
                let (plan, paths, conflicts) = result?;
                let summary = if app.chinese {
                    format!("预计影响 {paths} 项，{conflicts} 项冲突")
                } else {
                    let path_suffix = if paths == 1 { "path" } else { "paths" };
                    let conflict_suffix = if conflicts == 1 {
                        "conflict"
                    } else {
                        "conflicts"
                    };
                    format!("{paths} affected {path_suffix}, {conflicts} {conflict_suffix}")
                };
                app.branch_pending(Pending::Preview { plan, summary }, started)
            },
        )
    }

    fn apply_merge(&mut self, plan: MergePlan) -> Result<(), String> {
        let root = plan.root.clone();
        self.start_job(
            self.tr("Merging branches", "正在合并分支"),
            move |worker| {
                let result = (|| {
                    let command = args(&["info", "--xml"], [svn::target(&root)]);
                    let current = worker.run(Some(&root), &command)?;
                    if xml::info(current.text()?)? != plan.target {
                        return Ok(false);
                    }
                    worker.run(Some(&root), &plan.command(false)).map(|_| true)
                })();
                (result, worker.cancelled())
            },
            |app, (result, cancelled)| {
                app.refresh(false);
                if cancelled {
                    return Ok(());
                }
                if !result? {
                    return Err(app.tr(
                        "The working copy changed since the preview. Run the merge preview again.",
                        "预览后工作副本发生了变化，请重新预览合并。",
                    ).into());
                }
                app.notice(
                    app.tr(
                        "Changes merged. Review the working copy before committing.",
                        "已合并改动，请在提交前检查工作副本。",
                    ),
                    false,
                );
                Ok(())
            },
        )
    }
}

fn candidates<W>(
    worker: &mut jobs::Worker<W>,
    root: &Path,
    info: &xml::Info,
) -> Vec<(String, String)> {
    let list = |worker: &mut jobs::Worker<W>, url: &str| {
        worker
            .run(Some(root), &args(&["ls", "--xml"], [format!("{url}@HEAD")]))
            .and_then(|out| xml::directories(out.text()?))
            .unwrap_or_default()
    };
    let base = &info.repository;
    let entries = list(worker, base);
    let mut choices = BTreeMap::new();
    if entries.iter().any(|name| name == "trunk") {
        choices.insert("trunk".to_owned(), svn::url_path(base, "/trunk"));
    }
    for area in ["branches", "tags"] {
        if entries.iter().any(|name| name == area) {
            let parent = svn::url_path(base, &format!("/{area}"));
            for entry in list(worker, &parent) {
                choices.insert(
                    format!("{area}/{entry}"),
                    svn::url_path(&parent, &format!("/{entry}")),
                );
            }
        }
    }
    // The host accepts at most 1000 pick rows, including the manual URL option.
    choices
        .into_iter()
        .filter(|(_, url)| url != &info.url)
        .take(999)
        .collect()
}

fn valid_url(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, tail)| {
        let authority = tail.split('/').next().unwrap_or_default();
        matches!(scheme, "http" | "https" | "svn" | "file")
            && !tail.is_empty()
            && (scheme == "file" || !authority.is_empty())
            && !authority.contains('@')
            && !url.chars().any(char::is_control)
    })
}

fn merge_revisions(text: &str) -> Option<String> {
    let number = |part: &str| part.trim().parse::<u64>().ok().filter(|&n| n > 0);
    text.split(',')
        .map(|part| {
            if let Some((from, to)) = part.trim().split_once('-') {
                let (from, to) = (number(from)?, number(to)?);
                (from <= to).then(|| format!("{from}-{to}"))
            } else {
                number(part).map(|n| n.to_string())
            }
        })
        .collect::<Option<Vec<_>>>()
        .map(|items| items.join(","))
}

fn preview_summary(output: &str) -> (usize, usize) {
    let mut paths = BTreeMap::new();
    for line in output.lines() {
        if let Some((flags, path)) = line.get(..4).zip(line.get(5..))
            && !path.trim().is_empty()
            && flags
                .bytes()
                .all(|ch| matches!(ch, b' ' | b'A' | b'D' | b'U' | b'G' | b'C' | b'R' | b'E'))
            && !flags.trim().is_empty()
        {
            *paths.entry(path.trim()).or_insert(false) |= flags.contains('C');
        }
    }
    (
        paths.len(),
        paths.values().filter(|&&conflict| conflict).count(),
    )
}
