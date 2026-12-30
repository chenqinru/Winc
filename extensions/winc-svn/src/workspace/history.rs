mod export;
mod review;
mod revisions;

use super::{
    ui::{diff_side_title, icon_button, short_repo_names},
    *,
};
use chrono::{DateTime, Local};
use std::collections::VecDeque;

const PAGE_SIZE: usize = 40;
const DIFF_OPEN_WINDOW: Duration = Duration::from_secs(4);
const DIFF_DEBOUNCE: Duration = Duration::from_millis(800);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LoadKind {
    List,
    More,
}

#[derive(Default)]
pub(super) struct History {
    target: Target,
    initialized: bool,
    streams: Vec<Stream>,
    entries: Vec<Entry>,
    selected: BTreeSet<usize>,
    filter: String,
    base: Option<revisions::Revision>,
    extra: Option<revisions::Extra>,
    diff: RevisionDiff,
    auth_required: bool,
}

#[derive(Default)]
struct RevisionDiff {
    pending: Option<String>,
    ready: Option<(String, Value)>,
    recent: Option<(String, Instant)>,
}

impl History {
    pub(super) fn initialized(&self) -> bool {
        self.initialized
    }
    pub(super) fn has_more(&self) -> bool {
        !self.auth_required
            && self
                .streams
                .iter()
                .any(|stream| !stream.done || !stream.buffered.is_empty())
    }
    pub(super) fn require_authentication(&mut self) {
        self.auth_required = true;
    }
    pub(super) fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_owned();
        self.ensure_selection();
    }

    fn ensure_selection(&mut self) {
        let filter = self.filter.trim().to_lowercase();
        let visible = |entry: &Entry| matches_filter(&entry.commit, &filter);
        let count = self.selected.len();
        self.selected
            .retain(|&index| self.entries.get(index).is_some_and(visible));
        let removed = self.selected.len() != count;
        if self.selected.is_empty() {
            self.selected.extend(self.entries.iter().position(visible));
        }
        if removed || self.selected.len() != count {
            self.clear_revision_diff();
            self.extra = None;
        } else if self.selected.len() != 1 {
            self.extra = None;
        }
    }

    fn single_selection(&self) -> Option<usize> {
        (self.selected.len() == 1).then(|| *self.selected.first().unwrap())
    }

    fn select_only(&mut self, index: usize) {
        self.selected = BTreeSet::from([index]);
        self.clear_revision_diff();
    }

    pub(super) fn clear_revision_diff(&mut self) {
        self.diff = RevisionDiff::default();
    }
}

pub(super) fn is_revision_diff_action(params: &Value, action: &str) -> bool {
    matches!(
        (params["id"].as_str(), action),
        (Some("log-changes"), "log-changes" | "log-diff")
            | (Some("log-review-files"), "log-review-files" | "log-diff")
            | (
                Some("log-comparison"),
                "log-comparison" | "log-compared-diff"
            )
    )
}

#[derive(Clone, Default, PartialEq, Eq)]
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

    fn panel_height(self, auth_required: bool) -> u64 {
        let header = 40.0 + if auth_required { 24.0 } else { 0.0 };
        (self.height - header).max(40.0).floor() as u64
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Dock,
    Editor,
}

impl Page {
    pub(super) fn from_params(params: &Value) -> Option<Self> {
        match params["page"].as_str()? {
            "history" => Some(Self::Dock),
            "history-tab" => Some(Self::Editor),
            _ => None,
        }
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Dock => "history",
            Self::Editor => "history-tab",
        }
    }

    fn other(self) -> Self {
        match self {
            Self::Dock => Self::Editor,
            Self::Editor => Self::Dock,
        }
    }
}

pub(super) struct View {
    pub(super) page: Page,
    tab: Option<u64>,
    pub(super) size: Size,
}

