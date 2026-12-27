use super::{
    branches::WorkingCopyStamp,
    history::local_date,
    sidebar::{Row, row_id},
    ui::short_repo_names,
    *,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

const LIMIT: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Clone)]
struct Key {
    stamp: WorkingCopyStamp,
    url: String,
}

impl Key {
    fn for_repo(repo: &Repository) -> Option<Self> {
        let (info, stamp) = repo.branch.info()?;
        Some(Self {
            stamp,
            url: info.url.clone(),
        })
    }

    fn matches(&self, repo: &Repository) -> bool {
        repo.branch
            .info()
            .is_some_and(|(info, stamp)| self.url == info.url && self.stamp == stamp)
    }
}

pub(super) struct Cache {
    key: Key,
    entries: Vec<xml::LogEntry>,
}

pub(super) struct Task {
    root: PathBuf,
    key: Key,
    started: Instant,
    result: mpsc::Receiver<Vec<xml::LogEntry>>,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Task {
    fn start(root: PathBuf, key: Key, runner: &Runner, mut auth: auth::Session) -> Self {
        let (reply, result) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut runner = runner.background(Arc::clone(&cancel));
        let url = format!("{}@HEAD", key.url);
        let worker = thread::Builder::new()
            .name("winc-svn-recent".into())
            .spawn(move || {
                let limit = LIMIT.to_string();
                let spec = args(&["log", "--xml", "--limit", &limit, "-r", "HEAD:1"], [url]);
                // Automatic summaries may use authenticated session data, but never ask for it.
                let entries = auth
                    .run(
                        &mut runner,
                        None,
                        &spec,
                        (false, auth::PromptMode::Silent),
                        |_, _| Ok(Value::Null),
                        |_| {},
                    )
                    .ok()
                    .and_then(|out| xml::log(out.text().ok()?).ok())
                    .unwrap_or_default();
                let _ = reply.send(entries);
            })
            .ok();
        Self {
            root,
            key,
            started: Instant::now(),
            result,
            cancel,
            worker,
        }
    }

    pub(super) fn stop(mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn poll_recent(&mut self) {
        if let Some(task) = &self.recent_task {
            let entries = match task.result.try_recv() {
                Ok(entries) => entries,
                Err(mpsc::TryRecvError::Empty) if task.started.elapsed() < TIMEOUT => return,
                Err(_) => Vec::new(),
            };
            let task = self.recent_task.take().unwrap();
            if let Some(repo) = self.repositories.get_mut(&task.root)
                && task.key.matches(repo)
            {
                let changed = !entries.is_empty();
                repo.recent = Some(Cache {
                    key: task.key.clone(),
                    entries,
                });
                if changed && self.job.is_none() {
                    self.render_changes();
                }
            }
        }
        if self.job.is_some()
            || self.refresh.is_some()
            || !self.open.contains("changes")
            || !self.clean_sidebar()
        {
            return;
        }
        let next = self.sidebar_repositories().find_map(|(root, repo)| {
            if repo
                .recent
                .as_ref()
                .is_some_and(|cache| cache.key.matches(repo))
            {
                return None;
            }
            Some((root.clone(), Key::for_repo(repo)?))
        });
        if let Some((root, key)) = next {
            self.recent_task = Some(Task::start(root, key, &self.runner, self.auth.clone()));
        }
    }

    pub(super) fn recent_card(&self, actions: &mut BTreeMap<String, Row>) -> Option<Value> {
        let mut entries = Vec::new();
        for (root, repo) in self.sidebar_repositories() {
            if let Some((info, _)) = repo.branch.info()
                && let Some(cache) = repo.recent.as_ref().filter(|cache| cache.key.matches(repo))
            {
                entries.extend(
                    cache
                        .entries
                        .iter()
                        .map(|entry| (root, info.uuid.as_str(), entry)),
                );
            }
        }
        entries.sort_by(|left, right| {
            (&right.2.date, right.2.revision).cmp(&(&left.2.date, left.2.revision))
        });
        let names = short_repo_names(self.repositories.keys().map(PathBuf::as_path));
        let mut seen = BTreeSet::new();
        let rows: Vec<_> = entries.into_iter()
            .filter(|(_, uuid, entry)| seen.insert((*uuid, entry.revision)))
            .take(LIMIT)
            .map(|(root, _, entry)| {
                let id = row_id("recent", (root, entry.revision));
                actions.insert(id.clone(), Row::Revision(root.clone(), entry.revision));
                let summary = entry.message.lines().next().unwrap_or_default();
                let date = local_date(&entry.date, "%Y-%m-%d");
                let detail = if self.pick.is_none() && self.repositories.len() > 1 {
                    format!("{} · {date}", names[root.as_path()])
                } else {
                    format!("{} · {date}", entry.author)
                };
                json!({"id":id,"text":format!("r{} · {summary}",entry.revision),"detail":detail,"icon":"winc:git-commit",
                    "tooltip":entry.message})
            }).collect();
        (!rows.is_empty()).then(|| {
            json!({"type":"box","id":"recent-commits-card","style":"card","gap":4,"children":[
                {"type":"text","text":self.tr("Recent commits", "最近提交")},
                {"type":"tree","id":"recent-commits","items":rows}
            ]})
        })
    }
}
