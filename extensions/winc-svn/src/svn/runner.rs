use std::{
    collections::VecDeque,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_CAPTURE: u64 = 8 << 20;
static EXITING: AtomicBool = AtomicBool::new(false);

pub fn cancel() {
    EXITING.store(true, Ordering::Relaxed);
}

#[derive(Default)]
pub struct Auth {
    pub username: Option<String>,
    pub password: Option<String>,
    pub trust: Vec<&'static str>,
    pub no_cache: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Authentication,
    Certificate(Vec<&'static str>),
    Upgrade,
    Other,
}

pub fn classify(stderr: &str) -> Failure {
    let message = stderr.to_ascii_lowercase();
    if message.contains("e155036") {
        return Failure::Upgrade;
    }
    if message.contains("e230001") || message.contains("e175013") && message.contains("certificate")
    {
        let mut failures = Vec::new();
        for (needle, flag) in [
            ("not issued by a trusted authority", "unknown-ca"),
            ("issuer is not trusted", "unknown-ca"),
            ("self-signed", "unknown-ca"),
            ("expired", "expired"),
            ("not yet valid", "not-yet-valid"),
            ("does not match", "cn-mismatch"),
            ("hostname mismatch", "cn-mismatch"),
            ("other error", "other"),
        ] {
            if message.contains(needle) && !failures.contains(&flag) {
                failures.push(flag);
            }
        }
        if failures.is_empty() {
            // ra_serf may emit only a generic certificate validation message.
            failures.push("unknown-ca");
        }
        return Failure::Certificate(failures);
    }
    if ["e170001", "e215004"]
        .iter()
        .any(|code| message.contains(code))
    {
        return Failure::Authentication;
    }
    Failure::Other
}

#[derive(Debug)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub success: bool,
}

impl Output {
    pub fn text(&self) -> Result<&str, String> {
        if !self.success {
            return Err(self.stderr.clone());
        }
        std::str::from_utf8(&self.stdout).map_err(|_| "SVN output is not UTF-8 text".into())
    }
}

pub struct Runner {
    pub executable: PathBuf,
    pub version: Option<Result<String, String>>,
    pub records: VecDeque<String>,
    pub output_revision: u64,
    cancelled: Arc<AtomicBool>,
}

impl Default for Runner {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("svn"),
            version: None,
            records: VecDeque::new(),
            output_revision: 0,
            cancelled: Arc::default(),
        }
    }
}

