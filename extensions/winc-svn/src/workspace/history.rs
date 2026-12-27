mod revisions;

use super::{
    ui::{icon_button, short_repo_names},
    *,
};
use chrono::{DateTime, Local};
use std::collections::VecDeque;

const PAGE_SIZE: usize = 40;

#[derive(Default)]
pub(super) struct History {
    target: Target,
    initialized: bool,
    streams: Vec<Stream>,
    entries: Vec<Entry>,
    selected: Option<usize>,
    filter: String,
    base: Option<revisions::Revision>,
    extra: Option<revisions::Extra>,
    tree_paths: bool,
}

impl History {
    pub(super) fn initialized(&self) -> bool {
        self.initialized
    }
    pub(super) fn has_more(&self) -> bool {
        self.streams
            .iter()
            .any(|stream| !stream.done || !stream.buffered.is_empty())
    }
    pub(super) fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_owned();
        if self.selected.is_some_and(|index| {
            !matches_filter(
                &self.entries[index].commit,
                &self.filter.trim().to_lowercase(),
            )
        }) {
            self.selected = None;
            self.extra = None;
        }
    }
}

#[derive(Clone, Default)]
pub(super) enum Target {
    #[default]
    All,
    Repository(PathBuf),
    Path(PathBuf),
    Revision(PathBuf, u64),
}

impl Target {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Path(path) | Self::Revision(path, _) => Some(path),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Size {
    width: f64,
    height: f64,
}

impl Size {
    pub(super) fn read(params: &Value) -> Self {
        Self {
            width: params["width"].as_f64().unwrap_or(0.0),
            height: params["height"].as_f64().unwrap_or(0.0),
        }
    }

    pub(super) fn split(self) -> bool {
        self.width >= 560.0
    }

    fn panel_height(self, has_path: bool) -> u64 {
        let header = if has_path { 76.0 } else { 40.0 };
        (self.height - header).max(40.0).floor() as u64
    }
}

#[derive(Clone)]
struct Stream {
    root: PathBuf,
    scope: PathBuf,
    info: xml::Info,
    end: Option<u64>,
    done: bool,
    buffered: VecDeque<xml::LogEntry>,
}

#[derive(Clone)]
struct Entry {
    root: PathBuf,
    scope: PathBuf,
    info: xml::Info,
    commit: xml::LogEntry,
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn open_page(&mut self, page: &str) -> Result<(), String> {
        self.client.call(
            "winc/runCommand",
            json!({"command":format!("page:winc.svn.{page}")}),
        )?;
        Ok(())
    }

    pub(super) fn open_repository_history(&mut self) -> Result<(), String> {
        self.require_idle()?;
        let target = self.pick.clone().map_or(Target::All, Target::Repository);
        self.open_page("history")?;
        self.load_history(target)
    }

    pub(super) fn open_path_history(&mut self, path: PathBuf) -> Result<(), String> {
        self.require_idle()?;
        let path = svn::normalize(&path);
        if self.owner(&path).is_none() {
            return Err(self
                .tr(
                    "This path is outside a managed SVN working copy",
                    "该路径不在已管理的 SVN 工作副本中",
                )
                .into());
        }
        self.open_page("history")?;
        self.load_history(Target::Path(path))
    }

