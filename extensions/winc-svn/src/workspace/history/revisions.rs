use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

const PATCH_PAGE_BYTES: usize = 60_000;

#[derive(Clone)]
pub(super) struct Revision {
    root: PathBuf,
    info: xml::Info,
    number: u64,
}

impl From<&Entry> for Revision {
    fn from(entry: &Entry) -> Self {
        Self {
            root: entry.root.clone(),
            info: entry.info.clone(),
            number: entry.commit.revision,
        }
    }
}

impl Revision {
    fn compare_with(&self, entry: &Entry) -> bool {
        self.info.uuid == entry.info.uuid && self.number != entry.commit.revision
    }
}

#[derive(Clone)]
struct Snapshot {
    url: String,
    number: u64,
}

pub(super) struct Comparison {
    index: usize,
    root: PathBuf,
    base: Snapshot,
    target: Snapshot,
    changes: Vec<xml::LogChange>,
    ready: Option<(usize, Value)>,
}

pub(super) enum Extra {
    Compare(Comparison),
    Patch {
        index: usize,
        text: String,
        page: usize,
    },
}

impl Extra {
    pub(super) fn index(&self) -> usize {
        match self {
            Self::Compare(compared) => compared.index,
            Self::Patch { index, .. } => *index,
        }
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn revision_menu(&self, entry: &Entry) -> Vec<Value> {
        let mut menu = vec![
            json!({"id":"log-base","title":self.tr("Set as comparison base","设为对比基准"),
            "icon":"winc:git-commit"}),
        ];
        if let Some(base) = &self.history.base
            && base.compare_with(entry)
        {
            let title = format!(
                "{} r{}",
                self.tr("Compare with base", "与基准对比"),
                base.number
            );
            menu.push(json!({"id":"log-compare","title":title,"icon":"winc:diff"}));
        }
        menu.push(json!({"id":"log-patch","title":self.tr("View commit patch","查看提交补丁"),"icon":"winc:file-code"}));
        menu
    }

    pub(super) fn revision_action(&mut self, item: &str, action: &str) -> Result<(), String> {
        let Some(index) = item
            .strip_prefix("rev:")
            .and_then(|suffix| suffix.parse::<usize>().ok())
            .filter(|at| *at < self.history.entries.len())
        else {
            return Ok(());
        };
        let entry = &self.history.entries[index];
        let target = Revision::from(entry);
        match action {
            "log-base" => {
                self.history.base = Some(target);
                self.render_history();
                Ok(())
            }
            "log-patch" => self.start_job(
                self.tr("SVN patch", "SVN 提交补丁"),
                move |worker| {
                    let rev = target.number.to_string();
                    let repository = format!("{}@{}", target.info.repository, target.number);
                    let command = args(&["diff", "--internal-diff", "-c", &rev], [repository]);
                    let result = worker
                        .run(Some(&target.root), &command)
                        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
                    (result, worker.cancelled())
                },
                move |app, (result, cancelled)| {
                    if !cancelled {
                        app.history.extra = Some(Extra::Patch {
                            index,
                            text: result?,
                            page: 0,
                        });
                        app.history.selected = Some(index);
                    }
                    Ok(())
                },
            ),
            "log-compare" => {
                let Some(base) = self
                    .history
                    .base
                    .clone()
                    .filter(|base| base.compare_with(entry))
                else {
                    return Ok(());
                };
                self.start_job(
                    self.tr("Comparing SVN revisions", "正在比较 SVN 修订"),
                    move |worker| {
                        let result = compare(worker, index, base, target);
                        (result, worker.cancelled())
                    },
                    move |app, (result, cancelled)| {
                        if !cancelled {
                            app.history.extra = Some(Extra::Compare(result?));
                            app.history.selected = Some(index);
                        }
                        Ok(())
                    },
                )
            }
            _ => {
                self.select_revision(Some(item));
                Ok(())
            }
        }
    }

    pub(super) fn revision_extra_nodes(&self, extra: &Extra) -> Vec<Value> {
        let close = || {
            icon_button(
                "log-back-detail",
                self.tr("Back to commit", "返回提交详情"),
                "winc:history",
                false,
            )
        };
        match extra {
            Extra::Compare(compare) => {
                let mut nodes = vec![
                    json!({"type":"heading","text":format!("r{} ↔ r{}",compare.base.number,compare.target.number)}),
                    close(),
                    json!({"type":"separator"}),
                ];
                if compare.changes.is_empty() {
                    nodes.push(json!({"type":"text","muted":true,"text":self.tr("No differences","没有差异")}));
                } else {
                    let items = compare.changes.iter().enumerate().map(|(at, file)| {
                        let mut row = change_row(format!("comparison:{at}"), file);
                        if file.path.is_empty() {
                            let url = &compare.base.url;
                            let name = svn::decode_url(url.rsplit('/').next().unwrap_or(url));
                            row["text"] = name.clone().into();
                            if file.file { row["file"] = name.into(); }
                        }
                        if file.file {
                            row["menu"] = json!([{"id":"log-compared-diff","title":self.tr("Open file diff","打开文件对比")}]);
                        }
                        row
                    }).collect::<Vec<_>>();
                    nodes.push(json!({"type":"tree","id":"log-comparison","items":items}));
                }
                nodes
            }
            Extra::Patch { index, text, page } => {
                let revision = self.history.entries[*index].commit.revision;
                let mut nodes = vec![
                    json!({"type":"heading","text":format!("{} · r{revision}",self.tr("Patch","提交补丁"))}),
                    close(),
                    json!({"type":"separator"}),
                ];
                if text.is_empty() {
                    nodes.push(json!({"type":"text","muted":true,"text":self.tr("This revision has no patch","此修订没有补丁内容")}));
                } else {
                    let count = text.len().div_ceil(PATCH_PAGE_BYTES);
                    if count > 1 {
                        nodes.push(json!({"type":"box","direction":"row","gap":4,"children":[
                            icon_button("log-patch-previous", self.tr("Previous patch page", "上一页补丁"), "winc:upload", *page == 0),
                            {"type":"text","text":format!("{} / {count}", page + 1),"muted":true},
                            icon_button("log-patch-next", self.tr("Next patch page", "下一页补丁"), "winc:download", page + 1 >= count)
                        ]}));
                    }
                    let start = text.floor_char_boundary(page * PATCH_PAGE_BYTES);
                    let end = text.floor_char_boundary((page + 1) * PATCH_PAGE_BYTES);
                    let mut remaining = &text[start..end];
                    while !remaining.is_empty() {
                        let max = remaining.floor_char_boundary(1900);
                        let split = if max < remaining.len() {
                            remaining[..max]
                                .rfind('\n')
                                .filter(|&at| at > 0)
                                .map_or(max, |at| at + 1)
                        } else {
                            max
                        };
                        let (section, rest) = remaining.split_at(split);
                        nodes.push(json!({"type":"code","language":"diff","text":section}));
                        remaining = rest;
                    }
                }
                nodes
            }
        }
    }

    pub(super) fn turn_patch_page(&mut self, forward: bool) {
        if let Some(Extra::Patch { page, text, .. }) = &mut self.history.extra {
            *page = if forward {
                (*page + 1).min(text.len().div_ceil(PATCH_PAGE_BYTES).saturating_sub(1))
            } else {
                page.saturating_sub(1)
            };
            self.render_history();
        }
    }

    pub(super) fn compare_file(&mut self, item: &str) -> Result<(), String> {
        let Some(at) = item
            .strip_prefix("comparison:")
            .and_then(|suffix| suffix.parse::<usize>().ok())
        else {
            return Ok(());
        };
        let Some(Extra::Compare(compared)) = &mut self.history.extra else {
            return Ok(());
        };
        let Some(change) = compared.changes.get(at).filter(|file| file.file).cloned() else {
            return Ok(());
        };
        if let Some((_, params)) = compared.ready.take_if(|(ready, _)| *ready == at) {
            self.client.call("winc/showDiff", params)?;
            return Ok(());
        }
        let (base, target, root, index) = (
            compared.base.clone(),
            compared.target.clone(),
            compared.root.clone(),
            compared.index,
        );
        let clicked = Instant::now();
        self.start_job(
            self.tr("Reading SVN revisions", "正在读取 SVN 修订"),
            move |worker| {
                let result = (|| {
                    let left = if change.action == 'A' {
                        String::new()
                    } else {
                        cat(worker, &root, &base, &change.path)?
                    };
                    let right = if change.action == 'D' {
                        String::new()
                    } else {
                        cat(worker, &root, &target, &change.path)?
                    };
                    let file = if change.path.is_empty() {
                        svn::decode_url(base.url.rsplit('/').next().unwrap_or(&base.url))
                    } else {
                        change.path
                    };
                    Ok::<_, String>(
                        json!({"title":file,"left":{"title":format!("r{}",base.number),"text":left},
                    "right":{"title":format!("r{}",target.number),"text":right}}),
                    )
                })();
                (result, worker.cancelled())
            },
            move |app, (result, cancelled)| {
                if cancelled
                    || !matches!(&app.history.extra,Some(Extra::Compare(c)) if c.index==index)
                {
                    return Ok(());
                }
                let params = result?;
                if clicked.elapsed() < Duration::from_secs(4)
                    && app.client.call("winc/showDiff", params.clone()).is_ok()
                {
                    return Ok(());
                }
                if let Some(Extra::Compare(compared)) = &mut app.history.extra {
                    compared.ready = Some((at, params));
                }
                app.notice(
                    app.tr(
                        "Contents ready. Click the file again to open the diff.",
                        "修订内容已就绪，再点一次文件即可查看对比。",
                    ),
                    false,
                );
                Ok(())
            },
        )
    }
}

fn historical_url<W>(
    worker: &mut jobs::Worker<W>,
    revision: &Revision,
) -> Result<Snapshot, String> {
    let number = revision.number.to_string();
    let peg = if revision.info.file {
        revision.info.revision.to_string()
    } else {
        "HEAD".into()
    };
    let target = format!("{}@{peg}", revision.info.url);
    let spec = args(&["info", "--xml", "-r", &number], [target]);
    let output = worker.run(Some(&revision.root), &spec)?;
    let at = xml::info(output.text()?)?;
    Ok(Snapshot {
        url: at.url,
        number: revision.number,
    })
}

fn compare<W>(
    worker: &mut jobs::Worker<W>,
    index: usize,
    base: Revision,
    target: Revision,
) -> Result<Comparison, String> {
    let old = historical_url(worker, &base)?;
    let new = historical_url(worker, &target)?;
    let old_at = format!("{}@{}", old.url, old.number);
    let new_at = format!("{}@{}", new.url, new.number);
    let command = args(
        &[
            "diff",
            "--summarize",
            "--xml",
            "--old",
            &old_at,
            "--new",
            &new_at,
        ],
        [],
    );
    let out = worker.run(Some(&target.root), &command)?;
    let changes = xml::diff_summary(out.text()?)?
        .into_iter()
        .filter_map(|mut change| {
            let relative = svn::relative_url(&old.url, &change.path)
                .or_else(|| svn::relative_url(&new.url, &change.path))?;
            change.path = svn::decode_url(relative);
            Some(change)
        })
        .collect();
    Ok(Comparison {
        index,
        root: target.root,
        base: old,
        target: new,
        changes,
        ready: None,
    })
}

fn cat<W>(
    worker: &mut jobs::Worker<W>,
    root: &Path,
    snapshot: &Snapshot,
    path: &str,
) -> Result<String, String> {
    let url = if path.is_empty() {
        snapshot.url.clone()
    } else {
        svn::url_path(&snapshot.url, &format!("/{path}"))
    };
    let rev = snapshot.number.to_string();
    let output = worker.run(
        Some(root),
        &args(&["cat", "-r", &rev], [format!("{url}@{rev}")]),
    )?;
    output.text().map(str::to_owned)
}

pub(super) fn change_row(id: String, change: &xml::LogChange) -> Value {
    let (detail, text) = change.path.rsplit_once('/').unwrap_or(("", &change.path));
    let mut row = json!({"id":id,"text":text,"detail":detail,"tooltip":change.path,"mark":revision_mark(change.action)});
    if change.file {
        row["file"] = text.into();
    } else {
        row["icon"] = "winc:folder".into();
    }
    row
}

#[derive(Default)]
struct Directory {
    row: Option<Value>,
    files: Vec<Value>,
    folders: BTreeMap<String, Directory>,
}

pub(super) fn directory_tree(changes: &[xml::LogChange], rows: Vec<Value>) -> Vec<Value> {
    let mut root = Directory::default();
    for (change, mut row) in changes.iter().zip(rows) {
        let parts: Vec<_> = change
            .path
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let depth = parts.len().saturating_sub(usize::from(change.file));
        // Keep deep paths usable within the host tree depth limit.
        if depth >= 30 || parts.is_empty() {
            root.files.push(row);
            continue;
        }
        let mut folder = &mut root;
        for part in &parts[..depth] {
            folder = folder.folders.entry((*part).to_owned()).or_default();
        }
        row["detail"] = "".into();
        if change.file {
            folder.files.push(row);
        } else {
            folder.row = Some(row);
        }
    }
    fold_tree(root, "")
}

fn fold_tree(folder: Directory, prefix: &str) -> Vec<Value> {
    let mut rows: Vec<_> = folder
        .folders
        .into_iter()
        .map(|(name, mut child)| {
            let path = format!("{prefix}/{name}");
            let mut row = child.row.take().unwrap_or_else(|| {
                let mut hash = DefaultHasher::new();
                path.hash(&mut hash);
                let id = format!("directory:{:016x}", hash.finish());
                json!({"id":id,"text":name,"icon":"winc:folder","tooltip":path})
            });
            row["expanded"] = true.into();
            row["items"] = fold_tree(child, &path).into();
            row
        })
        .collect();
    rows.extend(folder.files);
    rows
}
