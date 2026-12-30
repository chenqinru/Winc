mod auth;
mod blame;
mod branches;
mod commit;
mod conflict;
mod errors;
mod generate;
mod history;
mod ignore;
mod incoming;
mod jobs;
mod marks;
mod sidebar;
mod ui;

use crate::{
    discovery,
    preferences::Preferences,
    protocol::{self, Client},
    svn::{
        self,
        runner::{Auth, Failure, Output, Runner, classify},
        xml::{self, Change},
    },
};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Repository {
    changes: BTreeMap<PathBuf, Change>,
    incoming: BTreeMap<PathBuf, xml::Incoming>,
    branch: branches::BranchCache,
    error: Option<String>,
    external: bool,
}

#[derive(Default)]
struct OpenDocument {
    path: PathBuf,
    text: String,
    revision: u64,
    baseline: Option<String>,
    modified: bool,
    marked: bool,
    sent_baseline: bool,
}

pub struct Workspace<W> {
    pub client: Client<W>,
    root: Option<PathBuf>,
    folders: Vec<PathBuf>,
    repositories: BTreeMap<PathBuf, Repository>,
    externals: BTreeSet<PathBuf>,
    reported_scope: (Vec<PathBuf>, Vec<PathBuf>),
    selected: BTreeSet<PathBuf>,
    pick: Option<PathBuf>,
    active_file: Option<PathBuf>,
    documents: BTreeMap<u64, OpenDocument>,
    dirty_documents: BTreeSet<u64>,
    line_baseline_limit: usize,
    refresh: Option<(Instant, bool)>,
    refresh_revision: u64,
    next_manual_refresh: Option<Instant>,
    preferences: Preferences,
    ignore: GlobSet,
    runner: Runner,
    auth: auth::Session,
    auth_declined: bool,
    auth_required: bool,
    open: BTreeSet<String>,
    actions: BTreeMap<String, sidebar::Row>,
    changes_expanded: BTreeMap<String, bool>,
    quiet_expanded: Option<bool>,
    message: String,
    generation: Option<generate::Generation>,
    always_visible: bool,
    repository_scan_depth: usize,
    show_confirm: bool,
    chinese: bool,
    history: history::History,
    history_view: Option<history::View>,
    log_placement: history::Page,
    log_page_size: usize,
    output_revision: Option<u64>,
    blamed: BTreeSet<u64>,
    inline_blame: blame::Inline,
    pending_blame: BTreeSet<PathBuf>,
    merges: BTreeMap<u64, PathBuf>,
    scope_generation: u64,
    job: Option<jobs::Job<W>>,
    pending_resolutions: Vec<Value>,
    pending_history: bool,
    incoming_diff: Option<(PathBuf, String)>,
    pending_branch: Option<branches::Pending>,
    output_page: usize,
    changes_width: u32,
}