impl Runner {
    pub fn background(&self, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            executable: self.executable.clone(),
            version: self.version.clone(),
            cancelled,
            ..Self::default()
        }
    }

    pub fn version(&mut self) -> Result<String, String> {
        if let Some(version) = &self.version {
            return version.clone();
        }
        let result = self.execute(
            None,
            &["--version".into(), "--quiet".into()],
            &Auth::default(),
        );
        let version = result.text().and_then(|text| {
            let version = text.trim();
            let mut parts = version.split('.');
            let major = parts.next().and_then(|part| part.parse::<u32>().ok());
            let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
            if matches!((major, minor), (Some(1), Some(10..)) | (Some(2..), _)) {
                Ok(version.to_owned())
            } else {
                Err(format!("Subversion 1.10+ is required (found {version})"))
            }
        });
        self.version = Some(version.clone());
        version
    }

    pub fn record(&mut self, entry: String) {
        self.output_revision += 1;
        self.records.push_back(entry);
        if self.records.len() > 200 {
            self.records.pop_front();
        }
    }

    pub fn clear_output(&mut self) {
        self.records.clear();
        self.output_revision += 1;
    }

    pub fn run(&mut self, cwd: Option<&Path>, args: &[String], auth: &Auth) -> Output {
        if stopped(&self.cancelled) {
            return Output {
                stdout: Vec::new(),
                stderr: "SVN operation cancelled".into(),
                success: false,
            };
        }
        match self.version() {
            Ok(_) => self.execute(cwd, args, auth),
            Err(stderr) => Output {
                stdout: Vec::new(),
                stderr,
                success: false,
            },
        }
    }

    /// Non-interactive SVN trust flags are temporary even when auth caching is enabled.
    /// Only this read-only probe answers Subversion's native permanent-trust prompt.
    pub fn remember_certificate(&mut self, cwd: Option<&Path>, error: &str) -> bool {
        if stopped(&self.cancelled) {
            return false;
        }
        let url = error
            .split(|ch: char| ch.is_whitespace() || "\"'<>".contains(ch))
            .find(|part| part.starts_with("https://") && !part.contains("***@"));
        let Some((program, url)) = resolve_executable(&self.executable).zip(url) else {
            return false;
        };
        let mut command = Command::new(program);
        command.args([
            "info",
            "--force-interactive",
            "--xml",
            "--",
            &super::peg(url),
        ]);
        configure(&mut command, cwd);
        let result = accept_certificate(command, &self.cancelled);
        let accepted = result.as_ref().is_ok_and(|(accepted, _)| *accepted);
        self.record(format!(
            "$ svn info {url} · TLS trust cache\n{}",
            match result {
                Ok((true, status)) => format!("exit {}", status.code().unwrap_or(-1)),
                Ok((false, _)) => "No permanent-trust prompt".into(),
                Err(error) => error.to_string(),
            }
        ));
        accepted
    }

    fn execute(&mut self, cwd: Option<&Path>, args: &[String], auth: &Auth) -> Output {
        let started = Instant::now();
        let program = resolve_executable(&self.executable);
        let mut command = Command::new(program.as_deref().unwrap_or(&self.executable));
        let (options, targets) = args
            .iter()
            .position(|arg| arg == "--")
            .map_or((args, &[][..]), |at| args.split_at(at));
        command.args(options).arg("--non-interactive");
        if let Some(username) = &auth.username {
            command.arg("--username").arg(username);
        }
        if auth.password.is_some() {
            command.arg("--password-from-stdin");
        }
        if !auth.trust.is_empty() {
            command.arg(format!(
                "--trust-server-cert-failures={}",
                auth.trust.join(",")
            ));
        }
        if auth.no_cache {
            command.arg("--no-auth-cache");
        }
        command.args(targets);
        configure(&mut command, cwd);
        let result = if program.is_some() {
            capture(command, auth.password.as_deref(), &self.cancelled)
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "SVN executable not found. Install Subversion 1.10+ or set the SVN executable path.",
            ))
        };
        let mask = |text: &str| redact(text, auth.password.as_deref());
        let (status, stdout, stderr) = match result {
            Ok((status, stdout, stderr)) => (
                Some(status),
                stdout,
                mask(&String::from_utf8_lossy(&stderr)),
            ),
            Err(error) => (None, Vec::new(), mask(&error.to_string())),
        };
        let code = status.and_then(|status| status.code());
        let success = status.is_some_and(|status| status.success());
        let summary = match args.first().map(String::as_str) {
            // Content and history may contain secrets committed by the user. Keep only metadata.
            Some("cat" | "log" | "blame" | "propget" | "status" | "info" | "diff" | "ls") => {
                format!("{} bytes", stdout.len())
            }
            Some("merge") if args.iter().any(|arg| arg == "--dry-run") => {
                mask(&String::from_utf8_lossy(&stdout))
            }
            _ => mask(&String::from_utf8_lossy(&stdout))
                .chars()
                .take(4000)
                .collect(),
        };
        let safe_args = args
            .iter()
            .scan(false, |secret, arg| {
                let masked = if *secret { "***".into() } else { mask(arg) };
                *secret = matches!(arg.as_str(), "--message" | "-m" | "--password");
                Some(masked)
            })
            .collect::<Vec<_>>()
            .join(" ");
        let error: String = stderr.chars().take(4000).collect();
        self.record(format!(
            "$ svn {safe_args}\n{} ms · exit {}\n{summary}\n{error}",
            started.elapsed().as_millis(),
            code.map_or_else(|| "—".into(), |n| n.to_string())
        ));
        Output {
            stdout,
            stderr,
            success,
        }
    }
}

fn configure(command: &mut Command, cwd: Option<&Path>) {
    // Keep error-code and certificate diagnostics stable while keeping the inherited UTF-8
    // character type locale for filesystem arguments.
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var_os(key).filter(|value| !value.is_empty()));
    if cfg!(target_os = "linux")
        && locale.as_ref().is_none_or(|value| {
            !value
                .to_string_lossy()
                .to_ascii_lowercase()
                .replace('-', "")
                .contains("utf8")
        })
    {
        command.env("LC_CTYPE", "C.UTF-8");
    } else if let Some(locale) = locale {
        command.env("LC_CTYPE", locale);
    }
    command
        .env_remove("LC_ALL")
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
}