    pub(super) fn load_history(&mut self, target: Target) -> Result<(), String> {
        self.require_idle()?;
        self.pending_history = false;
        if !self.history.initialized {
            // The page may open while its first query is in flight. Avoid scheduling
            // the default query again if the user cancels that first request.
            self.history.initialized = true;
            self.history.target = target.clone();
        }
        let paths = match &target {
            Target::All => self.repositories.keys().cloned().collect(),
            Target::Repository(path) | Target::Path(path) | Target::Revision(path, _) => {
                vec![path.clone()]
            }
        };
        let sources: Vec<_> = paths
            .into_iter()
            .filter_map(|scope| {
                let root = self.owner(&scope)?.to_path_buf();
                Some((root, scope))
            })
            .collect();
        let job_target = target.clone();
        self.start_job(
            self.tr("SVN log", "SVN 日志"),
            move |worker| {
                let mut streams = Vec::new();
                let mut error = None;
                for (root, scope) in sources {
                    if worker.cancelled() {
                        break;
                    }
                    match worker
                        .run(
                            Some(&root),
                            &args(&["info", "--xml"], [svn::target(&scope)]),
                        )
                        .and_then(|out| xml::info(out.text()?))
                    {
                        Ok(info) => streams.push(Stream {
                            root,
                            scope,
                            info,
                            end: None,
                            done: false,
                            buffered: VecDeque::new(),
                        }),
                        Err(reason) => error = Some(reason),
                    }
                }
                let (entries, page_error) =
                    fetch_page(worker, &job_target, &mut streams, BTreeSet::new());
                (!worker.cancelled(), streams, entries, page_error.or(error))
            },
            move |app, (completed, streams, entries, error)| {
                if !completed {
                    return Ok(());
                }
                let selected =
                    (matches!(target, Target::Revision(..)) && !entries.is_empty()).then_some(0);
                let filter = std::mem::take(&mut app.history.filter);
                app.history = History {
                    target,
                    streams,
                    entries,
                    initialized: true,
                    selected,
                    filter,
                    base: app.history.base.take(),
                    extra: None,
                    tree_paths: app.history.tree_paths,
                };
                error.map_or(Ok(()), Err)
            },
        )
    }

    pub(super) fn refresh_switched_history(&mut self, root: &Path) -> Result<(), String> {
        let target = match &self.history.target {
            Target::All => Target::All,
            Target::Repository(path) if path == root => Target::Repository(path.clone()),
            target
                if target
                    .path()
                    .is_some_and(|path| self.owner(path) == Some(root)) =>
            {
                if target.path().is_some_and(Path::exists) {
                    target.clone()
                } else {
                    Target::Repository(root.to_path_buf())
                }
            }
            _ => return Ok(()),
        };
        if self.open.contains("history") {
            self.load_history(target)
        } else {
            self.history = History {
                filter: std::mem::take(&mut self.history.filter),
                base: self.history.base.take(),
                tree_paths: self.history.tree_paths,
                ..History::default()
            };
            Ok(())
        }
    }

    pub(super) fn more_history(&mut self) -> Result<(), String> {
        if !self.history.has_more() {
            return Ok(());
        }
        let mut streams = self.history.streams.clone();
        let target = self.history.target.clone();
        let seen = self
            .history
            .entries
            .iter()
            .map(|entry| (entry.info.uuid.clone(), entry.commit.revision))
            .collect();
        self.start_job(
            self.tr("SVN log", "SVN 日志"),
            move |worker| {
                let (entries, error) = fetch_page(worker, &target, &mut streams, seen);
                (!worker.cancelled(), streams, entries, error)
            },
            |app, (completed, streams, entries, error)| {
                if !completed {
                    return Ok(());
                }
                app.history.streams = streams;
                app.history.entries.extend(entries);
                error.map_or(Ok(()), Err)
            },
        )
    }

    pub(super) fn render_history(&mut self) {
        if !self.open.contains("history") {
            return;
        }
        let mut nodes = self.history_nodes();
        nodes.splice(..0, self.task_bar());
        self.client.notify(
            "winc/render",
            json!({"page":"history","width":"wide","nodes":nodes}),
        );
    }

