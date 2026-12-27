use super::{ui::icon_button, *};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

type Reply = mpsc::Sender<Result<Value, String>>;
type Completion<W> = Box<dyn FnOnce(&mut Workspace<W>) -> Result<(), String> + Send>;

pub(super) struct Job<W> {
    label: String,
    progress: String,
    cancel: Arc<AtomicBool>,
    events: mpsc::Receiver<Event<W>>,
    worker: JoinHandle<()>,
    prompt: Option<(u64, Reply)>,
    scope: u64,
}

enum Event<W> {
    Progress(String),
    Prompt(&'static str, Value, Reply),
    Notice(String),
    Done(Runner, Completion<W>),
}

pub(super) struct Worker<W> {
    pub runner: Runner,
    events: mpsc::Sender<Event<W>>,
    cancel: Arc<AtomicBool>,
    chinese: bool,
}

impl<W> Worker<W> {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn run(&mut self, cwd: Option<&Path>, command: &[String]) -> Result<Output, String> {
        if self.cancelled() {
            return Err("SVN operation cancelled".into());
        }
        let stage = command.first().map_or("", String::as_str);
        let progress = cwd.and_then(Path::file_name).map_or_else(
            || stage.to_owned(),
            |name| format!("{stage} · {}", name.to_string_lossy()),
        );
        let _ = self.events.send(Event::Progress(progress));
        let events = &self.events;
        let cancel = &self.cancel;
        let call = |method, params| {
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
        };
        let notice = |text: &str| {
            let _ = events.send(Event::Notice(text.into()));
        };
        // Borrow the runner independently of the prompt closures.
        run_authenticated(&mut self.runner, cwd, command, self.chinese, call, notice)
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
        label: &str,
        work: impl FnOnce(&mut Worker<W>) -> T + Send + 'static,
        finish: impl FnOnce(&mut Self, T) -> Result<(), String> + Send + 'static,
    ) -> Result<(), String> {
        self.require_idle()?;
        let (events, incoming) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut runner = self.runner.background(Arc::clone(&cancel));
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
                };
                let result = work(&mut worker);
                runner = worker.runner;
                let _ = worker.events.send(Event::Done(
                    runner,
                    Box::new(move |app| finish(app, result)),
                ));
            })
            .map_err(|error| error.to_string())?;
        self.job = Some(Job {
            label: label.into(),
            progress: String::new(),
            cancel,
            events: incoming,
            worker,
            prompt: None,
            scope: self.scope_generation,
        });
        self.render();
        Ok(())
    }

    pub(super) fn cancel_job(&mut self) {
        let Some(job) = &mut self.job else { return };
        job.cancel.store(true, Ordering::Relaxed);
        if let Some((id, reply)) = job.prompt.take() {
            self.client.notify("$/cancelRequest", json!({"id":id}));
            let _ = reply.send(Err("SVN operation cancelled".into()));
        }
        self.render();
    }

    pub(super) fn job_response(&mut self, message: &Value) {
        if let Some(job) = &mut self.job
            && let Some((_, reply)) = job.prompt.take_if(|(id, _)| message["id"] == *id)
        {
            let result = message["error"]["message"]
                .as_str()
                .map_or_else(|| Ok(message["result"].clone()), |error| Err(error.into()));
            let _ = reply.send(result);
        }
    }

    pub(super) fn poll_job(&mut self) {
        let mut changed = false;
        while let Some(job) = &mut self.job {
            match job.events.try_recv() {
                Ok(Event::Progress(progress)) => {
                    if job.progress != progress {
                        job.progress = progress;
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
                                let _ = reply.send(Err(error.to_string()));
                            }
                        }
                    }
                }
                Ok(Event::Notice(text)) => self.notice(&text, false),
                Ok(Event::Done(runner, finish)) => {
                    let job = self.job.take().unwrap();
                    let _ = job.worker.join();
                    let cancelled = job.cancel.load(Ordering::Relaxed);
                    if self.runner.executable == runner.executable && !cancelled {
                        self.runner.version = runner.version;
                    }
                    for record in runner.records {
                        self.runner.record(record);
                    }
                    let revision = self.refresh_revision;
                    if job.scope == self.scope_generation {
                        if let Err(error) = finish(self) {
                            self.notice(&error, true);
                        }
                        if cancelled {
                            self.notice(
                                self.tr("SVN operation cancelled", "SVN 操作已取消"),
                                false,
                            );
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
            self.render();
        }
    }

    pub(super) fn task_bar(&self) -> Option<Value> {
        let job = self.job.as_ref()?;
        let cancelled = job.cancel.load(Ordering::Relaxed);
        let state = if cancelled {
            self.tr("Cancelling…", "正在取消…").to_owned()
        } else if job.progress.is_empty() {
            format!("{}…", job.label)
        } else {
            format!("{} · {}", job.label, job.progress)
        };
        Some(
            json!({"type":"box","id":"svn-task","direction":"row","gap":4,"children":[
                icon_button("cancel-task",self.tr("Cancel","取消"),"winc:stop",cancelled),
                {"type":"text","muted":true,"text":state}
            ]}),
        )
    }

    pub fn shutdown(&mut self) {
        self.cancel_job();
        if let Some(job) = self.job.take() {
            let _ = job.worker.join();
        }
    }
}