impl View {
    pub(super) fn matches(&self, params: &Value) -> bool {
        Page::from_params(params) == Some(self.page)
            && self
                .tab
                .zip(params["tab"].as_u64())
                .is_none_or(|(left, right)| left == right)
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

    fn open_history_page(&mut self) -> Result<(), String> {
        let page = self
            .history_view
            .as_ref()
            .map_or(Page::Dock, |view| view.page);
        self.open_page(page.id())
    }

    pub(super) fn history_page_opened(&mut self, page: Page, params: &Value) -> Result<(), String> {
        if self.repositories.is_empty() {
            self.hide_page(page.id());
            return Ok(());
        }
        let view = View {
            page,
            tab: params["tab"].as_u64(),
            size: Size::read(params),
        };
        if let Some(previous) = self
            .history_view
            .replace(view)
            .filter(|old| old.page != page)
        {
            self.hide_page(previous.page.id());
        }
        if !self.history.initialized() && self.job.is_none() {
            // Opening a restored tab is not a user action and carries no prompt grant.
            return self.load_history_silently(Target::All);
        }
        self.pending_history = !self.history.initialized();
        self.render_history();
        Ok(())
    }

    pub(super) fn move_history_page(&mut self) -> Result<(), String> {
        let Some(view) = self.history_view.take() else {
            return Ok(());
        };
        self.hide_page(view.page.id());
        self.open_page(view.page.other().id())
    }

    pub(super) fn open_repository_history(&mut self) -> Result<(), String> {
        self.require_idle()?;
        let target = self.pick.clone().map_or(Target::All, Target::Repository);
        self.open_history_page()?;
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
        self.open_history_page()?;
        self.load_history(Target::Path(path))
    }

    pub(super) fn load_history(&mut self, target: Target) -> Result<(), String> {
        self.load_history_with_prompts(target, auth::PromptMode::Interactive)
    }

    pub(super) fn load_history_silently(&mut self, target: Target) -> Result<(), String> {
        self.load_history_with_prompts(target, auth::PromptMode::Silent)
    }

    fn start_history_job<T: Send + 'static>(
        &mut self,
        kind: LoadKind,
        prompts: auth::PromptMode,
        work: impl FnOnce(&mut jobs::Worker<W>) -> T + Send + 'static,
        finish: impl FnOnce(&mut Self, T) -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        let result = self.start_job_with_history_load(
            self.tr("Loading log", "正在加载日志"),
            Some(kind),
            move |worker| {
                worker.set_auth_prompts(prompts);
                let result = work(worker);
                (result, worker.take_auth_required())
            },
            move |app, (result, auth_required)| {
                let result = finish(app, result);
                if auth_required {
                    app.history.require_authentication();
                    if prompts == auth::PromptMode::Interactive {
                        app.notice(app.history_auth_hint(), false);
                    }
                    Ok(())
                } else {
                    result
                }
            },
        );
        if result.is_err() {
            self.render_history();
        }
        result
    }