    fn history_nodes(&self) -> Vec<Value> {
        let path = self.history.target.path();
        let picked = match &self.history.target {
            Target::Repository(root) => Some(root.as_path()),
            _ => path.and_then(|path| self.owner(path)),
        };
        let mut nodes = vec![json!({"type":"box","direction":"row","gap":4,"children":[
            self.repository_select("log-repository", picked),
            {"type":"input","id":"log-filter","value":self.history.filter,
                "placeholder":self.tr("Search · author:name · r123","搜索 · author:作者 · r123")},
            icon_button("log-refresh",self.tr("Refresh log","刷新日志"),"winc:refresh",false)
        ]})];
        if let Some(path) = path {
            nodes.push(json!({"type":"box","direction":"row","gap":4,"children":[
                icon_button("log-clear-path",self.tr("Back to all repositories","返回全部仓库"),"winc:clean",false),
                {"type":"text","text":path.display().to_string(),"muted":true}
            ]}));
        }
        let names = short_repo_names(
            self.repositories
                .keys()
                .map(PathBuf::as_path)
                .chain(
                    self.history
                        .entries
                        .iter()
                        .map(|entry| entry.root.as_path()),
                )
                .collect::<BTreeSet<_>>(),
        );
        let filter = self.history.filter.trim().to_lowercase();
        let rows: Vec<_> = self.history.entries.iter().enumerate()
            .filter(|(_,entry)| matches_filter(&entry.commit, &filter))
            .take(1500).map(|(index,entry)| {
                let commit = &entry.commit;
                json!({"id":revision_id(index),"text":format!("r{} · {}",commit.revision,commit.message.lines().next().unwrap_or("")),
                    "detail":format!("{} · {} · {}",commit.author,local_date(&commit.date,"%Y-%m-%d"),names[entry.root.as_path()]),
                    "menu":self.revision_menu(entry)})
            }).collect();
        let has_selected = self
            .history
            .selected
            .map(revision_id)
            .filter(|selected| rows.iter().any(|row| row["id"].as_str() == Some(selected)));
        let mut list = if rows.is_empty() {
            vec![
                json!({"type":"text","muted":true,"text": self.tr("No matching revisions", "没有匹配的修订")}),
            ]
        } else {
            vec![json!({"type":"tree","id":"log-entries","items":rows,"selected":has_selected})]
        };
        if self.history.has_more() {
            list.push(
                json!({"type":"button","id":"log-more","text":self.tr("Load more","加载更多")}),
            );
        }

        let detail = has_selected.and(self.history.selected).map_or_else(
            || {
                vec![json!({"type":"text","muted":true,"text":self.tr(
                    "Select a revision to see its details.", "选择一条修订查看详情。"
                )})]
            },
            |index| match self
                .history
                .extra
                .as_ref()
                .filter(|extra| extra.index() == index)
            {
                Some(extra) => self.revision_extra_nodes(extra),
                None => self.history_details(index),
            },
        );
        let mut card = json!({"type":"box","id":"log-detail","style":"card","children":detail});
        if self.history_size.split() {
            let height = self.history_size.panel_height(path.is_some());
            let height = if self.job.is_some() {
                height.saturating_sub(36).max(40)
            } else {
                height
            };
            card["maxHeight"] = height.into();
            nodes.push(
                json!({"type":"box","id":"log-columns","direction":"row","gap":8,"children":[
                    {"type":"box","id":"log-list","maxHeight":height,"children":list},
                    card
                ]}),
            );
        } else {
            nodes.push(json!({"type":"box","id":"log-list","children":list}));
            nodes.push(card);
        }
        nodes
    }

    fn history_details(&self, index: usize) -> Vec<Value> {
        let commit = &self.history.entries[index].commit;
        let items: Vec<_> = commit.changes.iter().enumerate().map(|(i,change)| {
            let mut row = revisions::change_row(format!("change:{index}:{i}"),change);
            if change.file {
                row["menu"] = json!([
                    {"id":"log-diff","title":self.tr("Show revision diff","查看修订差异")},
                    {"id":"log-local","title":self.tr("Compare with working copy","与工作副本对比"),"disabled":change.action == 'D'},
                    {"id":"log-restore","title":self.tr("Restore contents to working file","恢复到工作文件"),"disabled":change.action == 'D'},
                ]);
            }
            row
        }).collect();
        let items = if self.history.tree_paths {
            revisions::directory_tree(&commit.changes, items)
        } else {
            items
        };
        let toggle = if self.history.tree_paths {
            icon_button(
                "log-path-layout",
                self.tr("Flat paths", "平铺路径"),
                "winc:list",
                false,
            )
        } else {
            icon_button(
                "log-path-layout",
                self.tr("Directory tree", "按目录树"),
                "winc:folder",
                false,
            )
        };
        vec![
            json!({"type":"heading","text":format!("r{}", commit.revision)}),
            json!({"type":"text","muted":true,"text":format!("{} · {}",commit.author,local_date(&commit.date,"%Y-%m-%d %H:%M"))}),
            json!({"type":"text","text":commit.message}),
            json!({"type":"separator"}),
            toggle,
            json!({"type":"tree","id":"log-changes","items":items}),
        ]
    }

