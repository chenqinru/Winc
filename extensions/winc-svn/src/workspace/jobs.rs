use super::{ui::icon_button, *};
use crate::protocol::CallError;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

type Reply = mpsc::Sender<Result<Value, CallError>>;
type Completion<W> = Box<dyn FnOnce(&mut Workspace<W>) -> Result<(), String> + Send>;

struct Finished<W> {
    runner: Runner,
    auth: auth::Session,
    auth_declined: bool,
    auth_required: bool,
    finish: Completion<W>,
}

pub(super) struct Job<W> {
    activity: String,
    history_load: Option<history::LoadKind>,
    repository: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    events: mpsc::Receiver<Event<W>>,
    worker: JoinHandle<()>,
    prompt: Option<(u64, Reply)>,
    scope: u64,
}

enum Event<W> {
    Progress(PathBuf),
    Prompt(&'static str, Value, Reply),
    Notice(String),
    Done(Box<Finished<W>>),
}

pub(super) struct Worker<W> {
    pub runner: Runner,
    events: mpsc::Sender<Event<W>>,
    cancel: Arc<AtomicBool>,
    chinese: bool,
    auth: auth::Session,
    auth_declined: bool,
    auth_required: bool,
    auth_prompts: auth::PromptMode,
}

fn prompt<W>(
    events: &mpsc::Sender<Event<W>>,
    cancel: &AtomicBool,
    method: &'static str,
    params: Value,
) -> Result<Value, CallError> {
    let (reply, response) = mpsc::channel();
    events
        .send(Event::Prompt(method, params, reply))
        .map_err(|err| err.to_string())?;
    loop {
        match response.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) if !cancel.load(Ordering::Relaxed) => {}
            _ => return Err("SVN operation cancelled".into()),
        }
    }
}

