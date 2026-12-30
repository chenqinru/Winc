mod export;
mod review;
mod revisions;
mod search;

use super::{
    ui::{diff_side_title, icon_button, short_repo_names},
    *,
};
use chrono::{DateTime, Local};
use std::{collections::VecDeque, sync::Arc};

pub(super) const DEFAULT_PAGE_SIZE: usize = 40;
const MIN_PAGE_SIZE: usize = 10;
const MAX_PAGE_SIZE: usize = 200;
const DIFF_OPEN_WINDOW: Duration = Duration::from_secs(4);
const DIFF_DEBOUNCE: Duration = Duration::from_millis(800);
const REVISION_CACHE_ENTRIES: usize = 32;
const REVISION_CACHE_BYTES: usize = 8 * 1024 * 1024;

pub(super) fn parse_page_size(value: &Value) -> usize {
    value
        .as_f64()
        .filter(|size| size.is_finite() && *size > 0.0 && size.fract() == 0.0)
        .map_or(DEFAULT_PAGE_SIZE, |size| {
            size.clamp(MIN_PAGE_SIZE as f64, MAX_PAGE_SIZE as f64) as usize
        })
}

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
    remote_search: Option<String>,
    saved_log: Option<search::SavedLog>,
    pending_search_selection: Option<BTreeSet<usize>>,
    base: Option<revisions::Revision>,
    extra: Option<revisions::Extra>,
    diff: RevisionDiff,
    revision_cache: RevisionCache,
    auth_required: bool,
}

#[derive(Default)]
struct RevisionDiff {
    pending: Option<String>,
    ready: Option<(String, Value)>,
    recent: Option<(String, Instant)>,
}

#[derive(PartialEq, Eq)]
struct RevisionFile {
    uuid: String,
    url: String,
    revision: u64,
}

impl RevisionFile {
    fn for_entry(entry: &Entry, path: &str, revision: u64) -> Self {
        Self {
            uuid: entry.info.uuid.clone(),
            url: svn::url_path(&entry.info.repository, path),
            revision,
        }
    }

    fn cat_args(&self) -> Vec<String> {
        let revision = self.revision.to_string();
        let target = format!("{}@{revision}", self.url);
        args(&["cat", "-r", &revision], [target])
    }
}

#[derive(Default)]
struct RevisionCache {
    entries: VecDeque<(RevisionFile, Arc<str>)>,
    total_bytes: usize,
}

impl RevisionCache {
    fn get(&mut self, file: &RevisionFile) -> Option<Arc<str>> {
        let at = self.entries.iter().position(|(key, _)| key == file)?;
        let entry = self.entries.remove(at).unwrap();
        let text = Arc::clone(&entry.1);
        self.entries.push_back(entry);
        Some(text)
    }

    fn insert(&mut self, file: RevisionFile, text: Arc<str>) {
        if text.len() > REVISION_CACHE_BYTES {
            return;
        }
        if let Some(at) = self.entries.iter().position(|(key, _)| *key == file) {
            self.total_bytes -= self.entries.remove(at).unwrap().1.len();
        }
        self.total_bytes += text.len();
        self.entries.push_back((file, text));
        while self.entries.len() > REVISION_CACHE_ENTRIES || self.total_bytes > REVISION_CACHE_BYTES
        {
            self.total_bytes -= self.entries.pop_front().unwrap().1.len();
        }
    }
}

enum RevisionSide {
    Text(Arc<str>),
    Fetch(RevisionFile),
}