    pub(super) fn select_revision(&mut self, item: Option<&str>) {
        let index = item
            .and_then(|id| id.strip_prefix("rev:"))
            .and_then(|id| id.parse::<usize>().ok())
            .filter(|index| self.history.entries.get(*index).is_some());
        if self.history.selected != index {
            self.history.selected = index;
            self.history.extra = None;
            self.render_history();
        }
    }

    pub(super) fn history_action(&mut self, params: &Value, action: &str) -> Result<(), String> {
        let item = params["item"].as_str().unwrap_or("");
        match action {
            "log-more" => return self.more_history(),
            "log-refresh" => return self.load_history(self.history.target.clone()),
            "log-clear-path" => return self.load_history(Target::All),
            "log-path-layout" => {
                self.history.tree_paths = !self.history.tree_paths;
                self.render_history();
                return Ok(());
            }
            "log-back-detail" => {
                self.history.extra = None;
                self.render_history();
                return Ok(());
            }
            "log-patch-previous" | "log-patch-next" => {
                self.turn_patch_page(action == "log-patch-next");
                return Ok(());
            }
            _ => {}
        }
        if params["id"] == "log-entries" {
            return self.revision_action(item, action);
        }
        if params["id"] == "log-comparison" {
            return self.compare_file(item);
        }
        if let Some((revision, file)) = item
            .strip_prefix("change:")
            .and_then(|id| id.split_once(':'))
            && let Some(index) = self
                .history
                .selected
                .filter(|index| revision.parse::<usize>() == Ok(*index))
            && let Some(entry) = self.history.entries.get(index).cloned()
            && let Some(file) = file
                .parse::<usize>()
                .ok()
                .and_then(|at| entry.commit.changes.get(at))
                .filter(|file| file.file)
                .cloned()
        {
            let revision = entry.commit.revision;
            let local = self.local_history_file(&entry, &file);
            match action {
                "log-restore" => {
                    let local = local.filter(|path| path.is_file()).ok_or_else(|| {
                        self.tr(
                            "No working file at this repository path",
                            "工作副本中没有这个文件",
                        )
                        .to_owned()
                    })?;
                    let title = format!(
                        "{} · r{revision}",
                        self.tr(
                            "Overwrite working file with revision",
                            "用历史修订覆盖工作文件"
                        )
                    );
                    if !self.confirmed(&title)? {
                        return Ok(());
                    }
                    if self
                        .documents
                        .values()
                        .any(|doc| doc.path == local && doc.modified)
                    {
                        return Err(self
                            .tr(
                                "Save the editor buffer before restoring",
                                "请先保存编辑器中的文件",
                            )
                            .into());
                    }
                    let text = self.cat_revision(&entry, &file.path, revision)?;
                    let parent = local.parent().ok_or("Invalid path")?;
                    let mut temp = tempfile::NamedTempFile::new_in(parent)
                        .map_err(|error| error.to_string())?;
                    temp.write_all(text.as_bytes())
                        .map_err(|error| error.to_string())?;
                    let mode = std::fs::metadata(&local)
                        .map_err(|error| error.to_string())?
                        .permissions();
                    std::fs::set_permissions(temp.path(), mode)
                        .map_err(|error| error.to_string())?;
                    temp.persist(&local).map_err(|error| error.to_string())?;
                    self.schedule_refresh(false);
                }
                "log-local" => {
                    let local = local.filter(|path| path.is_file()).ok_or_else(|| {
                        self.tr(
                            "No working file at this repository path",
                            "工作副本中没有这个文件",
                        )
                        .to_owned()
                    })?;
                    let text = self.cat_revision(&entry, &file.path, revision)?;
                    self.client.call("winc/showDiff",json!({"title":file.path,
                        "left":{"text":text,"title":format!("r{revision}")},"right":{"path":local,"title":self.tr("Working copy","工作副本")}}))?;
                }
                _ => {
                    let previous = revision.saturating_sub(1);
                    let (old_path, old_revision) = file
                        .copy
                        .as_ref()
                        .map_or((file.path.as_str(), previous), |(source, n)| {
                            (source.as_str(), *n)
                        });
                    let left = if file.action == 'A' && file.copy.is_none() {
                        String::new()
                    } else {
                        self.cat_revision(&entry, old_path, old_revision)?
                    };
                    let right = if file.action == 'D' {
                        String::new()
                    } else {
                        self.cat_revision(&entry, &file.path, revision)?
                    };
                    self.client.call("winc/showDiff",json!({"title":file.path,
                        "left":{"text":left,"title":format!("r{old_revision}")},"right":{"text":right,"title":format!("r{revision}")}}))?;
                }
            }
        }
        Ok(())
    }