fn resolve_executable(program: &Path) -> Option<PathBuf> {
    if program.is_absolute() {
        return program.is_file().then(|| program.to_path_buf());
    }
    if program != Path::new("svn") {
        return None;
    }
    let binary = if cfg!(windows) { "svn.exe" } else { "svn" };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let defaults: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/opt/local/bin",
            "/usr/bin",
        ]
    } else {
        &[]
    };
    std::env::split_paths(&path)
        .chain(defaults.iter().map(PathBuf::from))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(binary))
        .find(|path| path.is_file())
}

/// Remove URL userinfo and the entered password from every diagnostic surface.
fn redact(text: &str, password: Option<&str>) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (prefix, tail) = rest.split_at(at + 3);
        result.push_str(prefix);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        if let Some((_, host)) = authority.rsplit_once('@') {
            result.push_str("***@");
            result.push_str(host);
        } else {
            result.push_str(authority);
        }
        rest = &tail[end..];
    }
    result.push_str(rest);
    if let Some(password) = password.filter(|pass| !pass.is_empty()) {
        result = result.replace(password, "***");
    }
    result
}

fn stopped(cancelled: &AtomicBool) -> bool {
    EXITING.load(Ordering::Relaxed) || cancelled.load(Ordering::Relaxed)
}

fn stop_child(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        // Let SVN clear its working-copy locks before forcing termination.
        let pid = child.id() as libc::pid_t;
        // SAFETY: this signal targets the process group we created for this child.
        unsafe { libc::kill(-pid, libc::SIGINT) };
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if !matches!(child.try_wait(), Ok(None)) {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: the group is dedicated to this invocation, including helper processes.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn capture(
    mut command: Command,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> std::io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = command
        .stdin(if password.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    thread::scope(|scope| {
        let stdout = scope.spawn(|| read_pipe(stdout));
        let stderr = scope.spawn(|| read_pipe(stderr));
        if let Some((mut stdin, password)) = child.stdin.take().zip(password) {
            let _ = writeln!(stdin, "{password}");
        }
        let until = Instant::now() + Duration::from_secs(180);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if stopped(cancelled) || Instant::now() >= until {
                stop_child(&mut child);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "SVN command cancelled or timed out",
                ));
            }
            thread::sleep(Duration::from_millis(20));
        };
        let stdout = stdout.join().unwrap()?;
        let stderr = stderr.join().unwrap()?;
        Ok((status, stdout, stderr))
    })
}

fn accept_certificate(
    mut command: Command,
    cancelled: &AtomicBool,
) -> std::io::Result<(bool, ExitStatus)> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take();
    let mut error = child.stderr.take().unwrap();
    let (sender, chunks) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buffer = [0u8; 2048];
        while let Ok(n @ 1..) = error.read(&mut buffer) {
            if sender.send(buffer[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut tail = Vec::new();
    let mut accepted = false;
    while !stopped(cancelled) && Instant::now() < deadline {
        match chunks.recv_timeout(Duration::from_millis(30)) {
            Ok(bytes) => {
                tail.extend(bytes);
                if tail
                    .windows(b"(p)ermanently?".len())
                    .any(|entry| entry == b"(p)ermanently?")
                    && let Some(mut input) = input.take()
                {
                    accepted = writeln!(input, "p").is_ok();
                }
                if tail.len() > 4096 {
                    tail.drain(..tail.len() - 2048);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(status) = child.try_wait()? {
                    let _ = reader.join();
                    return Ok((accepted, status));
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    stop_child(&mut child);
    let status = child.wait()?;
    let _ = reader.join();
    Ok((accepted, status))
}

fn read_pipe(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut pipe).take(MAX_CAPTURE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CAPTURE {
        std::io::copy(&mut pipe, &mut std::io::sink())?;
        return Err(std::io::Error::other("SVN output exceeds 8 MiB"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_and_output_are_safe_to_present() {
        assert_eq!(
            classify("svn: E170001: Authentication failed"),
            Failure::Authentication
        );
        assert_eq!(
            classify("svn: E155036: Please see svn upgrade"),
            Failure::Upgrade
        );
        assert_eq!(
            classify("svn: E230001: Certificate expired and hostname mismatch"),
            Failure::Certificate(vec!["expired", "cn-mismatch"])
        );
        assert_eq!(
            redact("https://admin:secret@server/a secret", Some("secret")),
            "https://***@server/a ***"
        );
    }
}