impl<W> Worker<W> {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || self.auth_declined
    }

    pub fn prompt(&self, method: &'static str, params: Value) -> Result<Value, String> {
        prompt(&self.events, &self.cancel, method, params).map_err(CallError::into_error_string)
    }

    pub fn set_auth_prompts(&mut self, mode: auth::PromptMode) {
        self.auth_prompts = mode;
    }

    pub fn take_auth_required(&mut self) -> bool {
        std::mem::take(&mut self.auth_required)
    }

    pub fn run(&mut self, cwd: Option<&Path>, command: &[String]) -> Result<Output, String> {
        if self.cancelled() {
            return Err("SVN operation cancelled".into());
        }
        if let Some(repository) = cwd {
            let _ = self.events.send(Event::Progress(repository.to_path_buf()));
        }
        let events = &self.events;
        let cancel = &self.cancel;
        let call = |method, params| prompt(events, cancel, method, params);
        let notice = |text: &str| {
            let _ = events.send(Event::Notice(text.into()));
        };
        // Borrow the runner independently of the prompt closures.
        match self.auth.run(
            &mut self.runner,
            cwd,
            command,
            (self.chinese, self.auth_prompts),
            call,
            notice,
        ) {
            Ok(output) => Ok(output),
            Err(auth::AuthError::Failed(error)) => Err(error),
            Err(auth::AuthError::Declined) => {
                self.auth_declined = true;
                Err("SVN authentication cancelled".into())
            }
            Err(auth::AuthError::Required) => {
                // A denied prompt must not be retried on every repository in the batch.
                self.auth_prompts = auth::PromptMode::Silent;
                self.auth_required = true;
                Err(if self.chinese {
                    "需要 SVN 认证"
                } else {
                    "SVN authentication required"
                }
                .into())
            }
        }
    }

    pub fn run_pair_readonly(
        &mut self,
        cwd: &Path,
        left: Vec<String>,
        right: Vec<String>,
    ) -> [Result<Output, String>; 2] {
        self.run_batch_readonly(&[(cwd, left), (cwd, right)])
            .try_into()
            .expect("one SVN result per command")
    }

    pub fn run_batch_readonly(
        &mut self,
        tasks: &[(&Path, Vec<String>)],
    ) -> Vec<Result<Output, String>> {
        let cwd = match tasks {
            [] => return Vec::new(),
            [(cwd, command)] => return vec![self.run(Some(cwd), command)],
            [(cwd, _), ..] => *cwd,
        };
        let cancelled = || {
            tasks
                .iter()
                .map(|_| Err("SVN operation cancelled".into()))
                .collect()
        };
        if self.cancelled() {
            return cancelled();
        }
        let _ = self.events.send(Event::Progress(cwd.to_path_buf()));
        let run = |cwd: &Path, command: &[String]| {
            let mut runner = self.runner.background(Arc::clone(&self.cancel));
            let result = self.auth.clone().run(
                &mut runner,
                Some(cwd),
                command,
                (self.chinese, auth::PromptMode::Silent),
                |_, _| {
                    Err(CallError {
                        code: Some(-32004),
                        message: protocol::NO_INTERACTION.into(),
                    })
                },
                |_| {},
            );
            (result, runner.records)
        };
        let batch = thread::scope(|scope| {
            let jobs: Vec<_> = tasks
                .iter()
                .map(|(cwd, command)| scope.spawn(|| run(cwd, command)))
                .collect();
            jobs.into_iter()
                .map(|job| job.join().unwrap())
                .collect::<Vec<_>>()
        });
        if self.cancelled() {
            return cancelled();
        }
        if batch
            .iter()
            .any(|(result, _)| matches!(result, Err(auth::AuthError::Required)))
        {
            // Retry in order so later commands can reuse newly entered credentials or trust.
            return tasks
                .iter()
                .map(|(cwd, command)| self.run(Some(cwd), command))
                .collect();
        }
        batch
            .into_iter()
            .map(|(result, records)| {
                for record in records {
                    self.runner.record(record);
                }
                result.map_err(|error| match error {
                    auth::AuthError::Failed(error) => error,
                    auth::AuthError::Declined => "SVN authentication cancelled".into(),
                    auth::AuthError::Required => unreachable!("interactive retry handled above"),
                })
            })
            .collect()
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn require_idle(&self) -> Result<(), String> {
        if self.job.is_some() {
            Err(self
                .tr(
                    "An SVN operation is already running",
                    "已有 SVN 操作正在运行",
                )
                .into())
        } else {
            Ok(())
        }
    }

    pub(super) fn start_job<T: Send + 'static>(
        &mut self,
        activity: &str,
        work: impl FnOnce(&mut Worker<W>) -> T + Send + 'static,
        finish: impl FnOnce(&mut Self, T) -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        self.start_job_with_history_load(activity, None, work, finish)
    }

    pub(super) fn start_job_with_history_load<T: Send + 'static>(
        &mut self,
        activity: &str,
        history_load: Option<history::LoadKind>,
        work: impl FnOnce(&mut Worker<W>) -> T + Send + 'static,
        finish: impl FnOnce(&mut Self, T) -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        self.require_idle()?;
        let (events, incoming) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let runner = self.runner.background(Arc::clone(&cancel));
        let auth = self.auth.clone();
        let job_cancel = Arc::clone(&cancel);
        let chinese = self.chinese;
        let worker = thread::Builder::new()
            .name("winc-svn-task".into())
            .spawn(move || {
                let mut worker = Worker {
                    runner,
                    events,
                    cancel: job_cancel,
                    chinese,
                    auth,
                    auth_declined: false,
                    auth_required: false,
                    auth_prompts: auth::PromptMode::Interactive,
                };
                let result = work(&mut worker);
                let _ = worker.events.send(Event::Done(Box::new(Finished {
                    runner: worker.runner,
                    auth: worker.auth,
                    auth_declined: worker.auth_declined,
                    auth_required: worker.auth_required,
                    finish: Box::new(move |app| finish(app, result)),
                })));
            })
            .map_err(|error| error.to_string())?;
        self.job = Some(Job {
            activity: activity.into(),
            history_load,
            repository: None,
            cancel,
            events: incoming,
            worker,
            prompt: None,
            scope: self.scope_generation,
        });
        self.render_status();
        self.render();
        Ok(())
    }

    pub(super) fn cancel_job(&mut self) {
        if matches!(self.generation, Some(generate::Generation::Collecting)) {
            self.generation = None;
        }
        let pending_history = std::mem::take(&mut self.pending_history);
        let Some(job) = self
            .job
            .as_mut()
            .filter(|job| !job.cancel.swap(true, Ordering::Relaxed))
        else {
            if pending_history {
                self.render_history();
            }
            return;
        };
        self.history.clear_revision_diff();
        if let Some((id, reply)) = job.prompt.take() {
            self.client.notify("$/cancelRequest", json!({"id":id}));
            let _ = reply.send(Err("SVN operation cancelled".into()));
        }
        self.render_status();
        self.render();
    }

    pub(super) fn job_response(&mut self, message: &Value) {
        if let Some(job) = &mut self.job
            && let Some((_, reply)) = job.prompt.take_if(|(id, _)| message["id"] == *id)
        {
            let _ = reply.send(crate::protocol::reply(message));
        }
    }

    pub(super) fn poll_job(&mut self) {
        let mut changed = false;
        while let Some(job) = &mut self.job {
            match job.events.try_recv() {
                Ok(Event::Progress(repository)) => {
                    if job.repository.as_ref() != Some(&repository) {
                        job.repository = Some(repository);
                        changed = true;
                    }
                }
                Ok(Event::Prompt(method, params, reply)) => {
                    if job.cancel.load(Ordering::Relaxed) {
                        let _ = reply.send(Err("SVN operation cancelled".into()));
                    } else {
                        match self.client.send(method, params) {
                            Ok(id) => job.prompt = Some((id, reply)),
                            Err(error) => {
                                let _ = reply.send(Err(error.to_string().into()));
                            }
                        }
                    }
                }
                Ok(Event::Notice(text)) => self.notice(&text, false),
                Ok(Event::Done(done)) => {
                    let Finished {
                        runner,
                        auth,
                        auth_declined,
                        auth_required,
                        finish,
                    } = *done;
                    let job = self.job.take().unwrap();
                    let _ = job.worker.join();
                    self.render_status();
                    let cancelled = job.cancel.load(Ordering::Relaxed);
                    if self.runner.executable == runner.executable && !cancelled {
                        self.runner.version = runner.version;
                    }
                    let revision = self.refresh_revision;
                    if job.scope == self.scope_generation {
                        for record in runner.records {
                            self.runner.record(record);
                        }
                        if self.runner.executable == runner.executable {
                            let logged_in = auth.login_generation() != self.auth.login_generation();
                            self.auth = auth;
                            if logged_in {
                                self.inline_blame.retry_after_login();
                            }
                        }
                        if let Err(error) = finish(self)
                            && !auth_declined
                            && !auth_required
                        {
                            self.report_error(&error);
                        }
                        if auth_declined {
                            self.notice(
                                self.tr("SVN authentication cancelled", "已取消 SVN 认证"),
                                false,
                            );
                        } else if cancelled {
                            self.notice(
                                self.tr("SVN operation cancelled", "SVN 操作已取消"),
                                false,
                            );
                        } else if auth_required {
                            self.report_auth_required();
                        }
                    }
                    if let Some((_, discover)) = self.refresh {
                        self.refresh(discover);
                    } else if self.refresh_revision == revision {
                        self.render();
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let job = self.job.take().unwrap();
                    let _ = job.worker.join();
                    self.history.clear_revision_diff();
                    self.notice(
                        self.tr("SVN worker stopped unexpectedly", "SVN 后台任务意外停止"),
                        true,
                    );
                    self.schedule_refresh(true);
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            self.render_status();
            self.render();
        }
    }

    pub(super) fn history_load(&self) -> Option<history::LoadKind> {
        self.job
            .as_ref()
            .filter(|job| job.scope == self.scope_generation && !job.cancel.load(Ordering::Relaxed))
            .and_then(|job| job.history_load)
    }

    pub(super) fn job_progress(&self) -> Option<(String, bool)> {
        let job = self.job.as_ref()?;
        let cancelled = job.cancel.load(Ordering::Relaxed);
        let activity = if cancelled {
            self.tr("Cancelling", "正在取消")
        } else {
            &job.activity
        };
        let text = if let Some(path) = &job.repository {
            let names = ui::short_repo_names(self.repositories.keys().map(PathBuf::as_path));
            let name = names
                .get(path.as_path())
                .cloned()
                .unwrap_or_else(|| ui::name(path));
            format!("{activity} ({name})")
        } else {
            activity.to_owned()
        };
        Some((text, cancelled))
    }

    pub(super) fn refresh_or_cancel(&self, id: &str, label: &str) -> Value {
        let Some((activity, cancelled)) = self.job_progress() else {
            return icon_button(id, label, "winc:refresh", false);
        };
        let tooltip = if cancelled {
            format!("{activity}…")
        } else {
            format!("{}{activity}", self.tr("Cancel: ", "取消："))
        };
        let mut button = icon_button(
            "cancel-job",
            self.tr("Cancel SVN task", "取消 SVN 任务"),
            "winc:stop",
            cancelled,
        );
        button["tooltip"] = tooltip.into();
        button
    }

    pub fn shutdown(&mut self) {
        self.inline_blame.stop();
        self.cancel_generation();
        self.cancel_job();
        if let Some(job) = self.job.take() {
            let _ = job.worker.join();
        }
    }
}