fn path(place: &Value) -> Option<PathBuf> {
    place["path"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn folders(value: &Value) -> Vec<PathBuf> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(path)
        .collect()
}

fn args(options: &[&str], targets: impl IntoIterator<Item = String>) -> Vec<String> {
    options
        .iter()
        .map(|arg| (*arg).to_owned())
        .chain(["--".into()])
        .chain(targets)
        .collect()
}

impl<W: Write + 'static> Workspace<W> {
    pub fn new(client: Client<W>) -> Self {
        Self {
            client,
            root: None,
            folders: Vec::new(),
            repositories: BTreeMap::new(),
            externals: BTreeSet::new(),
            reported_scope: Default::default(),
            selected: BTreeSet::new(),
            pick: None,
            active_file: None,
            documents: BTreeMap::new(),
            dirty_documents: BTreeSet::new(),
            line_baseline_limit: 0,
            refresh: None,
            refresh_revision: 0,
            next_manual_refresh: None,
            preferences: Preferences::default(),
            ignore: GlobSet::empty(),
            runner: Runner::default(),
            auth: auth::Session::default(),
            auth_declined: false,
            auth_required: false,
            open: BTreeSet::new(),
            actions: BTreeMap::new(),
            changes_expanded: BTreeMap::new(),
            quiet_expanded: None,
            message: String::new(),
            generation: None,
            always_visible: false,
            repository_scan_depth: discovery::DEFAULT_SCAN_DEPTH,
            show_confirm: false,
            chinese: false,
            history: history::History::default(),
            history_view: None,
            log_placement: history::Page::Dock,
            log_page_size: history::DEFAULT_PAGE_SIZE,
            output_revision: None,
            blamed: BTreeSet::new(),
            inline_blame: blame::Inline::default(),
            pending_blame: BTreeSet::new(),
            merges: BTreeMap::new(),
            scope_generation: 0,
            job: None,
            pending_resolutions: Vec::new(),
            pending_history: false,
            incoming_diff: None,
            pending_branch: None,
            output_page: 0,
            changes_width: sidebar::DEFAULT_WIDTH,
        }
    }

    fn tr<'a>(&self, en: &'a str, zh: &'a str) -> &'a str {
        if self.chinese { zh } else { en }
    }

    fn scope(&self) -> &str {
        self.root
            .as_deref()
            .or_else(|| self.folders.first().map(PathBuf::as_path))
            .and_then(Path::to_str)
            .unwrap_or("")
    }

    fn reset_scope(&mut self) {
        self.scope_generation += 1;
        self.cancel_generation();
        self.cancel_job();
        self.pending_resolutions.clear();
        self.pending_history = false;
        self.incoming_diff = None;
        self.pending_branch = None;
        self.reset_inline_blame();
        self.repositories.clear();
        self.externals.clear();
        self.report_scope();
        self.preferences = Preferences::load(self.scope());
        self.selected.clear();
        self.changes_expanded.clear();
        self.quiet_expanded = None;
        self.history = history::History::default();
        self.runner.clear_output();
        self.output_page = 0;
        self.merges.clear();
        self.pick = None;
    }

    fn hide_page(&mut self, page: &str) {
        self.client
            .notify("winc/setPageVisible", json!({"page":page,"visible":false}));
    }

    fn report_scope(&mut self) {
        const MAX_SCOPE_PATHS: usize = 256;
        let mut roots: Vec<_> = self
            .repositories
            .keys()
            .take(MAX_SCOPE_PATHS)
            .cloned()
            .collect();
        let mut exclude: Vec<_> = self
            .externals
            .iter()
            .filter(|path| !self.repositories.contains_key(*path))
            .cloned()
            .collect();
        if exclude.len() > MAX_SCOPE_PATHS {
            // Dropping exclusions would expose commands inside unmanaged externals.
            roots.clear();
            exclude.clear();
        }
        let scope = (roots, exclude);
        if self.reported_scope != scope {
            self.client
                .notify("winc/setScope", json!({"roots":scope.0,"exclude":scope.1}));
            self.reported_scope = scope;
        }
    }

    fn close_workspace_pages(&mut self) {
        self.pending_history = false;
        self.history_view = None;
        self.output_revision = None;
        self.open.remove("output");
        self.hide_page(history::Page::Dock.id());
        self.hide_page(history::Page::Editor.id());
        self.hide_page("output");
    }

    fn active_history_event(&self, params: &Value) -> bool {
        self.history_view
            .as_ref()
            .is_some_and(|view| view.matches(params))
    }

    fn save_preferences(&mut self) -> Result<(), String> {
        self.preferences
            .save(self.scope())
            .map_err(|error| error.to_string())
    }

    fn settings(&mut self, settings: &Value) {
        self.always_visible = settings["alwaysVisible"] == true;
        self.repository_scan_depth = discovery::parse_scan_depth(&settings["repositoryScanDepth"]);
        self.log_placement = if settings["logPlacement"] == "editor" {
            history::Page::Editor
        } else {
            history::Page::Dock
        };
        self.log_page_size = history::parse_page_size(&settings["logPageSize"]);
        let executable = settings["svnPath"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("svn");
        if self.runner.executable != Path::new(executable) {
            self.cancel_job();
            self.runner.executable = PathBuf::from(executable);
            self.runner.version = None;
            self.auth = auth::Session::default();
            self.reset_inline_blame();
        }
        let mut patterns = GlobSetBuilder::new();
        for pattern in settings["ignoredRepositories"]
            .as_str()
            .unwrap_or("")
            .lines()
            .map(str::trim)
        {
            if let Ok(pattern) = Glob::new(pattern) {
                patterns.add(pattern);
            }
        }
        self.ignore = patterns.build().unwrap_or_else(|_| GlobSet::empty());
        self.watch_inline_blame(settings["inlineBlame"] != false);
    }

    pub fn event(&mut self, event: Value) {
        if event.get("method").is_none() {
            if !self.generation_response(&event) {
                self.job_response(&event);
            }
            return;
        }
        let p = &event["params"];
        self.auth_declined = false;
        self.auth_required = false;
        let result = match event["method"].as_str().unwrap_or("") {
            "winc/initialize" => {
                self.show_confirm =
                    p["capabilities"]["requests"]
                        .as_array()
                        .is_some_and(|requests| {
                            requests.iter().any(|method| method == "winc/showConfirm")
                        });
                self.line_baseline_limit = p["capabilities"]["limits"]["lineBaselineBytes"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(0)
                    .min(512 << 10);
                self.root = path(&p["workspace"]);
                self.folders = folders(&p["folders"]);
                self.chinese = p["locale"]
                    .as_str()
                    .is_some_and(|tag| tag.starts_with("zh"));
                self.reset_scope();
                self.settings(&p["settings"]);
                let _ = self.client.send(
                    "winc/watchFiles",
                    json!({"patterns":["**", "**/.svn", "**/.svn/wc.db*"]}),
                );
                self.refresh(true);
                Ok(())
            }
            "winc/settingsChanged" => {
                let previous = self.log_placement;
                self.settings(&p["settings"]);
                if self.log_placement != previous
                    && self
                        .history_view
                        .as_ref()
                        .is_some_and(|view| view.page != self.log_placement)
                {
                    // A settings notification may lack an interaction grant. Keep
                    // the current page until the host opens the requested one.
                    let _ = self.open_page_with_error(self.log_placement.id());
                }
                self.refresh(true);
                Ok(())
            }
            "winc/workspaceChanged" | "winc/foldersChanged" => {
                let old_scope = self.scope().to_owned();
                if event["method"] == "winc/workspaceChanged" {
                    self.root = path(p);
                } else {
                    self.folders = folders(&p["folders"]);
                }
                if old_scope != self.scope() {
                    self.close_workspace_pages();
                    self.reset_scope();
                }
                self.refresh(true);
                Ok(())
            }
            "winc/filesChanged" => {
                let paths: Vec<_> = p["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(path)
                    .map(|file| {
                        if self.owner(&file).is_some() {
                            file
                        } else {
                            svn::normalize_parent(file)
                        }
                    })
                    .collect();
                let targets_database = |file: &Path| {
                    file.ends_with(".svn/wc.db")
                        && (!file.is_file()
                            || file
                                .parent()
                                .and_then(Path::parent)
                                .is_some_and(|root| !self.repositories.contains_key(root)))
                };
                let discover = p["rescan"] == true
                    || paths.iter().any(|file| {
                        file.is_dir() || file.ends_with(".svn") || targets_database(file)
                    });
                if discover || paths.iter().any(|file| self.owner(file).is_some()) {
                    self.schedule_refresh(discover);
                }
                Ok(())
            }
            "winc/pageOpened" => {
                if let Some(page) = history::Page::from_params(p) {
                    self.history_page_opened(page, p)
                } else if let Some(page) = p["page"].as_str() {
                    self.open.insert(page.to_owned());
                    if page == "changes" {
                        self.set_changes_width(p);
                    }
                    self.render();
                    Ok(())
                } else {
                    Ok(())
                }
            }
            "winc/pageResized" => {
                if let Some(view) = self.history_view.as_mut().filter(|view| view.matches(p)) {
                    let size = history::Size::read(p);
                    if view.size != size {
                        view.size = size;
                        self.render_history();
                    }
                } else if p["page"] == "changes" && self.set_changes_width(p) {
                    self.render_changes();
                }
                Ok(())
            }
            "winc/pageClosed" => {
                if self.active_history_event(p) {
                    self.history_view = None;
                    self.pending_history = false;
                    self.history.close_page();
                }
                if let Some(page) = p["page"].as_str() {
                    self.open.remove(page);
                    if page == "output" {
                        self.output_revision = None;
                    }
                }
                Ok(())
            }
            "winc/change"
                if self.active_history_event(p)
                    && p["id"] == "log-repository"
                    && p["property"] == "value" =>
            {
                let target = self
                    .repository_at(&p["value"])
                    .map_or(history::Target::All, history::Target::Repository);
                self.load_history(target)
            }
            "winc/change"
                if self.active_history_event(p)
                    && p["id"] == "log-entries"
                    && p["property"] == "selected" =>
            {
                self.select_revision(p["value"].as_str());
                Ok(())
            }
            "winc/change"
                if self.active_history_event(p)
                    && p["id"] == "log-entries"
                    && p["property"] == "selectedItems" =>
            {
                if let Some(items) = p["value"].as_array() {
                    self.select_history_items(items.iter().filter_map(Value::as_str));
                }
                Ok(())
            }
            "winc/change" => {
                self.change(p);
                Ok(())
            }
            "winc/input" if p["id"] == "log-filter" && self.active_history_event(p) => {
                self.input_history_filter(p["value"].as_str().unwrap_or_default())
            }
            "winc/input" => {
                if p["id"] == "message" {
                    self.message = p["value"].as_str().unwrap_or_default().to_owned();
                }
                Ok(())
            }
            "winc/submit" if p["id"] == "log-filter" && self.active_history_event(p) => {
                self.submit_history_search(p["value"].as_str().unwrap_or_default())
            }
            "winc/submit" if p["id"] == "message" => {
                self.message = p["value"].as_str().unwrap_or_default().to_owned();
                self.commit()
            }
            "winc/click" | "winc/treeAction" | "winc/action" => self.action(p),
            "winc/statusClicked" if self.job.is_some() => {
                self.cancel_job();
                Ok(())
            }
            "winc/statusClicked" => self.manage(),
            "winc/decorationClicked" => self.require_idle().and_then(|()| self.blame_clicked(p)),
            "winc/mergeResolved" if self.job.is_some() => {
                self.pending_resolutions.push(p.clone());
                Ok(())
            }
            "winc/mergeResolved" => self.merge_resolved(p),
            "winc/scrolled"
                if self
                    .history_view
                    .as_ref()
                    .is_some_and(|view| view.matches(p) && !view.size.split())
                    && p["nearEnd"] == true
                    && self.history.has_more()
                    && self.job.is_none() =>
            {
                self.more_history(auth::PromptMode::Silent)
            }
            "winc/activeEditorChanged" => {
                self.active_editor_changed(p);
                Ok(())
            }
            "winc/selectionChanged" => {
                self.inline_blame.selection(p);
                Ok(())
            }
            "winc/documentOpened"
            | "winc/documentChanged"
            | "winc/documentSaved"
            | "winc/documentClosed" => {
                self.document_event(event["method"].as_str().unwrap(), p);
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            if self.auth_declined {
                self.notice(
                    self.tr("SVN authentication cancelled", "已取消 SVN 认证"),
                    false,
                );
            } else if self.auth_required {
                self.report_auth_required();
            } else {
                self.report_error(&error);
            }
        }
        self.render_output();
    }

    fn schedule_refresh(&mut self, discover: bool) {
        let discover = discover || self.refresh.is_some_and(|(_, before)| before);
        self.refresh = Some((Instant::now() + Duration::from_millis(140), discover));
    }

    pub fn tick(&mut self) {
        self.poll_job();
        self.expire_generation();
        self.poll_inline_blame();
        if self.job.is_some() {
            let cached: Vec<_> = self
                .dirty_documents
                .iter()
                .copied()
                .filter(|id| {
                    self.documents
                        .get(id)
                        .is_some_and(|doc| doc.baseline.is_some())
                })
                .collect();
            for id in cached {
                self.dirty_documents.remove(&id);
                self.mark_document(id);
            }
            return;
        }
        for params in std::mem::take(&mut self.pending_resolutions) {
            if let Err(error) = self.merge_resolved(&params) {
                self.report_error(&error);
            }
        }
        if std::mem::take(&mut self.pending_history)
            && self.history_view.is_some()
            && !self.history.initialized()
            && let Err(error) = self.load_history_silently(history::Target::All)
        {
            self.report_error(&error);
        }
        if self.job.is_some() {
            return;
        }
        if let Some((due, discover)) = self.refresh
            && Instant::now() >= due
        {
            self.refresh(discover);
        }
        if self
            .next_manual_refresh
            .is_some_and(|due| Instant::now() >= due)
        {
            self.refresh(false);
        }
        for id in std::mem::take(&mut self.dirty_documents) {
            self.mark_document(id);
        }
    }

    fn notice(&mut self, message: &str, error: bool) {
        self.client.notify(
            "winc/notify",
            json!({"message":message,"level":if error {"error"} else {"info"}}),
        );
    }

    fn report_error(&mut self, error: &str) {
        if error == protocol::NO_INTERACTION || protocol::is_no_interaction_message(error) {
            self.notice(ui::localized_text(self.chinese, "operationTimedOut"), false);
        } else {
            self.notice(&errors::display_error(error, self.chinese), true);
        }
    }

    fn report_auth_required(&mut self) {
        self.notice(
            self.tr(
                "SVN authentication required. Retry the operation to sign in.",
                "需要 SVN 认证，请重新执行操作后输入凭据。",
            ),
            false,
        );
        if self.history_view.is_some() {
            self.history.require_authentication();
            self.render_history();
        }
    }

    fn refresh(&mut self, discover: bool) {
        if self.job.is_some() {
            self.schedule_refresh(discover);
            if self.repositories.is_empty() {
                self.render_status();
            }
            return;
        }
        let discover = discover || self.refresh.is_some_and(|(_, queued)| queued);
        self.refresh = None;
        self.refresh_revision += 1;
        self.next_manual_refresh = self
            .preferences
            .manual
            .iter()
            .any(|repo| {
                !self
                    .root
                    .iter()
                    .chain(&self.folders)
                    .any(|folder| repo.starts_with(folder))
            })
            .then(|| Instant::now() + Duration::from_secs(7));
        if discover {
            let folders: Vec<_> = self
                .root
                .iter()
                .chain(&self.folders)
                .map(|path| svn::normalize(path))
                .collect();
            let roots = discovery::scan(&folders, self.repository_scan_depth);
            let wanted: BTreeSet<_> = roots
                .union(&self.preferences.manual)
                .filter(|root| {
                    !self.preferences.hidden.contains(*root)
                        && !self.ignore.is_match(root)
                        && !root
                            .file_name()
                            .is_some_and(|name| self.ignore.is_match(Path::new(name)))
                })
                .cloned()
                .collect();
            self.repositories.retain(|root, _| wanted.contains(root));
            for root in wanted {
                self.repositories.entry(root).or_default();
            }
        }
        self.client.notify(
            "winc/setPageVisible",
            json!({
                "page":"changes","visible":self.always_visible || !self.repositories.is_empty()
            }),
        );

        let mut external_paths = BTreeSet::new();
        let mut blocked = BTreeSet::new();
        let roots: Vec<_> = self.repositories.keys().cloned().collect();
        for root in &roots {
            let external = external_paths.contains(root);
            if external && !self.preferences.manual.contains(root) {
                blocked.insert(root.clone());
                continue;
            }
            let output = self.runner.run(
                Some(root),
                &args(
                    &["status", "--xml", "--ignore-externals"],
                    [svn::target(root)],
                ),
                &Auth::default(),
            );
            let parsed = output.text().and_then(xml::status);
            let repo = self.repositories.get_mut(root).unwrap();
            repo.external = external;
            match parsed {
                Ok(changes) => {
                    repo.error = None;
                    repo.branch.refresh(&mut self.runner, root);
                    repo.changes.clear();
                    for mut change in changes {
                        if !change.path.is_absolute() {
                            change.path = root.join(change.path);
                        }
                        if change.item == "external" {
                            external_paths.insert(svn::normalize(&change.path));
                        } else if change.path.starts_with(root) {
                            repo.changes.insert(change.path.clone(), change);
                        }
                    }
                }
                Err(error) => repo.error = Some(error),
            }
        }
        self.externals = external_paths;
        for root in blocked {
            self.repositories.remove(&root);
        }
        self.report_scope();
        if self.repositories.is_empty() {
            self.close_workspace_pages();
            self.history = history::History::default();
        }
        let owned: BTreeSet<_> = self
            .repositories
            .iter()
            .flat_map(|(root, repo)| {
                repo.changes
                    .values()
                    .filter(|change| {
                        (change.selectable() || change.conflict() && change.item != "missing")
                            && self.owner(&change.path) == Some(root.as_path())
                    })
                    .map(|change| change.path.clone())
            })
            .collect();
        self.selected.retain(|path| owned.contains(path));
        if self
            .pick
            .as_ref()
            .is_some_and(|root| !self.repositories.contains_key(root))
        {
            self.pick = None;
        }
        self.file_marks();
        self.render_status();
        for (id, doc) in &mut self.documents {
            doc.baseline = None;
            self.dirty_documents.insert(*id);
        }
        self.render();
    }

    fn owner<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        for dir in path.ancestors() {
            if self.repositories.contains_key(dir) {
                return Some(dir);
            }
            if self.externals.contains(dir) {
                return None;
            }
        }
        None
    }

    fn git_owned(&self, path: &Path) -> bool {
        for dir in path.ancestors() {
            if self.repositories.contains_key(dir) {
                return false;
            }
            if dir.join(".git").exists() {
                return true;
            }
        }
        false
    }

    fn run(&mut self, cwd: Option<&Path>, args: &[String]) -> Result<Output, String> {
        let client = &mut self.client;
        let mut notices = Vec::new();
        let login = self.auth.login_generation();
        let result = self.auth.run(
            &mut self.runner,
            cwd,
            args,
            (self.chinese, auth::PromptMode::Interactive),
            |method, params| client.call_with_error(method, params),
            |text| notices.push(text.to_owned()),
        );
        for message in notices {
            self.notice(&message, false);
        }
        match result {
            Ok(output) => {
                if self.auth.login_generation() != login {
                    self.inline_blame.retry_after_login();
                }
                Ok(output)
            }
            Err(auth::AuthError::Failed(error)) => Err(error),
            Err(auth::AuthError::Declined) => {
                self.auth_declined = true;
                Err(self
                    .tr("SVN authentication cancelled", "已取消 SVN 认证")
                    .into())
            }
            Err(auth::AuthError::Required) => {
                self.auth_required = true;
                Err(self
                    .tr("SVN authentication required", "需要 SVN 认证")
                    .into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_belong_to_the_nearest_repository() {
        let temp = tempfile::tempdir().unwrap();
        let outer = temp.path();
        let managed = outer.join("svn");
        let git = managed.join("git");
        let nested = git.join("nested-svn");
        std::fs::create_dir_all(git.join(".git")).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        // Git worktrees may have a .git file instead of a directory.
        std::fs::write(outer.join(".git"), "gitdir: fixture").unwrap();
        let (_, input) = std::sync::mpsc::channel();
        let mut workspace = Workspace::new(Client::new(Vec::new(), input));
        for root in [&managed, &nested] {
            workspace
                .repositories
                .insert(root.clone(), Repository::default());
        }
        assert!(workspace.git_owned(&outer.join("outside.txt")));
        assert!(!workspace.git_owned(&managed.join("own.txt")));
        assert!(workspace.git_owned(&git.join("inside.txt")));
        assert!(!workspace.git_owned(&nested.join("nested.txt")));
    }
}