    fn load_history_with_prompts(
        &mut self,
        target: Target,
        prompts: auth::PromptMode,
    ) -> Result<(), String> {
        self.history.clear_revision_diff();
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
                let added_remotely = matches!(&target, Target::Path(_))
                    && self.repositories[&root].incoming.get(&scope) == Some(&xml::Incoming::Added);
                Some((root, scope, added_remotely))
            })
            .collect();
        let job_target = target.clone();
        self.start_history_job(
            LoadKind::List,
            prompts,
            move |worker| {
                let mut streams = Vec::new();
                let mut error = None;
                for (root, scope, added_remotely) in sources {
                    if worker.cancelled() {
                        break;
                    }
                    let source = if added_remotely {
                        incoming::working_copy_url(worker, &root, &scope)
                            .ok_or_else(|| "Unable to find the SVN URL for this path".to_owned())
                            .map(|url| format!("{url}@HEAD"))
                    } else {
                        Ok(svn::target(&scope))
                    };
                    let info = source.and_then(|source| {
                        let output =
                            worker.run(Some(&root), &args(&["info", "--xml"], [source]))?;
                        xml::info(output.text()?)
                    });
                    match info {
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
                let selected = if target == app.history.target {
                    let previous: BTreeSet<_> = app
                        .history
                        .selected
                        .iter()
                        .filter_map(|&index| app.history.entries.get(index))
                        .map(|entry| (entry.info.uuid.as_str(), entry.commit.revision))
                        .collect();
                    entries
                        .iter()
                        .enumerate()
                        .filter_map(|(index, entry)| {
                            previous
                                .contains(&(entry.info.uuid.as_str(), entry.commit.revision))
                                .then_some(index)
                        })
                        .collect()
                } else {
                    BTreeSet::new()
                };
                app.history = History {
                    target,
                    streams,
                    entries,
                    initialized: true,
                    selected,
                    filter: std::mem::take(&mut app.history.filter),
                    base: app.history.base.take(),
                    extra: None,
                    diff: RevisionDiff::default(),
                    auth_required: false,
                };
                app.history.ensure_selection();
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
        if self.history_view.is_some() {
            self.load_history_silently(target)
        } else {
            self.history = History {
                filter: std::mem::take(&mut self.history.filter),
                base: self.history.base.take(),
                ..History::default()
            };
            Ok(())
        }
    }

    pub(super) fn more_history(&mut self, prompts: auth::PromptMode) -> Result<(), String> {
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
        self.start_history_job(
            LoadKind::More,
            prompts,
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
                app.history.ensure_selection();
                error.map_or(Ok(()), Err)
            },
        )
    }

    pub(super) fn render_history(&mut self) {
        let Some(view) = &self.history_view else {
            return;
        };
        self.client.notify(
            "winc/render",
            json!({"page":view.page.id(),"width":"full","nodes":self.history_nodes(view.page, view.size)}),
        );
    }

    fn history_nodes(&self, page: Page, size: Size) -> Vec<Value> {
        let split = size.split();
        let path = self.history.target.path();
        let picked = match &self.history.target {
            Target::Repository(root) => Some(root.as_path()),
            _ => path.and_then(|path| self.owner(path)),
        };
        let (label, icon) = match page {
            Page::Dock => (self.tr("Move to editor", "移至编辑区"), "winc:export"),
            Page::Editor => (
                self.tr("Move to bottom panel", "移回底部面板"),
                "icons/to-dock.svg",
            ),
        };
        let header_row = |children: Vec<Value>| json!({"type":"box","direction":"row","center":true,"gap":4,"children":children});
        let mut toolbar = vec![
            self.repository_select("log-repository", picked),
            json!({"type":"input","id":"log-filter","value":self.history.filter,
                "placeholder":ui::localized_text(self.chinese,"historyFilterPlaceholder")}),
            self.refresh_or_cancel("log-refresh", self.tr("Refresh log", "刷新日志")),
            icon_button("log-move-view", label, icon, false),
        ];
        let mut path_row = None;
        if let Some(path) = path {
            let display_path = match picked.and_then(|root| path.strip_prefix(root).ok()) {
                Some(relative) if relative.as_os_str().is_empty() => Path::new("."),
                Some(relative) => relative,
                None => path,
            };
            let filter = vec![
                icon_button(
                    "log-clear-path",
                    ui::localized_text(self.chinese, "clearPathFilter"),
                    "winc:clean",
                    false,
                ),
                json!({"type":"text","text":display_path.display().to_string(),"muted":true}),
            ];
            if split {
                toolbar.extend(filter);
            } else {
                path_row = Some(header_row(filter));
            }
        }
        let mut header = vec![header_row(toolbar)];
        header.extend(path_row);
        if self.history.auth_required {
            header.push(
                json!({"type":"text","id":"log-auth-required","muted":true,"text":self.history_auth_hint()}),
            );
        }
        let mut nodes = vec![json!({"type":"box","id":"log-header","gap":4,"children":header})];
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
        let loading = self.history_load();
        let loading_list = self.pending_history || loading == Some(LoadKind::List);
        if self.history.entries.is_empty() && loading_list {
            nodes.push(
                json!({"type":"box","id":"log-loading-state","grow":true,"center":true,"children":[
                    {"type":"box","id":"log-loading","center":true,"gap":6,"children":[
                        {"type":"progress","kind":"spinner"},
                        {"type":"text","muted":true,"text":self.tr("Loading log…","正在加载日志…")}
                    ]}
                ]}),
            );
            return nodes;
        }
        let selected: Vec<_> = self
            .history
            .selected
            .iter()
            .copied()
            .map(revision_id)
            .filter(|id| rows.iter().any(|row| row["id"].as_str() == Some(id)))
            .collect();
        let shown = rows.len();
        let mut list = if rows.is_empty() {
            let text = ui::localized_text(
                self.chinese,
                if filter.is_empty() {
                    "historyNoRevisions"
                } else {
                    "historyNoMatches"
                },
            );
            vec![json!({"type":"text","muted":true,"text":text})]
        } else {
            vec![
                json!({"type":"tree","id":"log-entries","items":rows,"multiSelect":true,
                "selected":selected.first().filter(|_| selected.len() == 1), "selectedItems":selected}),
            ]
        };
        if loading == Some(LoadKind::More) {
            let text = if self.chinese {
                format!("已显示 {shown} 条 · 正在加载更多…")
            } else {
                format!("Showing {shown} · Loading more…")
            };
            list.push(
                json!({"type":"box","id":"log-loading-more","center":true,"gap":2,"children":[
                    {"type":"progress","kind":"spinner"},
                    {"type":"text","muted":true,"text":text}
                ]}),
            );
        } else if !loading_list && self.history.has_more() {
            let count = if self.chinese {
                format!("已显示 {shown} 条 · ")
            } else {
                format!("Showing {shown} · ")
            };
            list.push(json!({"type":"box","center":true,"children":[
                {"type":"text","id":"log-pagination","muted":true,"spans":[
                    count,
                    {"text":self.tr("Load more","加载更多"),"link":"log-more"}
                ]}
            ]}));
        }

        if shown == 0 {
            nodes.push(json!({"type":"box","id":"log-empty-state","grow":true,"center":true,"gap":4,"children":list}));
            return nodes;
        }

        let detail = if selected.len() > 1 {
            self.review_details()
        } else {
            self.history
                .single_selection()
                .filter(|_| !selected.is_empty())
                .map_or_else(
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
                )
        };
        let mut card =
            json!({"type":"box","id":"log-detail","style":"card","gap":4,"children":detail});
        if split {
            let height = size.panel_height(self.history.auth_required);
            card["maxHeight"] = height.into();
            nodes.push(
                json!({"type":"box","id":"log-columns","direction":"row","gap":6,"children":[
                    {"type":"box","id":"log-list","gap":4,"maxHeight":height,"children":list},
                    card
                ]}),
            );
        } else {
            nodes.push(json!({"type":"box","id":"log-list","gap":4,"children":list}));
            nodes.push(card);
        }
        nodes
    }

    fn history_auth_hint(&self) -> &'static str {
        self.tr(
            "SVN authentication required. Click Refresh to sign in.",
            "需要 SVN 认证，请点击刷新后输入凭据。",
        )
    }

    fn history_details(&self, index: usize) -> Vec<Value> {
        let entry = &self.history.entries[index];
        let commit = &entry.commit;
        let prefix = self
            .history_worktree_info(entry)
            .and_then(revisions::working_copy_prefix);
        let files = commit.changes.iter().filter(|change| change.file()).count();
        let items: Vec<_> = commit
            .changes
            .iter()
            .enumerate()
            .map(|(i, change)| {
                let path = revisions::display_path(&change.path, prefix.as_deref());
                let mut row = revisions::change_row(format!("change:{index}:{i}"), change, path);
                if change.file() {
                    row.node["menu"] = self.history_file_menu(change.action == 'D');
                }
                row
            })
            .collect();
        let items = revisions::file_rows(items, self.preferences.log_tree(), prefix.as_deref());
        vec![
            json!({"type":"heading","text":format!("r{}", commit.revision)}),
            json!({"type":"text","muted":true,"text":format!("{} · {}",commit.author,local_date(&commit.date,"%Y-%m-%d %H:%M"))}),
            json!({"type":"text","text":commit.message}),
            json!({"type":"separator"}),
            self.history_files_header(files, true),
            json!({"type":"tree","id":"log-changes","searchable":true,"items":items}),
        ]
    }

    fn history_worktree_info<'a>(&'a self, entry: &'a Entry) -> Option<&'a xml::Info> {
        if entry.scope == entry.root {
            Some(&entry.info)
        } else {
            // A file or folder log uses that item's URL for SVN queries. The tree still starts at the WC root.
            self.repositories
                .get(&entry.root)
                .and_then(|repo| repo.branch.info())
                .filter(|info| info.uuid == entry.info.uuid)
        }
    }

    fn history_file_menu(&self, deleted: bool) -> Value {
        json!([
            {"id":"log-diff","title":self.tr("Show revision diff","查看修订差异")},
            {"id":"log-local","title":self.tr("Compare with working copy","与工作副本对比"),"disabled":deleted},
            {"id":"log-restore","title":self.tr("Restore contents to working file","恢复到工作文件"),"disabled":deleted},
        ])
    }

    fn history_files_header(&self, files: usize, patch: bool) -> Value {
        let caption = format!("{} ({files})", self.tr("Changed files", "更改的文件"));
        let mut children = vec![
            json!({"type":"text","text":caption,"muted":true}),
            self.history_paths_button(),
        ];
        if patch {
            children.push(icon_button(
                "log-detail-patch",
                self.tr("View commit patch", "查看提交补丁"),
                "winc:diff",
                self.job.is_some(),
            ));
        }
        children.push(icon_button(
            "log-export-zip",
            self.tr("Export ZIP", "按目录结构导出 ZIP"),
            "winc:download",
            self.job.is_some(),
        ));
        json!({"type":"box","id":"log-files-header","direction":"row","center":true,"gap":4,"children":children})
    }

    fn history_paths_button(&self) -> Value {
        if self.preferences.log_tree() {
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
        }
    }

    pub(super) fn select_revision(&mut self, item: Option<&str>) {
        self.select_history_items(item);
    }

    pub(super) fn select_history_items<'a>(&mut self, items: impl IntoIterator<Item = &'a str>) {
        let filter = self.history.filter.trim().to_lowercase();
        let selection = items
            .into_iter()
            .filter_map(|id| id.strip_prefix("rev:")?.parse::<usize>().ok())
            .filter(|&index| {
                self.history
                    .entries
                    .get(index)
                    .is_some_and(|entry| matches_filter(&entry.commit, &filter))
            })
            .collect::<BTreeSet<_>>();
        if self.history.selected != selection {
            self.history.selected = selection;
            self.history.extra = None;
            self.history.clear_revision_diff();
            self.render_history();
        }
    }

    pub(super) fn history_action(&mut self, params: &Value, action: &str) -> Result<(), String> {
        let item = params["item"].as_str().unwrap_or("");
        match action {
            "log-more" => return self.more_history(auth::PromptMode::Interactive),
            "log-export-zip" => return self.export_selected_revisions(),
            "log-refresh" => return self.load_history(self.history.target.clone()),
            "log-clear-path" => {
                let target = self
                    .history
                    .target
                    .path()
                    .and_then(|path| self.owner(path))
                    .map_or(Target::All, |root| Target::Repository(root.to_path_buf()));
                return self.load_history(target);
            }
            "log-path-layout" => {
                self.preferences
                    .toggle_log_directory_tree()
                    .map_err(|error| error.to_string())?;
                self.render_history();
                return Ok(());
            }
            "log-back-detail" => {
                self.history.extra = None;
                self.history.clear_revision_diff();
                self.render_history();
                return Ok(());
            }
            "log-detail-patch" => {
                return self
                    .history
                    .single_selection()
                    .map_or(Ok(()), |index| self.open_revision_patch(index));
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
        if params["id"] == "log-review-files" {
            return self.review_file_action(item, action);
        }
        if let Some((revision, file)) = item
            .strip_prefix("change:")
            .and_then(|id| id.split_once(':'))
            && let Some(index) = self
                .history
                .single_selection()
                .filter(|index| revision.parse::<usize>() == Ok(*index))
            && let Some(entry) = self.history.entries.get(index).cloned()
            && let Some(file) = file
                .parse::<usize>()
                .ok()
                .and_then(|at| entry.commit.changes.get(at))
                .filter(|file| file.file())
                .cloned()
        {
            let revision = entry.commit.revision;
            if matches!(action, "log-local" | "log-restore") {
                let local = self.local_history_file(&entry, &file);
                return self.review_local_action(action, &entry, &file, revision, local);
            }
            return self.schedule_revision_diff(item, move |worker| {
                let (old_path, old_revision) = file.copy.as_ref().map_or(
                    (file.path.as_str(), revision.saturating_sub(1)),
                    |(source, n)| (source.as_str(), *n),
                );
                let left = if file.action == 'A' && file.copy.is_none() {
                    String::new()
                } else {
                    read_revision_text(worker, &entry, old_path, old_revision)?
                };
                let right = if file.action == 'D' {
                    String::new()
                } else {
                    read_revision_text(worker, &entry, &file.path, revision)?
                };
                Ok(revision_diff_params(
                    &file.path,
                    old_revision,
                    revision,
                    left,
                    right,
                ))
            });
        }
        Ok(())
    }

    fn schedule_revision_diff(
        &mut self,
        key: &str,
        read: impl FnOnce(&mut jobs::Worker<W>) -> Result<Value, String> + Send + 'static,
    ) -> Result<(), String> {
        let diff = &self.history.diff;
        if diff.pending.as_deref() == Some(key)
            || diff
                .recent
                .as_ref()
                .is_some_and(|(recent, sent)| recent == key && sent.elapsed() < DIFF_DEBOUNCE)
        {
            return Ok(());
        }
        self.require_idle()?;
        if let Some((key, params)) = self.history.diff.ready.take_if(|(ready, _)| ready == key) {
            return self.open_revision_diff(key, params);
        }
        let clicked = Instant::now();
        let key = key.to_owned();
        let pending = key.clone();
        self.start_job(
            self.tr("Reading revisions", "正在读取修订"),
            move |worker| {
                let result = read(worker);
                (result, worker.cancelled())
            },
            move |app, (result, cancelled)| {
                if app.history.diff.pending.as_ref() != Some(&key) {
                    return Ok(());
                }
                app.history.diff.pending = None;
                if cancelled {
                    return Ok(());
                }
                let params = result?;
                if clicked.elapsed() < DIFF_OPEN_WINDOW {
                    app.open_revision_diff(key, params)
                } else {
                    app.cache_revision_diff(key, params);
                    Ok(())
                }
            },
        )?;
        self.history.diff.pending = Some(pending);
        Ok(())
    }

    fn open_revision_diff(&mut self, key: String, params: Value) -> Result<(), String> {
        let result = self.client.call_with_error("winc/showDiff", params.clone());
        // Clicks queued while the host was answering still count as duplicates.
        self.history.diff.recent = Some((key.clone(), Instant::now()));
        match result {
            Ok(_) => Ok(()),
            Err(error) if error.is_no_interaction() => {
                self.cache_revision_diff(key, params);
                Ok(())
            }
            Err(error) => Err(error.into_error_string()),
        }
    }

    fn cache_revision_diff(&mut self, key: String, params: Value) {
        self.history.diff.ready = Some((key, params));
        self.notice(
            self.tr(
                "Contents ready. Click the file again to open the diff.",
                "修订内容已就绪，再点一次文件即可查看对比。",
            ),
            false,
        );
    }

    fn review_local_action(
        &mut self,
        action: &str,
        entry: &Entry,
        file: &xml::LogChange,
        revision: u64,
        local: Option<PathBuf>,
    ) -> Result<(), String> {
        match action {
            "log-restore" => {
                let local = local.filter(|path| path.is_file()).ok_or_else(|| {
                    self.tr(
                        "No working file at this repository path",
                        "工作副本中没有这个文件",
                    )
                    .to_owned()
                })?;
                let text = |key| ui::localized_text(self.chinese, key);
                let detail = format!(
                    "{}\n\n{} r{revision}",
                    local.display(),
                    text("confirmRestoreImpact")
                );
                if !self.confirmed(
                    text("confirmRestoreRevision"),
                    &detail,
                    text("confirmRestore"),
                    true,
                )? {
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
                let text = self.cat_revision(entry, &file.path, revision)?;
                let parent = local.parent().ok_or("Invalid path")?;
                let mut temp =
                    tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
                temp.write_all(text.as_bytes())
                    .map_err(|error| error.to_string())?;
                let mode = std::fs::metadata(&local)
                    .map_err(|error| error.to_string())?
                    .permissions();
                std::fs::set_permissions(temp.path(), mode).map_err(|error| error.to_string())?;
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
                let text = self.cat_revision(entry, &file.path, revision)?;
                let previous = format!("r{revision}");
                let working_copy = self.tr("Working copy", "本地");
                self.client.call("winc/showDiff",json!({"title":diff_title(&file.path, &previous, working_copy),
                        "left":{"text":text,"title":previous},"right":{"path":local,"title":working_copy}}))?;
            }
            _ => {}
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
        let out = self.run(Some(&entry.root), &revision_cat_args(entry, path, revision))?;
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
            self.inline_blame.retry();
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
        let items: Vec<_> = lines
            .iter()
            .filter_map(|line| {
                let current = positions.get(&line.line)?;
                Some(self.blame_note(*current, line))
            })
            .take(10_000)
            .collect();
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
        self.open_history_page()?;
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

fn diff_file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn revision_diff_params(path: &str, old: u64, new: u64, left: String, right: String) -> Value {
    let old = format!("r{old}");
    let new = format!("r{new}");
    let file_name = diff_file_name(path);
    json!({"title":diff_title(path, &old, &new),
        "left":{"text":left,"title":diff_side_title(&old, file_name)},
        "right":{"text":right,"title":diff_side_title(&new, file_name)}})
}

fn revision_cat_args(entry: &Entry, path: &str, revision: u64) -> Vec<String> {
    let target = format!("{}@{revision}", svn::url_path(&entry.info.repository, path));
    args(&["cat", "-r", &revision.to_string()], [target])
}

fn read_revision_text<W>(
    worker: &mut jobs::Worker<W>,
    entry: &Entry,
    path: &str,
    revision: u64,
) -> Result<String, String> {
    let out = worker.run(Some(&entry.root), &revision_cat_args(entry, path, revision))?;
    out.text().map(str::to_owned)
}

fn diff_title(path: &str, left: &str, right: &str) -> String {
    let file = diff_file_name(path);
    format!("{file} · {left} ↔ {right}")
}

fn revision_mark(action: char) -> &'static str {
    match action {
        'A' => "added",
        'D' => "deleted",
        _ => "modified",
    }
}

fn matches_filter(commit: &xml::LogEntry, filter: &str) -> bool {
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

pub(super) fn blame_positions(base: &str, current: &str) -> BTreeMap<usize, usize> {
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
    fn empty_log_shows_a_spinner_until_the_load_is_cancelled() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        let sizes = [559.0, 560.0].map(|width| Size {
            width,
            height: 400.0,
        });
        let assert_loading = |app: &Workspace<Vec<u8>>| {
            for size in sizes {
                let nodes = app.history_nodes(Page::Dock, size);
                assert_eq!(nodes.len(), 2);
                assert_eq!(nodes[0]["id"], "log-header");
                assert_eq!(
                    nodes[1],
                    json!({"type":"box","id":"log-loading-state","grow":true,"center":true,"children":[
                        {"type":"box","id":"log-loading","center":true,"gap":6,"children":[
                            {"type":"progress","kind":"spinner"},
                            {"type":"text","muted":true,"text":"Loading log…"}
                        ]}
                    ]})
                );
            }
        };
        let assert_empty = |app: &Workspace<Vec<u8>>, message| {
            for size in sizes {
                let nodes = app.history_nodes(Page::Dock, size);
                assert_eq!(nodes.len(), 2);
                assert_eq!(nodes[0]["id"], "log-header");
                assert_eq!(
                    nodes[1],
                    json!({"type":"box","id":"log-empty-state","grow":true,"center":true,"gap":4,"children":[
                        {"type":"text","muted":true,"text":message}
                    ]})
                );
            }
        };

        app.pending_history = true;
        assert_loading(&app);
        app.cancel_job();
        assert!(!app.pending_history);
        assert_empty(&app, "No revisions");

        app.history.set_filter("test");
        app.start_history_job(
            LoadKind::List,
            auth::PromptMode::Silent,
            |_| (),
            |_, ()| Ok(()),
        )
        .unwrap();
        assert_loading(&app);
        app.cancel_job();
        assert!(app.job.is_some());
        assert_empty(&app, "No matching revisions");

        app.reset_scope();
        app.chinese = true;
        assert_empty(&app, "暂无修订");
        app.history.set_filter("r12");
        assert_empty(&app, "没有匹配的修订");
        app.shutdown();
    }

    #[test]
    fn log_path_filter_uses_the_working_copy_and_falls_back_for_unmanaged_paths() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        let root = PathBuf::from("/workspace/copy");
        let relative = Path::new("docs").join("release-notes-local.md");
        let outside = PathBuf::from("/other/file.txt");
        app.repositories.insert(root.clone(), Repository::default());

        for (target, expected, chinese, label) in [
            (
                Target::Path(root.join(&relative)),
                relative,
                false,
                "Clear path filter",
            ),
            (
                Target::Path(root.clone()),
                PathBuf::from("."),
                true,
                "清除路径筛选",
            ),
            (
                Target::Revision(outside.clone(), 12),
                outside,
                false,
                "Clear path filter",
            ),
        ] {
            app.chinese = chinese;
            app.history.target = target;
            for (width, wide) in [(559.0, false), (560.0, true), (2200.0, true)] {
                let nodes = app.history_nodes(
                    Page::Dock,
                    Size {
                        width,
                        height: 300.0,
                    },
                );
                let rows = node(&nodes, "log-header")["children"].as_array().unwrap();
                let toolbar = rows[0]["children"].as_array().unwrap();
                assert_eq!(toolbar[1]["id"], "log-filter");
                assert_eq!(toolbar[1]["type"], "input");
                assert_eq!(
                    toolbar[1]["placeholder"],
                    if chinese {
                        "按说明、作者或修订号筛选"
                    } else {
                        "Filter by message, author, or revision"
                    }
                );
                assert_eq!(toolbar[3]["id"], "log-move-view");
                let filter = if wide {
                    assert_eq!(rows.len(), 1);
                    &toolbar[4..]
                } else {
                    assert_eq!(rows.len(), 2);
                    assert_eq!(toolbar.len(), 4);
                    rows[1]["children"].as_array().unwrap()
                };
                assert_eq!(filter.len(), 2);
                assert_eq!(filter[0]["id"], "log-clear-path");
                assert_eq!(filter[0]["icon"], "winc:clean");
                assert_eq!(filter[0]["text"], label);
                assert_eq!(filter[0]["tooltip"], label);
                assert_eq!(filter[1]["text"], expected.display().to_string());
            }
        }

        app.repositories.clear();
        app.history_action(&json!({}), "log-clear-path").unwrap();
        assert!(matches!(app.history.target, Target::All));
        app.shutdown();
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
                ('M', "/src"),
            ]
            .into_iter()
            .map(|(action, path)| xml::LogChange {
                path: path.into(),
                action,
                props_modified: false,
                kind: if path == "/src" {
                    xml::PathKind::Directory
                } else {
                    xml::PathKind::File
                },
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
            scope: root.clone(),
            info: info.clone(),
            commit,
        });
        app.history.streams.push(Stream {
            root: root.clone(),
            scope: root,
            info,
            end: Some(11),
            done: false,
            buffered: VecDeque::new(),
        });
        let narrow_size = Size {
            width: 559.0,
            height: 290.0,
        };

        let stacked = app.history_nodes(Page::Dock, narrow_size);
        assert_eq!(node(&stacked, "log-detail")["style"], "card");
        assert_eq!(node(&stacked, "log-detail")["gap"], 4);
        assert!(
            node(&stacked, "log-detail")["children"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Select a revision")
        );
        assert!(stacked.iter().all(|node| node["id"] != "log-columns"));
        let pagination = |count, label| {
            json!({"type":"box","center":true,"children":[
                {"type":"text","id":"log-pagination","muted":true,"spans":[
                    count, {"text":label,"link":"log-more"}
                ]}
            ]})
        };
        assert_eq!(
            node(&stacked, "log-list")["children"][1],
            pagination("Showing 1 · ", "Load more")
        );
        let wide_size = Size {
            width: 560.0,
            height: 290.0,
        };
        app.history.ensure_selection();
        assert_eq!(app.history.single_selection(), Some(0));
        app.history.set_filter(" TEsT ");
        assert_eq!(app.history.single_selection(), Some(0));

        let wide = app.history_nodes(Page::Editor, wide_size);
        let columns = node(&wide, "log-columns");
        let header = node(&wide, "log-header");
        assert_eq!(header["children"][0]["center"], true);
        assert_eq!(header["children"][0]["children"][3]["id"], "log-move-view");
        assert_eq!(
            header["children"][0]["children"][3]["icon"],
            "icons/to-dock.svg"
        );
        assert_eq!(
            header["children"][0]["children"][3]["tooltip"],
            "Move to bottom panel"
        );
        assert_eq!(columns["direction"], "row");
        assert_eq!(columns["gap"], 6);
        let panels = columns["children"].as_array().unwrap();
        assert_eq!(panels[0]["maxHeight"], 250);
        assert_eq!(panels[1]["maxHeight"], 250);
        assert_eq!(
            panels[0]["children"][1],
            pagination("Showing 1 · ", "Load more")
        );
        // Both boxes share the available row width and keep independent scroll areas.
        let expanded = app.history_nodes(
            Page::Editor,
            Size {
                width: 2300.0,
                height: 940.0,
            },
        );
        let expanded_panels = node(&expanded, "log-columns")["children"]
            .as_array()
            .unwrap();
        for (panel, id) in expanded_panels.iter().zip(["log-list", "log-detail"]) {
            assert_eq!(panel["id"], id);
            assert_eq!(panel["maxHeight"], 900);
            assert!(panel.get("width").is_none());
        }
        let list = node(panels[0]["children"].as_array().unwrap(), "log-entries");
        assert_eq!(list["selected"], "rev:0");
        assert!(list.get("searchable").is_none());
        assert!(
            list["items"][0]["detail"]
                .as_str()
                .unwrap()
                .ends_with(" · copy")
        );
        let details = panels[1]["children"].as_array().unwrap();
        assert_eq!(details[3]["type"], "separator");
        let header = &details[4];
        assert_eq!(header["id"], "log-files-header");
        assert_eq!(header["direction"], "row");
        assert_eq!(header["center"], true);
        assert_eq!(header["gap"], 4);
        let actions = header["children"].as_array().unwrap();
        assert_eq!(
            actions[0],
            json!({"type":"text","text":"Changed files (4)","muted":true})
        );
        assert_eq!(actions[1]["id"], "log-path-layout");
        assert_eq!(actions[1]["compact"], true);
        assert_eq!(actions[1]["icon"], "winc:folder");
        assert_eq!(actions[2]["id"], "log-detail-patch");
        assert_eq!(actions[2]["icon"], "winc:diff");
        assert_eq!(actions[2]["compact"], true);
        let changes = node(details, "log-changes");
        assert_eq!(changes["searchable"], true);
        let files = changes["items"].as_array().unwrap();
        let marks: Vec<_> = files
            .iter()
            .map(|row| row["mark"].as_str().unwrap())
            .collect();
        assert_eq!(
            marks,
            ["added", "modified", "deleted", "modified", "modified"]
        );
        assert_eq!(files[1]["file"], "edit.rs");
        assert_eq!(files[1]["detail"], "src");
        assert_eq!(files[1]["tooltip"], "/src/edit.rs");
        app.preferences.directory_tree = true;
        let tree = app.history_details(0);
        assert_eq!(tree[4]["children"][1]["icon"], "winc:list");
        let folders = node(&tree, "log-changes")["items"].as_array().unwrap();
        let folder = folders.iter().find(|row| row["text"] == "src").unwrap();
        assert_eq!(folder["mark"], "modified");
        let edit = &folder["items"][0];
        assert_eq!(edit["id"], files[1]["id"]);
        assert_eq!(edit["detail"], "");
        assert_eq!(edit["tooltip"], "/src/edit.rs");
        app.preferences.log_directory_tree = Some(false);
        assert_eq!(app.history_details(0), *details);
        assert_eq!(details[2]["text"], "change files\n\nfull commit message");
        let expected = DateTime::parse_from_rfc3339(date)
            .unwrap()
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
        assert_eq!(details[1]["text"], format!("tester · {expected}"));

        app.start_history_job(
            LoadKind::More,
            auth::PromptMode::Silent,
            |_| (),
            |_, ()| Ok(()),
        )
        .unwrap();
        let loading = app.history_nodes(Page::Dock, narrow_size);
        let rows = node(&loading, "log-list")["children"].as_array().unwrap();
        assert_eq!(&rows[0], list);
        assert_eq!(
            rows[1],
            json!({"type":"box","id":"log-loading-more","center":true,"gap":2,"children":[
                {"type":"progress","kind":"spinner"},
                {"type":"text","muted":true,"text":"Showing 1 · Loading more…"}
            ]})
        );
        app.cancel_job();
        let cancelled = app.history_nodes(Page::Dock, narrow_size);
        assert_eq!(
            node(&cancelled, "log-list")["children"][1],
            pagination("Showing 1 · ", "Load more")
        );
        app.shutdown();

        app.chinese = true;
        assert_eq!(
            app.history_details(0)[4]["children"][0]["text"],
            "更改的文件 (4)"
        );
        app.history.set_filter("not in this revision");
        assert!(app.history.selected.is_empty());
        let filtered = app.history_nodes(Page::Editor, wide_size);
        let empty = node(&filtered, "log-empty-state");
        assert_eq!(empty["grow"], true);
        assert_eq!(empty["center"], true);
        let list = empty["children"].as_array().unwrap();
        assert_eq!(list[0]["text"], "没有匹配的修订");
        assert_eq!(list[1], pagination("已显示 0 条 · ", "加载更多"));

        app.history.streams[0].done = true;
        let finished = app.history_nodes(Page::Editor, wide_size);
        let list = node(&finished, "log-empty-state")["children"]
            .as_array()
            .unwrap();
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn log_filter_matches_message_author_and_revision() {
        let commit = xml::LogEntry {
            revision: 123,
            author: "Tester".into(),
            date: String::new(),
            message: "Build fixes for r12\n\nAlso reviewed by author:alice".into(),
            changes: Vec::new(),
        };
        for filter in ["", "build fixes", "test", "23", "r123", "author:alice"] {
            assert!(matches_filter(&commit, filter), "{filter}");
        }
        for filter in ["r12", "author:tester", "missing"] {
            assert!(!matches_filter(&commit, filter), "{filter}");
        }
    }

    #[test]
    fn historical_diff_titles_use_only_the_file_name() {
        assert_eq!(diff_title("/client.ts", "r4", "r5"), "client.ts · r4 ↔ r5");
        assert_eq!(
            diff_title("/src/界面.vue", "r5", "本地"),
            "界面.vue · r5 ↔ 本地"
        );
    }
}
