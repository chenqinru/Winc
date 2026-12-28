use super::{history::blame_positions, *};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

const CACHE_FILES: usize = 8;
const MAX_TEXT: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Caret {
    document: u64,
    revision: u64,
    line: usize,
}

struct Blame {
    info: xml::Info,
    base: String,
    lines: Vec<xml::Blame>,
}

struct Task {
    path: PathBuf,
    result: mpsc::Receiver<Option<Arc<Blame>>>,
    cancel: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

type Positions = BTreeMap<usize, usize>;

#[derive(Default)]
pub(super) struct Inline {
    enabled: bool,
    caret: Option<Caret>,
    shown: Option<Caret>,
    stale_note: bool,
    requested: Option<(u64, u64)>,
    task: Option<Task>,
    cancelled: Vec<thread::JoinHandle<()>>,
    data: Option<Arc<Blame>>,
    cache: VecDeque<(PathBuf, Arc<Blame>)>,
    mapping: Option<(u64, mpsc::Receiver<Positions>)>,
    positions: Option<(u64, Positions)>,
}

impl Inline {
    pub(super) fn selection(&mut self, params: &Value) {
        self.caret = self
            .enabled
            .then(|| {
                let selection = params["selections"].as_array()?.first()?;
                let end = if selection["reversed"] == true {
                    "start"
                } else {
                    "end"
                };
                Some(Caret {
                    document: params["document"].as_u64()?,
                    revision: params["revision"].as_u64()?,
                    line: usize::try_from(selection[end]["line"].as_u64()?).ok()?,
                })
            })
            .flatten();
    }

    pub(super) fn retry(&mut self) {
        self.requested = None;
        self.cancel_task();
        self.set_data(None);
    }

    pub(super) fn retry_after_login(&mut self) {
        if self.caret.is_some() && self.data.is_none() {
            self.retry();
        }
    }

    fn cancel_task(&mut self) {
        if let Some(mut task) = self.task.take() {
            task.cancel.store(true, Ordering::Relaxed);
            if let Some(thread) = task.thread.take() {
                self.cancelled.push(thread);
            }
        }
    }

    pub(super) fn stop(&mut self) {
        self.cancel_task();
        for thread in self.cancelled.drain(..) {
            let _ = thread.join();
        }
    }

    fn set_data(&mut self, data: Option<Arc<Blame>>) {
        if matches!((&self.data, &data), (Some(old), Some(new)) if Arc::ptr_eq(old, new)) {
            return;
        }
        self.data = data;
        self.mapping = None;
        self.positions = None;
    }