    fn local_history_file(&self, entry: &Entry, file: &xml::LogChange) -> Option<PathBuf> {
        let url = svn::url_path(&entry.info.repository, &file.path);
        if entry.info.file {
            return (entry.info.url == url).then(|| entry.scope.clone());
        }
        let prefix = entry.info.url.trim_end_matches('/');
        let relative = url.strip_prefix(prefix)?.strip_prefix('/')?;
        // Derive local components from the original unescaped SVN path.
        let count = relative.split('/').count();
        let mut names: Vec<_> = file.path.rsplit('/').take(count).collect();
        names.reverse();
        let mut local = entry.scope.clone();
        for name in names {
            if matches!(name, "" | "." | "..") || name.contains('\\') {
                return None;
            }
            local.push(name);
        }
        (self.owner(&local) == Some(entry.root.as_path())
            && svn::normalize(&local).starts_with(&entry.root))
        .then_some(local)
    }

    fn cat_revision(&mut self, entry: &Entry, path: &str, revision: u64) -> Result<String, String> {
        let target = format!("{}@{revision}", svn::url_path(&entry.info.repository, path));
        let rev = revision.to_string();
        let out = self.run(Some(&entry.root), &args(&["cat", "-r", &rev], [target]))?;
        out.text().map(str::to_owned)
    }

    pub(super) fn blame_file(&mut self, path: &Path) -> Result<(), String> {
        let path = svn::normalize(path);
        let root = self
            .owner(&path)
            .ok_or_else(|| {
                self.tr(
                    "The file is outside an SVN working copy",
                    "文件不在已管理的 SVN 工作副本中",
                )
                .to_owned()
            })?
            .to_path_buf();
        let doc = self
            .documents
            .iter()
            .find(|(_, doc)| svn::normalize(&doc.path) == path);
        let Some((&id, doc)) = doc else {
            self.client
                .notify("winc/openFile", json!({"path":path,"text":true}));
            self.pending_blame.insert(path);
            return Ok(());
        };
        let revision = doc.revision;
        if self.blamed.remove(&id) {
            self.client.notify(
                "winc/setDecorations",
                json!({"document":id,"revision":revision,"items":[]}),
            );
            return Ok(());
        }
        let current = doc.text.clone();
        let base = self
            .run(
                Some(&root),
                &args(&["cat", "-r", "BASE"], [svn::target(&path)]),
            )?
            .text()?
            .to_owned();
        let output = self.run(
            Some(&root),
            &args(&["blame", "--xml", "-r", "1:BASE"], [svn::target(&path)]),
        )?;
        let lines = xml::blame(output.text()?)?;
        let positions = blame_positions(&base, &current);
        let items: Vec<_> = lines.iter().filter_map(|line| {
            let current = positions.get(&line.line)?;
            Some(json!({"line":current,"id":format!("svn-r{}",line.revision),
                "text":format!("{} · r{} · {}",line.author,line.revision,line.date.split('T').next().unwrap_or("")),
                "tooltip":format!("{} · r{}\n{}",line.author,line.revision,line.date),"tone":"muted",
                "menu":[{"id":"log","title":self.tr("Show SVN revision","查看 SVN 修订")}]}))
        }).take(10_000).collect();
        self.blamed.insert(id);
        self.client.notify(
            "winc/setDecorations",
            json!({"document":id,"revision":revision,"items":items}),
        );
        Ok(())
    }