fn read_revision_sides<W>(
    worker: &mut jobs::Worker<W>,
    root: &Path,
    sides: &[RevisionSide; 2],
) -> [Result<Arc<str>, String>; 2] {
    let text = |output: Output| output.text().map(Arc::<str>::from);
    if let [RevisionSide::Fetch(left), RevisionSide::Fetch(right)] = sides {
        return worker
            .run_pair_readonly(root, left.cat_args(), right.cat_args())
            .map(|result| result.and_then(text));
    }
    sides.each_ref().map(|side| match side {
        RevisionSide::Text(text) => Ok(Arc::clone(text)),
        RevisionSide::Fetch(file) => worker.run(Some(root), &file.cat_args()).and_then(text),
    })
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

    fn current_remote_search(&self) -> bool {
        self.remote_search.as_deref() == Some(self.filter.trim())
    }

    fn local_filter(&self) -> String {
        if self.current_remote_search() {
            String::new()
        } else {
            self.filter.trim().to_lowercase()
        }
    }

    fn ensure_selection(&mut self) {
        let filter = self.local_filter();
        let visible = |entry: &Entry| filter.is_empty() || matches_filter(&entry.commit, &filter);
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

    pub(super) fn close_page(&mut self) {
        self.clear_revision_diff();
        self.revision_cache = RevisionCache::default();
    }
}

pub(super) fn is_revision_diff_action(params: &Value, action: &str) -> bool {
    matches!(
        (params["id"].as_str(), action),
        (
            Some("log-changes"),
            "log-changes" | "log-diff" | "log-local"
        ) | (
            Some("log-review-files"),
            "log-review-files" | "log-diff" | "log-local"
        ) | (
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

impl Stream {
    fn new(root: PathBuf, scope: PathBuf, info: xml::Info) -> Self {
        Self {
            root,
            scope,
            info,
            end: None,
            done: false,
            buffered: VecDeque::new(),
        }
    }

    fn peg(&self) -> String {
        if self.info.file {
            self.info.revision.to_string()
        } else {
            "HEAD".into()
        }
    }

    fn log_url(&self, peg: &str) -> String {
        format!("{}@{peg}", self.info.url)
    }

    fn entry(&self, commit: xml::LogEntry) -> Entry {
        Entry {
            root: self.root.clone(),
            scope: self.scope.clone(),
            info: self.info.clone(),
            commit,
        }
    }
}

struct HistorySource {
    root: PathBuf,
    scope: PathBuf,
    added_remotely: bool,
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
        self.open_page_with_error(page)
            .map_err(protocol::CallError::into_error_string)
    }

    pub(super) fn open_page_with_error(&mut self, page: &str) -> Result<(), protocol::CallError> {
        self.client
            .call_with_error(
                "winc/runCommand",
                json!({"command":format!("page:winc.svn.{page}")}),
            )
            .map(|_| ())
    }

    fn open_history_page(&mut self) -> Result<(), String> {
        let page = self
            .history_view
            .as_ref()
            .map_or(self.log_placement, |view| view.page);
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
        let sources = self.history_sources(&target);
        let job_target = target.clone();
        let page_size = self.log_page_size;
        self.start_history_job(
            LoadKind::List,
            prompts,
            move |worker| {
                let (mut streams, error) = history_streams(worker, &sources);
                let (entries, page_error) = fetch_page(
                    worker,
                    &job_target,
                    &mut streams,
                    BTreeSet::new(),
                    page_size,
                );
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
                    remote_search: None,
                    saved_log: None,
                    pending_search_selection: None,
                    base: app.history.base.take(),
                    extra: None,
                    diff: RevisionDiff::default(),
                    revision_cache: std::mem::take(&mut app.history.revision_cache),
                    auth_required: false,
                };
                app.history.ensure_selection();
                error.map_or(Ok(()), Err)
            },
        )
    }

    fn history_sources(&self, target: &Target) -> Vec<HistorySource> {
        let paths = match target {
            Target::All => self.repositories.keys().cloned().collect(),
            Target::Repository(path) | Target::Path(path) | Target::Revision(path, _) => {
                vec![path.clone()]
            }
        };
        paths
            .into_iter()
            .filter_map(|scope| {
                let root = self.owner(&scope)?.to_path_buf();
                let added_remotely = matches!(target, Target::Path(_))
                    && self.repositories[&root].incoming.get(&scope) == Some(&xml::Incoming::Added);
                Some(HistorySource {
                    root,
                    scope,
                    added_remotely,
                })
            })
            .collect()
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
        let query = self.history.remote_search.clone();
        let page_size = self.log_page_size;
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
                let (entries, error) = if let Some(query) = &query {
                    search::fetch_search_page(worker, &mut streams, query, seen, page_size)
                } else {
                    fetch_page(worker, &target, &mut streams, seen, page_size)
                };
                (!worker.cancelled(), streams, entries, query, error)
            },
            |app, (completed, streams, entries, query, error)| {
                if !completed || app.history.remote_search != query {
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
        let text = |key| ui::localized_text(self.chinese, key);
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
        let trimmed = self.history.filter.trim();
        let filter = self.history.local_filter();
        let loaded = self.history.entries.len();
        let rows: Vec<_> = self.history.entries.iter().enumerate()
            .filter(|(_,entry)| filter.is_empty() || matches_filter(&entry.commit, &filter))
            .take(1500).map(|(index,entry)| {
                let commit = &entry.commit;
                json!({"id":revision_id(index),"text":format!("r{} · {}",commit.revision,commit.message.lines().next().unwrap_or("")),
                    "detail":format!("{} · {} · {}",commit.author,local_date(&commit.date,"%Y-%m-%d"),names[entry.root.as_path()]),
                    "menu":self.revision_menu(entry)})
            }).collect();
        let loading = self.history_load();
        let loading_list = self.pending_history || loading == Some(LoadKind::List);
        if loaded == 0 && loading_list {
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
                if trimmed.is_empty() && self.history.remote_search.is_none() {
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
        let remote_search = self.history.remote_search.is_some();
        let local_filtering = !remote_search && !trimmed.is_empty();
        let loading_more = loading == Some(LoadKind::More);
        let pagination_count = || {
            if remote_search {
                let count = text("historySearchFound").replace("{count}", &shown.to_string());
                return format!("{count} · ");
            }
            match (trimmed.is_empty(), self.chinese) {
                (true, true) => format!("已显示 {shown} 条 · "),
                (true, false) => format!("Showing {shown} · "),
                (false, true) => format!("匹配 {shown} / {loaded} 条 · "),
                (false, false) => format!("{shown} of {loaded} loaded · "),
            }
        };
        if loading_more && !local_filtering {
            let text = format!(
                "{}{}",
                pagination_count(),
                self.tr("Loading more…", "正在加载更多…")
            );
            list.push(
                json!({"type":"box","id":"log-loading-more","center":true,"gap":2,"children":[
                    {"type":"progress","kind":"spinner"},
                    {"type":"text","muted":true,"text":text}
                ]}),
            );
        } else if !remote_search && trimmed.is_empty() && !loading_list && self.history.has_more() {
            list.push(json!({"type":"box","center":true,"children":[
                {"type":"text","id":"log-pagination","muted":true,"spans":[
                    pagination_count(),
                    {"text":self.tr("Load more","加载更多"),"link":"log-more"}
                ]}
            ]}));
        }
        if !trimmed.is_empty() && !loading_list && !self.history.current_remote_search() {
            let label = search::parse_revision_query(trimmed).map_or_else(
                || text("historySearchRepository").to_owned(),
                |revision| text("historyGoToRevision").replace("{revision}", &revision.to_string()),
            );
            let link = json!({"text":label,"link":"log-search-remote"});
            let spans = if local_filtering && loaded > 0 {
                json!([pagination_count(), link])
            } else {
                json!([link])
            };
            list.push(json!({"type":"box","center":true,"children":[
                {"type":"text","id":"log-remote-search","muted":true,"spans":spans}
            ]}));
        }
        if remote_search && !loading_list {
            let mut spans = Vec::new();
            if shown > 0 && !loading_more {
                spans.push(json!(pagination_count()));
                if self.history.has_more() {
                    spans.push(json!({"text":self.tr("Load more","加载更多"),"link":"log-more"}));
                    spans.push(json!(" · "));
                }
            }
            spans.push(json!({"text":text("historyBackToLog"),"link":"log-clear-search"}));
            list.push(json!({"type":"box","center":true,"children":[
                {"type":"text","id":"log-search-footer","muted":true,"spans":spans}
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
            {"id":"log-open-local","title":self.tr("Open working file","打开工作副本文件"),"disabled":deleted},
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
        let filter = self.history.local_filter();
        let selection = items
            .into_iter()
            .filter_map(|id| id.strip_prefix("rev:")?.parse::<usize>().ok())
            .filter(|&index| {
                self.history.entries.get(index).is_some_and(|entry| {
                    filter.is_empty() || matches_filter(&entry.commit, &filter)
                })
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
            "log-search-remote" if !self.history.filter.trim().is_empty() => {
                return self.search_history(self.history.filter.trim().to_owned());
            }
            "log-clear-search" => return self.clear_history_search(),
            "log-refresh" if self.history.current_remote_search() => {
                return self.search_history(self.history.filter.trim().to_owned());
            }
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
            if matches!(action, "log-open-local" | "log-local" | "log-restore") {
                let local = self.local_history_file(&entry, &file);
                return self.review_local_action(item, action, &entry, &file, revision, local);
            }
            let (old_path, old_revision) = file.copy.as_ref().map_or(
                (file.path.as_str(), revision.saturating_sub(1)),
                |(source, n)| (source.as_str(), *n),
            );
            let files = [
                (file.action != 'A' || file.copy.is_some())
                    .then(|| RevisionFile::for_entry(&entry, old_path, old_revision)),
                (file.action != 'D').then(|| RevisionFile::for_entry(&entry, &file.path, revision)),
            ];
            return self.schedule_revision_diff(
                item,
                entry.root,
                files,
                false,
                move |left, right| {
                    revision_diff_params(&file.path, old_revision, revision, left, right)
                },
            );
        }
        Ok(())
    }

    fn schedule_revision_diff(
        &mut self,
        key: &str,
        root: PathBuf,
        files: [Option<RevisionFile>; 2],
        allow_missing: bool,
        build: impl FnOnce(&str, &str) -> Value + Send + 'static,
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
        let sides = files.map(|file| match file {
            Some(file) => self
                .history
                .revision_cache
                .get(&file)
                .map_or(RevisionSide::Fetch(file), RevisionSide::Text),
            None => RevisionSide::Text(Arc::from("")),
        });
        if let [RevisionSide::Text(left), RevisionSide::Text(right)] = &sides {
            return self.open_revision_diff(key, build(left, right));
        }
        let pending = key.clone();
        self.start_job(
            self.tr("Reading revisions", "正在读取修订"),
            move |worker| {
                let results = read_revision_sides(worker, &root, &sides);
                (sides, results, worker.cancelled())
            },
            move |app, (sides, results, cancelled)| {
                if app.history.diff.pending.as_ref() != Some(&key) {
                    return Ok(());
                }
                app.history.diff.pending = None;
                if cancelled {
                    return Ok(());
                }
                for (side, result) in sides.into_iter().zip(&results) {
                    if let (RevisionSide::Fetch(file), Ok(text)) = (side, result) {
                        app.history.revision_cache.insert(file, Arc::clone(text));
                    }
                }
                // A path missing from an intervening revision is an empty review side.
                // Cache only successful SVN output so that this fallback never becomes a hit.
                let [left, right] = results.map(|result| match result {
                    Err(error) if allow_missing && review::missing_revision_path(&error) => {
                        Ok(Arc::from(""))
                    }
                    result => result,
                });
                let (left, right) = (left?, right?);
                let params = build(&left, &right);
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
        match self.client.call_with_error("winc/showDiff", params.clone()) {
            Ok(_) => {
                // Debounce queued clicks only after the host opens the diff.
                self.history.diff.recent = Some((key, Instant::now()));
                Ok(())
            }
            Err(error) => {
                self.history.diff.recent = None;
                if error.is_no_interaction() {
                    self.cache_revision_diff(key, params);
                    Ok(())
                } else {
                    Err(error.into_error_string())
                }
            }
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
        item: &str,
        action: &str,
        entry: &Entry,
        file: &xml::LogChange,
        revision: u64,
        local: Option<PathBuf>,
    ) -> Result<(), String> {
        let local = local
            .filter(|path| path.is_file())
            .ok_or_else(|| self.missing_working_history_file())?;
        match action {
            "log-open-local" => self.open_file(&local),
            "log-restore" => {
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
                let snapshot = RevisionFile::for_entry(entry, &file.path, revision);
                return self.restore_history_revision(entry.root.clone(), local, snapshot);
            }
            "log-local" => {
                let previous = format!("r{revision}");
                let working_copy = self.tr("Working copy", "本地");
                let title = diff_title(&file.path, &previous, working_copy);
                let snapshot = RevisionFile::for_entry(entry, &file.path, revision);
                return self.schedule_revision_diff(
                    &format!("local:{item}"),
                    entry.root.clone(),
                    [Some(snapshot), None],
                    false,
                    move |text, _| json!({"title":title,
                        "left":{"text":text,"title":previous},"right":{"path":local,"title":working_copy}}),
                );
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

    fn missing_working_history_file(&self) -> &'static str {
        self.tr(
            "No working file at this repository path",
            "工作副本中没有这个文件",
        )
    }

    fn ensure_history_file_saved(&self, path: &Path) -> Result<(), String> {
        if self
            .documents
            .values()
            .any(|doc| doc.path == path && doc.modified)
        {
            return Err(self
                .tr(
                    "Save the editor buffer before restoring",
                    "请先保存编辑器中的文件",
                )
                .into());
        }
        Ok(())
    }

    fn restore_history_revision(
        &mut self,
        root: PathBuf,
        local: PathBuf,
        snapshot: RevisionFile,
    ) -> Result<(), String> {
        if let Some(text) = self.history.revision_cache.get(&snapshot) {
            return self.write_history_revision(&local, &text);
        }
        self.ensure_history_file_saved(&local)?;
        self.start_job(
            self.tr("Reading revisions", "正在读取修订"),
            move |worker| {
                let result = worker
                    .run(Some(&root), &snapshot.cat_args())
                    .and_then(|output| output.text().map(Arc::<str>::from));
                (snapshot, result, worker.cancelled())
            },
            move |app, (snapshot, result, cancelled)| {
                if cancelled {
                    return Ok(());
                }
                let text = result?;
                app.history
                    .revision_cache
                    .insert(snapshot, Arc::clone(&text));
                app.write_history_revision(&local, &text)
            },
        )
    }

    fn write_history_revision(&mut self, path: &Path, text: &str) -> Result<(), String> {
        self.ensure_history_file_saved(path)?;
        if !path.is_file() {
            return Err(self.missing_working_history_file().into());
        }
        let parent = path.parent().ok_or("Invalid path")?;
        let mut temp =
            tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
        temp.write_all(text.as_bytes())
            .map_err(|error| error.to_string())?;
        let permissions = std::fs::metadata(path)
            .map_err(|error| error.to_string())?
            .permissions();
        std::fs::set_permissions(temp.path(), permissions).map_err(|error| error.to_string())?;
        temp.persist(path).map_err(|error| error.to_string())?;
        self.schedule_refresh(false);
        Ok(())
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

fn history_streams<W>(
    worker: &mut jobs::Worker<W>,
    sources: &[HistorySource],
) -> (Vec<Stream>, Option<String>) {
    let mut streams = Vec::new();
    let mut error = None;
    let mut locations = Vec::new();
    let mut tasks = Vec::new();
    for HistorySource {
        root,
        scope,
        added_remotely,
    } in sources
    {
        if worker.cancelled() {
            break;
        }
        let source = if *added_remotely {
            let Some(url) = incoming::working_copy_url(worker, root, scope) else {
                error = Some("Unable to find the SVN URL for this path".to_owned());
                continue;
            };
            format!("{url}@HEAD")
        } else {
            svn::target(scope)
        };
        locations.push((root, scope));
        tasks.push((root.as_path(), args(&["info", "--xml"], [source])));
    }
    for ((root, scope), result) in locations.into_iter().zip(worker.run_batch_readonly(&tasks)) {
        match result.and_then(|output| xml::info(output.text()?)) {
            Ok(info) => streams.push(Stream::new(root.clone(), scope.clone(), info)),
            Err(reason) => error = Some(reason),
        }
    }
    (streams, error)
}

fn stream_log_args(target: &Target, stream: &Stream, page_size: usize) -> Vec<String> {
    let peg = stream.peg();
    let url = stream.log_url(&peg);
    let range = match (target, stream.end) {
        (Target::Revision(_, revision), _) => revision.to_string(),
        (_, Some(end)) => format!("{end}:1"),
        (_, None) => format!("{peg}:1"),
    };
    let limit = page_size.to_string();
    args(
        &["log", "--xml", "--verbose", "--limit", &limit, "-r", &range],
        [url],
    )
}

fn fill_streams<W>(
    worker: &mut jobs::Worker<W>,
    target: &Target,
    streams: &mut [Stream],
    page_size: usize,
) -> Option<String> {
    let mut indices = Vec::new();
    let mut tasks = Vec::new();
    for (index, stream) in streams.iter().enumerate() {
        if !stream.done && stream.buffered.is_empty() {
            indices.push(index);
            tasks.push((
                stream.root.as_path(),
                stream_log_args(target, stream, page_size),
            ));
        }
    }
    let results = worker.run_batch_readonly(&tasks);
    let mut error = None;
    for (index, result) in indices.into_iter().zip(results) {
        let stream = &mut streams[index];
        match result.and_then(|output| xml::log(output.text()?)) {
            Ok(log) => {
                stream.end = log.last().and_then(|entry| entry.revision.checked_sub(1));
                stream.done = log.len() < page_size || stream.end == Some(0);
                stream.buffered = log.into();
            }
            Err(reason) => {
                stream.done = true;
                error = Some(reason);
            }
        }
    }
    error
}

fn fetch_page<W>(
    worker: &mut jobs::Worker<W>,
    target: &Target,
    streams: &mut [Stream],
    seen: BTreeSet<(String, u64)>,
    page_size: usize,
) -> (Vec<Entry>, Option<String>) {
    merge_log_page(worker, streams, seen, page_size, |worker, streams| {
        fill_streams(worker, target, streams, page_size)
    })
}

fn merge_log_page<W>(
    worker: &mut jobs::Worker<W>,
    streams: &mut [Stream],
    mut seen: BTreeSet<(String, u64)>,
    page_size: usize,
    mut fill: impl FnMut(&mut jobs::Worker<W>, &mut [Stream]) -> Option<String>,
) -> (Vec<Entry>, Option<String>) {
    let mut error = None;
    let mut entries = Vec::with_capacity(page_size);
    while entries.len() < page_size && !worker.cancelled() {
        if let Some(reason) = fill(worker, streams) {
            error = Some(reason);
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
            entries.push(stream.entry(commit));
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

fn revision_diff_params(path: &str, old: u64, new: u64, left: &str, right: &str) -> Value {
    let old = format!("r{old}");
    let new = format!("r{new}");
    let file_name = diff_file_name(path);
    json!({"title":diff_title(path, &old, &new),
        "left":{"text":left,"title":diff_side_title(&old, file_name)},
        "right":{"text":right,"title":diff_side_title(&new, file_name)}})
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

    #[test]
    fn log_page_size_defaults_for_invalid_values_and_clamps_whole_numbers() {
        for (value, expected) in [
            (Value::Null, 40),
            (json!("20"), 40),
            (json!(false), 40),
            (json!(-1), 40),
            (json!(-10.0), 40),
            (json!(10.5), 40),
            (json!(200.5), 40),
            (json!(f64::INFINITY), 40),
            (json!(0), 40),
            (json!(0.0), 40),
            (json!(-0.0), 40),
            (json!(9), 10),
            (json!(10), 10),
            (json!(31), 31),
            (json!(31.0), 31),
            (json!(200), 200),
            (json!(201), 200),
            (json!(1e30), 200),
            (json!(u64::MAX), 200),
        ] {
            assert_eq!(parse_page_size(&value), expected, "{value}");
        }
    }

    fn revision_file(revision: u64) -> RevisionFile {
        RevisionFile {
            uuid: "test-repository".into(),
            url: "svn://example.test/project/file.txt".into(),
            revision,
        }
    }

    #[test]
    fn revision_cache_refreshes_lru_order_and_evicts_at_the_entry_limit() {
        let mut cache = RevisionCache::default();
        for revision in 0..REVISION_CACHE_ENTRIES as u64 {
            cache.insert(revision_file(revision), Arc::from("txt"));
        }
        assert_eq!(cache.get(&revision_file(0)).as_deref(), Some("txt"));
        cache.insert(
            revision_file(REVISION_CACHE_ENTRIES as u64),
            Arc::from("new"),
        );
        assert_eq!(cache.entries.len(), REVISION_CACHE_ENTRIES);
        assert_eq!(cache.total_bytes, REVISION_CACHE_ENTRIES * 3);
        assert!(cache.get(&revision_file(1)).is_none());
        assert_eq!(cache.get(&revision_file(0)).as_deref(), Some("txt"));
        cache.insert(revision_file(0), Arc::from(""));
        assert_eq!(cache.total_bytes, (REVISION_CACHE_ENTRIES - 1) * 3);
        assert_eq!(cache.get(&revision_file(0)).as_deref(), Some(""));
    }

    #[test]
    fn revision_cache_enforces_the_byte_limit_and_skips_oversized_content() {
        let mut cache = RevisionCache::default();
        let half: Arc<str> = Arc::from("x".repeat(REVISION_CACHE_BYTES / 2));
        cache.insert(revision_file(1), Arc::clone(&half));
        cache.insert(revision_file(2), half);
        assert_eq!(cache.total_bytes, REVISION_CACHE_BYTES);

        cache.get(&revision_file(1)).unwrap();
        cache.insert(revision_file(3), Arc::from("中"));
        assert_eq!(cache.total_bytes, REVISION_CACHE_BYTES / 2 + 3);
        assert!(cache.get(&revision_file(2)).is_none());
        assert_eq!(cache.entries.front().unwrap().0.revision, 1);

        cache.insert(
            revision_file(4),
            Arc::from("x".repeat(REVISION_CACHE_BYTES + 1)),
        );
        assert!(cache.get(&revision_file(4)).is_none());
        assert_eq!(cache.total_bytes, REVISION_CACHE_BYTES / 2 + 3);
        assert_eq!(cache.entries.len(), 2);
    }

    pub(super) fn node<'a>(nodes: &'a [Value], id: &str) -> &'a Value {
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
        let assert_empty = |app: &Workspace<Vec<u8>>, message, has_search| {
            for size in sizes {
                let nodes = app.history_nodes(Page::Dock, size);
                assert_eq!(nodes.len(), 2);
                assert_eq!(nodes[0]["id"], "log-header");
                let empty = node(&nodes, "log-empty-state");
                assert_eq!(
                    empty["children"][0],
                    json!({"type":"text","muted":true,"text":message})
                );
                assert_eq!(
                    empty["children"].as_array().unwrap().len(),
                    if has_search { 2 } else { 1 }
                );
            }
        };

        app.pending_history = true;
        assert_loading(&app);
        app.cancel_job();
        assert!(!app.pending_history);
        assert_empty(&app, "No revisions", false);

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
        assert_empty(&app, "No matching revisions", true);

        app.reset_scope();
        app.chinese = true;
        assert_empty(&app, "暂无修订", false);
        app.history.set_filter("r12");
        assert_empty(&app, "没有匹配的修订", true);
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
        let search = |count, label| {
            json!({"type":"box","center":true,"children":[
                {"type":"text","id":"log-remote-search","muted":true,"spans":[
                    count, {"text":label,"link":"log-search-remote"}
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
            search("1 of 1 loaded · ", "Search repository")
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
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1], search("1 of 1 loaded · ", "Search repository"));
        app.cancel_job();
        let cancelled = app.history_nodes(Page::Dock, narrow_size);
        assert_eq!(
            node(&cancelled, "log-list")["children"][1],
            search("1 of 1 loaded · ", "Search repository")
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
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["text"], "没有匹配的修订");
        assert_eq!(list[1], search("匹配 0 / 1 条 · ", "在仓库中搜索"));

        app.history.streams[0].done = true;
        let finished = app.history_nodes(Page::Editor, wide_size);
        let list = node(&finished, "log-empty-state")["children"]
            .as_array()
            .unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1], search("匹配 0 / 1 条 · ", "在仓库中搜索"));
    }

    #[test]
    fn history_local_filter_merges_the_count_with_the_repository_search_link() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        let root = PathBuf::from("/workspace/copy");
        let info = xml::Info {
            url: "file:///repo".into(),
            repository: "file:///repo".into(),
            uuid: "copy".into(),
            revision: 3,
            file: false,
        };
        app.history.entries = [(3, "fix docs"), (2, "update tests")]
            .into_iter()
            .map(|(revision, message)| Entry {
                root: root.clone(),
                scope: root.clone(),
                info: info.clone(),
                commit: xml::LogEntry {
                    revision,
                    author: "tester".into(),
                    date: String::new(),
                    message: message.into(),
                    changes: Vec::new(),
                },
            })
            .collect();
        app.history.streams.push(Stream {
            root: root.clone(),
            scope: root,
            info,
            end: Some(1),
            done: false,
            buffered: VecDeque::new(),
        });
        for loading in [false, true] {
            if loading {
                app.start_history_job(
                    LoadKind::More,
                    auth::PromptMode::Silent,
                    |_| (),
                    |_, ()| Ok(()),
                )
                .unwrap();
            }
            for (chinese, filter, container, count) in [
                (false, "", "log-list", "Showing 2"),
                (true, "", "log-list", "已显示 2 条"),
                (false, "docs", "log-list", "1 of 2 loaded"),
                (true, "docs", "log-list", "匹配 1 / 2 条"),
                (false, "absent", "log-empty-state", "0 of 2 loaded"),
                (true, "absent", "log-empty-state", "匹配 0 / 2 条"),
            ] {
                app.chinese = chinese;
                app.history.set_filter(filter);
                let nodes = app.history_nodes(Page::Dock, Size::default());
                let children = node(&nodes, container)["children"].as_array().unwrap();
                if !filter.is_empty() {
                    assert_eq!(children.len(), 2);
                    assert_eq!(children[1]["center"], true);
                    let search = &children[1]["children"][0];
                    assert_eq!(search["id"], "log-remote-search");
                    let label = if chinese {
                        "在仓库中搜索"
                    } else {
                        "Search repository"
                    };
                    assert_eq!(
                        search["spans"],
                        json!([format!("{count} · "), {"text":label,"link":"log-search-remote"}])
                    );
                } else if loading {
                    let label = if chinese {
                        "正在加载更多…"
                    } else {
                        "Loading more…"
                    };
                    assert_eq!(
                        node(children, "log-loading-more")["children"][1]["text"],
                        format!("{count} · {label}")
                    );
                } else {
                    let label = if chinese { "加载更多" } else { "Load more" };
                    let spans = &children[1]["children"][0]["spans"];
                    assert_eq!(
                        *spans,
                        json!([format!("{count} · "), {"text":label,"link":"log-more"}])
                    );
                }
            }
        }
        app.shutdown();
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