    fn poll(&mut self) -> bool {
        let Some(task) = &self.task else {
            return false;
        };
        let data = match task.result.try_recv() {
            Ok(data) => data,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let task = self.task.take().unwrap();
        if let Some(data) = &data {
            self.cache
                .retain(|(path, cached)| *path != task.path || cached.info != data.info);
            self.cache.push_front((task.path.clone(), data.clone()));
            self.cache.truncate(CACHE_FILES);
        }
        let changed =
            !matches!((&self.data, &data), (Some(old), Some(new)) if Arc::ptr_eq(old, new));
        self.set_data(data);
        changed
    }

    fn base_line(&mut self, doc: &OpenDocument, line: usize) -> Option<Option<usize>> {
        let data = self.data.as_ref()?;
        if doc.text == data.base {
            // The editor also exposes the empty line after a final newline.
            return Some((line <= data.base.lines().count()).then_some(line));
        }
        if let Some((revision, rx)) = &self.mapping {
            match rx.try_recv() {
                Ok(positions) => self.positions = Some((*revision, positions)),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
            self.mapping = None;
        }
        if let Some((revision, positions)) = &self.positions
            && *revision == doc.revision
        {
            return Some(positions.get(&line).copied());
        }
        let (tx, rx) = mpsc::channel();
        let (data, current) = (data.clone(), doc.text.clone());
        thread::Builder::new()
            .name("winc-svn-blame-lines".into())
            .spawn(move || {
                let positions = blame_positions(&data.base, &current)
                    .into_iter()
                    .map(|(base, current)| (current, base))
                    .collect();
                let _ = tx.send(positions);
            })
            .ok()?;
        self.mapping = Some((doc.revision, rx));
        None
    }
}

fn read_blame(
    runner: &mut Runner,
    auth: &mut auth::Session,
    path: &Path,
    root: &Path,
    cached: Vec<Arc<Blame>>,
) -> Option<Arc<Blame>> {
    let target = svn::target(path);
    let info = |runner: &mut Runner| {
        let out = runner.run(
            Some(root),
            &args(&["info", "--xml"], [target.clone()]),
            &Auth::default(),
        );
        xml::info(out.text().ok()?).ok()
    };
    let before = info(runner).filter(|info| info.file && info.revision > 0)?;
    if let Some(cached) = cached.into_iter().find(|cached| cached.info == before) {
        return Some(cached);
    }
    let base = runner.run_prefix(
        root,
        &args(&["cat", "-r", "BASE"], [target.clone()]),
        (MAX_TEXT + 1) as u64,
    );
    let base = base.text().ok()?.to_owned();
    if base.len() > MAX_TEXT || base.contains('\0') {
        return None;
    }
    let blame = auth
        .run(
            runner,
            Some(root),
            &args(&["blame", "--xml", "-r", "1:BASE"], [target.clone()]),
            (false, auth::PromptMode::Silent),
            |_, _| unreachable!("silent SVN blame requested interaction"),
            |_| {},
        )
        .ok()?;
    let mut lines = xml::blame(blame.text().ok()?).ok()?;
    lines.sort_unstable_by_key(|line| line.line);
    (info(runner)? == before).then(|| {
        Arc::new(Blame {
            info: before,
            base,
            lines,
        })
    })
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn watch_inline_blame(&mut self, enabled: bool) {
        if self.inline_blame.enabled != enabled {
            self.inline_blame.enabled = enabled;
            self.client
                .notify("winc/watchSelection", json!({"enabled":enabled}));
            if !enabled {
                self.inline_blame.caret = None;
                self.reset_inline_blame();
            }
        }
    }

    pub(super) fn reset_inline_blame(&mut self) {
        self.clear_inline_blame();
        self.inline_blame.retry();
        self.inline_blame.cache.clear();
    }

    fn clear_inline_blame(&mut self) {
        self.inline_blame.stale_note = false;
        if let Some(shown) = self.inline_blame.shown.take()
            && !self.blamed.contains(&shown.document)
            && let Some(doc) = self.documents.get(&shown.document)
        {
            self.client.notify(
                "winc/setDecorations",
                json!({
                    "document":shown.document,"revision":doc.revision,"items":[]
                }),
            );
        }
    }

    pub(super) fn poll_inline_blame(&mut self) {
        self.inline_blame
            .cancelled
            .retain(|thread| !thread.is_finished());
        let Some(caret) = self.inline_blame.caret.and_then(|caret| {
            let doc = self.documents.get(&caret.document)?;
            (doc.text.len() <= MAX_TEXT && !self.blamed.contains(&caret.document)).then_some(caret)
        }) else {
            self.clear_inline_blame();
            self.inline_blame.retry();
            return;
        };
        let requested = (caret.document, self.refresh_revision);
        if self.inline_blame.requested != Some(requested) {
            if self
                .inline_blame
                .requested
                .is_none_or(|(old, _)| old != caret.document)
            {
                self.clear_inline_blame();
                self.inline_blame.set_data(None);
            }
            self.inline_blame.requested = Some(requested);
            self.inline_blame.cancel_task();
            let path = svn::normalize(&self.documents[&caret.document].path);
            let root = self.owner(&path).filter(|&root| {
                !self.git_owned(&path)
                    && !self.repositories[root].changes.get(&path).is_some_and(|c| {
                        matches!(
                            c.item.as_str(),
                            "unversioned" | "ignored" | "missing" | "deleted"
                        ) || (c.item == "added" && !c.copied)
                    })
            });
            let Some(root) = root.map(Path::to_path_buf) else {
                self.clear_inline_blame();
                self.inline_blame.set_data(None);
                return;
            };
            let cached = self
                .inline_blame
                .cache
                .iter()
                .filter(|(file, _)| file == &path)
                .map(|(_, data)| data.clone())
                .collect();
            let (tx, result) = mpsc::channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let mut runner = self.runner.background(cancel.clone());
            runner.set_deadline(Instant::now() + Duration::from_secs(15));
            let mut auth = self.auth.clone();
            let target = path.clone();
            let worker = thread::Builder::new()
                .name("winc-svn-inline-blame".into())
                .spawn(move || {
                    let data = read_blame(&mut runner, &mut auth, &target, &root, cached);
                    let _ = tx.send(data);
                });
            self.inline_blame.task = worker.ok().map(|thread| Task {
                path,
                result,
                cancel,
                thread: Some(thread),
            });
        }
        if self.inline_blame.poll() {
            if self.inline_blame.data.is_some() {
                self.inline_blame.stale_note = true;
            } else {
                self.clear_inline_blame();
            }
        }
        let doc = &self.documents[&caret.document];
        // The host can map the last decoration while it delivers the caret or we map the new text.
        if doc.revision != caret.revision {
            return;
        }
        if self.inline_blame.shown == Some(caret) && !self.inline_blame.stale_note {
            return;
        }
        let Some(base) = self.inline_blame.base_line(doc, caret.line) else {
            return;
        };
        let data = self.inline_blame.data.as_ref().unwrap();
        let item = if let Some(line) = base {
            data.lines
                .binary_search_by_key(&line, |entry| entry.line)
                .ok()
                .map(|index| self.blame_note(caret.line, &data.lines[index]))
        } else if caret.line <= doc.text.lines().count() {
            let text = ui::localized_text(self.chinese, "uncommittedLine");
            Some(json!({"line":caret.line,"text":text,"tooltip":text,"color":"muted"}))
        } else {
            None
        };
        if let Some(shown) = self.inline_blame.shown
            && shown.document != caret.document
        {
            self.clear_inline_blame();
        }
        self.inline_blame.shown = Some(caret);
        self.inline_blame.stale_note = false;
        self.client.notify("winc/setDecorations", json!({
            "document":caret.document,"revision":caret.revision,"items":item.into_iter().collect::<Vec<_>>()
        }));
    }

    pub(super) fn blame_note(&self, line: usize, blame: &xml::Blame) -> Value {
        let xml::Blame {
            revision,
            author,
            date,
            ..
        } = blame;
        let day = date.split('T').next().unwrap_or_default();
        json!({"line":line,"id":format!("svn-r{revision}"),"text":format!("{author} · r{revision} · {day}"),
            "tooltip":format!("{author} · r{revision}\n{date}"),"color":"muted",
            "menu":[{"id":"log","title":self.tr("Show SVN revision","查看 SVN 修订")}]})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_selection_uses_the_primary_caret_and_clears_when_disabled() {
        let mut state = Inline {
            enabled: true,
            ..Inline::default()
        };
        let event = json!({
            "document":8,"revision":5,"selections":[
                {"start":{"line":3},"end":{"line":5},"reversed":true},
                {"start":{"line":7},"end":{"line":7}}
            ]
        });
        state.selection(&event);
        let caret = state.caret.unwrap();
        assert_eq!((caret.document, caret.revision, caret.line), (8, 5, 3));
        state.selection(&json!({"document":null}));
        assert!(state.caret.is_none());
        state.enabled = false;
        state.selection(&event);
        assert!(state.caret.is_none());
    }
}