    pub(super) fn blame_clicked(&mut self, params: &Value) -> Result<(), String> {
        let Some(path) = params["document"]
            .as_u64()
            .and_then(|id| self.documents.get(&id))
            .map(|doc| doc.path.clone())
        else {
            return Ok(());
        };
        let Some(revision) = params["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("svn-r"))
            .and_then(|rev| rev.parse::<u64>().ok())
        else {
            return Ok(());
        };
        let path = svn::normalize(&path);
        if self.owner(&path).is_none() {
            return Ok(());
        }
        self.open_page("history")?;
        self.history.filter.clear();
        self.load_history(Target::Revision(path, revision))
    }
}

fn fill_stream<W>(
    worker: &mut jobs::Worker<W>,
    target: &Target,
    stream: &mut Stream,
) -> Result<(), String> {
    if stream.done || !stream.buffered.is_empty() {
        return Ok(());
    }
    let peg = if stream.info.file {
        stream.info.revision.to_string()
    } else {
        "HEAD".into()
    };
    let url = format!("{}@{peg}", stream.info.url);
    let range = match (target, stream.end) {
        (Target::Revision(_, revision), _) => revision.to_string(),
        (_, Some(end)) => format!("{end}:1"),
        (_, None) => format!("{peg}:1"),
    };
    let limit = PAGE_SIZE.to_string();
    let command = args(
        &["log", "--xml", "--verbose", "--limit", &limit, "-r", &range],
        [url],
    );
    let log = worker
        .run(Some(&stream.root), &command)
        .and_then(|output| xml::log(output.text()?));
    match log {
        Ok(log) => {
            stream.end = log.last().and_then(|entry| entry.revision.checked_sub(1));
            stream.done = log.len() < PAGE_SIZE || stream.end == Some(0);
            stream.buffered = log.into();
            Ok(())
        }
        Err(error) => {
            stream.done = true;
            Err(error)
        }
    }
}

fn fetch_page<W>(
    worker: &mut jobs::Worker<W>,
    target: &Target,
    streams: &mut [Stream],
    mut seen: BTreeSet<(String, u64)>,
) -> (Vec<Entry>, Option<String>) {
    let mut error = None;
    let mut entries = Vec::new();
    while entries.len() < PAGE_SIZE && !worker.cancelled() {
        for stream in &mut *streams {
            if worker.cancelled() {
                break;
            }
            if let Err(reason) = fill_stream(worker, target, stream) {
                error = Some(reason);
            }
        }
        let next = streams
            .iter_mut()
            .filter(|stream| !stream.buffered.is_empty())
            .max_by(|a, b| {
                let a = a.buffered.front().unwrap();
                let b = b.buffered.front().unwrap();
                (&a.date, a.revision).cmp(&(&b.date, b.revision))
            });
        let Some(stream) = next else { break };
        let commit = stream.buffered.pop_front().unwrap();
        if seen.insert((stream.info.uuid.clone(), commit.revision)) {
            entries.push(Entry {
                root: stream.root.clone(),
                scope: stream.scope.clone(),
                info: stream.info.clone(),
                commit,
            });
        }
    }
    (entries, error)
}

fn revision_id(index: usize) -> String {
    format!("rev:{index}")
}

fn revision_mark(action: char) -> &'static str {
    match action {
        'A' => "added",
        'D' => "deleted",
        _ => "modified",
    }
}

fn matches_filter(commit: &xml::LogEntry, filter: &str) -> bool {
    if let Some(author) = filter.strip_prefix("author:") {
        return commit.author.to_lowercase().contains(author.trim());
    }
    if let Some(revision) = filter.strip_prefix('r').and_then(|n| n.parse::<u64>().ok()) {
        return commit.revision == revision;
    }
    commit.message.to_lowercase().contains(filter)
        || commit.author.to_lowercase().contains(filter)
        || commit.revision.to_string().contains(filter)
}

fn local_date(date: &str, format: &str) -> String {
    DateTime::parse_from_rfc3339(date).map_or_else(
        |_| date.to_owned(),
        |date| date.with_timezone(&Local).format(format).to_string(),
    )
}

fn blame_positions(base: &str, current: &str) -> BTreeMap<usize, usize> {
    let base = base.replace("\r\n", "\n");
    let current = current.replace("\r\n", "\n");
    let diff = similar::TextDiff::configure()
        .deadline(Instant::now() + Duration::from_millis(110))
        .diff_lines(&base, &current);
    diff.ops()
        .iter()
        .filter(|op| op.tag() == similar::DiffTag::Equal)
        .flat_map(|op| op.old_range().zip(op.new_range()))
        .map(|(old, current)| (old + 1, current + 1))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node<'a>(nodes: &'a [Value], id: &str) -> &'a Value {
        nodes.iter().find(|node| node["id"] == id).unwrap()
    }

    #[test]
    fn log_switches_layout_at_560_and_preserves_selection_and_filter() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        let root = PathBuf::from("/workspace/copy");
        app.repositories.insert(root.clone(), Repository::default());
        let date = "2025-03-18T07:59:00.123456Z";
        let commit = xml::LogEntry {
            revision: 12,
            author: "tester".into(),
            date: date.into(),
            message: "change files\n\nfull commit message".into(),
            changes: [
                ('A', "/new.txt"),
                ('M', "/src/edit.rs"),
                ('D', "/old.txt"),
                ('R', "/replace.txt"),
            ]
            .into_iter()
            .map(|(action, path)| xml::LogChange {
                path: path.into(),
                action,
                file: true,
                copy: None,
            })
            .collect(),
        };
        let info = xml::Info {
            url: "file:///repo".into(),
            repository: "file:///repo".into(),
            uuid: "copy".into(),
            revision: 12,
            file: false,
        };
        app.history.entries.push(Entry {
            root: root.clone(),
            scope: root,
            info,
            commit,
        });
        app.history_size = Size {
            width: 559.0,
            height: 290.0,
        };

        let stacked = app.history_nodes();
        assert_eq!(node(&stacked, "log-detail")["style"], "card");
        assert!(
            node(&stacked, "log-detail")["children"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Select a revision")
        );
        assert!(stacked.iter().all(|node| node["id"] != "log-columns"));
        app.history_size = Size {
            width: 560.0,
            height: 290.0,
        };
        app.history.selected = Some(0);
        app.history.set_filter("author:tester");

        let wide = app.history_nodes();
        let columns = node(&wide, "log-columns");
        assert_eq!(columns["direction"], "row");
        assert_eq!(columns["gap"], 8);
        let panels = columns["children"].as_array().unwrap();
        assert_eq!(panels[0]["maxHeight"], 250);
        assert_eq!(panels[1]["maxHeight"], 250);
        let list = node(panels[0]["children"].as_array().unwrap(), "log-entries");
        assert_eq!(list["selected"], "rev:0");
        assert!(
            list["items"][0]["detail"]
                .as_str()
                .unwrap()
                .ends_with(" · copy")
        );
        let details = panels[1]["children"].as_array().unwrap();
        let files = node(details, "log-changes")["items"].as_array().unwrap();
        let marks: Vec<_> = files
            .iter()
            .map(|row| row["mark"].as_str().unwrap())
            .collect();
        assert_eq!(marks, ["added", "modified", "deleted", "modified"]);
        assert_eq!(files[1]["file"], "edit.rs");
        assert_eq!(files[1]["detail"], "/src");
        assert_eq!(details[2]["text"], "change files\n\nfull commit message");
        let expected = DateTime::parse_from_rfc3339(date)
            .unwrap()
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
        assert_eq!(details[1]["text"], format!("tester · {expected}"));

        app.history.set_filter("not in this revision");
        assert_eq!(app.history.selected, None);
        assert!(
            app.history_nodes()
                .iter()
                .find(|node| node["id"] == "log-columns")
                .unwrap()["children"][0]["children"][0]["text"]
                .as_str()
                .unwrap()
                .contains("No matching")
        );
    }
}
