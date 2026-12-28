use std::{
    collections::VecDeque,
    io::{Read, Seek, Write},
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
    pub remember: bool,
}

impl Auth {
    fn configure(&self, command: &mut Command, options: &[String]) {
        if let Some(username) = &self.username {
            command.arg("--username").arg(username);
        }
        if self.password.is_some() {
            command.arg("--password-from-stdin");
        }
        if !self.trust.is_empty() {
            command.arg(format!(
                "--trust-server-cert-failures={}",
                self.trust.join(",")
            ));
        }
        if self.no_cache {
            command.arg("--no-auth-cache");
        }
        if self.remember {
            command.args([
                "--config-option",
                "servers:global:store-passwords=yes",
                "--config-option",
                "servers:global:store-auth-creds=yes",
            ]);
        }
        if (self.password.is_some() || !self.trust.is_empty())
            && matches!(
                options.first().map(String::as_str),
                Some("checkout" | "update" | "switch")
            )
            && !options.iter().any(|arg| arg == "--ignore-externals")
        {
            // CLI credentials and trust flags apply to the entire invocation, including externals.
            command.arg("--ignore-externals");
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Authentication,
    Forbidden,
    Certificate(Vec<&'static str>),
    Upgrade,
    Other,
}

pub fn classify(stderr: &str) -> Failure {
    let message = stderr.to_ascii_lowercase();
    if message.contains("e155036") {
        return Failure::Upgrade;
    }
    if [
        "403 forbidden",
        "403 (forbidden)",
        "access forbidden",
        "authorization failed",
        "item is not readable",
    ]
    .iter()
    .any(|reason| message.contains(reason))
        || message.lines().any(|line| {
            line.contains("access to ") && line.trim_end_matches(['.', ' ']).ends_with(" forbidden")
        })
        || message.contains("http status 403")
        || message.contains("status code 403")
        || message.contains("http error 403")
        || message.contains("http/1.1 403")
        || message.contains("http/2 403")
    {
        return Failure::Forbidden;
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
            ("issued for a different hostname", "cn-mismatch"),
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
    deadline: Option<Instant>,
    cat_output: Option<std::fs::File>,
}

impl Default for Runner {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("svn"),
            version: None,
            records: VecDeque::new(),
            output_revision: 0,
            cancelled: Arc::default(),
            deadline: None,
            cat_output: None,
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

    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    pub fn set_cat_output(&mut self, output: std::fs::File) {
        self.cat_output = Some(output);
    }

    pub fn take_cat_output(&mut self) -> std::fs::File {
        self.cat_output.take().expect("cat output was set")
    }

    pub fn version(&mut self) -> Result<String, String> {
        if let Some(version) = &self.version {
            return version.clone();
        }
        let result = self.execute(
            None,
            &["--version".into(), "--quiet".into()],
            &Auth::default(),
            None,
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
        if self.deadline.is_none() || version.is_ok() {
            self.version = Some(version.clone());
        }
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
        self.run_with_limit(cwd, args, auth, None)
    }

    /// Keep only the start of stdout, draining the rest so SVN can exit normally.
    pub fn run_prefix(&mut self, cwd: &Path, args: &[String], limit: u64) -> Output {
        self.run_with_limit(Some(cwd), args, &Auth::default(), Some(limit))
    }

    fn run_with_limit(
        &mut self,
        cwd: Option<&Path>,
        args: &[String],
        auth: &Auth,
        limit: Option<u64>,
    ) -> Output {
        if stopped(&self.cancelled) || self.deadline.is_some_and(|until| Instant::now() >= until) {
            return Output {
                stdout: Vec::new(),
                stderr: "SVN operation cancelled".into(),
                success: false,
            };
        }
        match self.version() {
            Ok(_) => self.execute(cwd, args, auth, limit),
            Err(stderr) => Output {
                stdout: Vec::new(),
                stderr,
                success: false,
            },
        }
    }

    /// Non-interactive SVN trust flags are temporary even when auth caching is enabled.
    /// Only this read-only probe answers Subversion's native permanent-trust prompt.
    pub fn remember_certificate(
        &mut self,
        cwd: Option<&Path>,
        url: &str,
        fingerprint: Option<&str>,
    ) -> bool {
        if stopped(&self.cancelled) || !url.starts_with("https://") {
            return false;
        }
        let Some(program) = resolve_executable(&self.executable) else {
            return false;
        };
        let mut command = Command::new(program);
        command.args(["info", "--force-interactive", "--xml", "--", url]);
        configure(&mut command, cwd);
        let result = accept_certificate(command, &self.cancelled, fingerprint);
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

    pub fn certificate_fingerprint(&self, url: &str) -> Option<String> {
        self.probe(url, |text, _| reported_fingerprint(text))
    }

    pub fn authentication_realm(
        &self,
        url: &str,
        trust: &[&str],
        fingerprint: Option<&str>,
    ) -> Option<String> {
        let mut accepted = false;
        self.probe(url, |text, input| {
            if let Some(realm) = reported_realm(text) {
                return Some(realm.to_owned());
            }
            if !accepted
                && !trust.is_empty()
                && certificate_prompt_matches(text, "(t)emporarily", fingerprint)
                && matches!(classify(&format!("E230001 {text}")), Failure::Certificate(flags)
                    if flags.iter().all(|flag| trust.contains(flag)))
                && let Some(input) = input
            {
                accepted = writeln!(input, "t").is_ok();
            }
            None
        })
    }

    pub fn cached_username(&self, matches_realm: impl Fn(&str) -> bool) -> Option<String> {
        // Keep the local auth listing out of command records. SVN masks secrets by default.
        let (status, stdout, _) = self.read_auth_command(None, &["auth"])?;
        if !status.success() {
            return None;
        }
        cached_username(std::str::from_utf8(&stdout).ok()?, matches_realm).map(str::to_owned)
    }

    /// Check whether a new SVN process can access this URL with its own cache.
    /// A successful read can also be anonymous. The caller tracks whether it was challenged.
    pub fn cached_login(&self, cwd: Option<&Path>, url: &str, trust: &[&str]) -> Option<bool> {
        let trust_option = format!("--trust-server-cert-failures={}", trust.join(","));
        let mut args = vec!["info", "--xml"];
        if !trust.is_empty() {
            args.push(&trust_option);
        }
        args.extend(["--", url]);
        let (status, _, stderr) = self.read_auth_command(cwd, &args)?;
        if status.success() {
            Some(true)
        } else if classify(&String::from_utf8_lossy(&stderr)) == Failure::Authentication {
            Some(false)
        } else {
            None
        }
    }

    fn read_auth_command(
        &self,
        cwd: Option<&Path>,
        args: &[&str],
    ) -> Option<(ExitStatus, Vec<u8>, Vec<u8>)> {
        let deadline = Instant::now() + Duration::from_secs(6);
        let deadline = self.deadline.map_or(deadline, |outer| outer.min(deadline));
        if stopped(&self.cancelled) || Instant::now() >= deadline {
            return None;
        }
        let mut command = Command::new(resolve_executable(&self.executable)?);
        command
            .args(["--non-interactive", "--no-auth-cache"])
            .args(args);
        configure(&mut command, cwd);
        capture(command, None, &self.cancelled, Some(deadline), None, None).ok()
    }

    fn probe(
        &self,
        url: &str,
        mut inspect: impl FnMut(&str, &mut Option<std::process::ChildStdin>) -> Option<String>,
    ) -> Option<String> {
        if stopped(&self.cancelled) {
            return None;
        }
        let program = resolve_executable(&self.executable)?;
        let mut command = Command::new(program);
        command.args([
            "info",
            "--force-interactive",
            "--no-auth-cache",
            // Realm and fingerprint probes use piped prompts. Don't open a platform keychain UI.
            "--config-option",
            "config:auth:password-stores=",
            "--xml",
            "--",
            url,
        ]);
        configure(&mut command, None);
        let mut probe = PromptProbe::start(command).ok()?;
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut buffer = Vec::new();
        while !stopped(&self.cancelled) && Instant::now() < deadline {
            match probe.chunks.recv_timeout(Duration::from_millis(30)) {
                Ok(bytes) => {
                    buffer.extend(bytes);
                    if let Some(value) =
                        inspect(&String::from_utf8_lossy(&buffer), &mut probe.input)
                    {
                        return Some(value);
                    }
                    if buffer.len() > 16_384 {
                        return None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
    }

    fn execute(
        &mut self,
        cwd: Option<&Path>,
        args: &[String],
        auth: &Auth,
        limit: Option<u64>,
    ) -> Output {
        let started = Instant::now();
        let program = resolve_executable(&self.executable);
        let mut command = Command::new(program.as_deref().unwrap_or(&self.executable));
        let (options, targets) = args
            .iter()
            .rposition(|arg| arg == "--")
            .map_or((args, &[][..]), |at| args.split_at(at));
        command.args(options).arg("--non-interactive");
        auth.configure(&mut command, options);
        command.args(targets);
        configure(&mut command, cwd);
        let result = if program.is_some() {
            let stdout = if args.first().is_some_and(|subcommand| subcommand == "cat") {
                self.cat_output
                    .as_mut()
                    .map(|file| {
                        file.set_len(0)?;
                        file.rewind()?;
                        file.try_clone()
                    })
                    .transpose()
            } else {
                Ok(None)
            };
            stdout.and_then(|stdout| {
                capture(
                    command,
                    auth.password.as_deref(),
                    &self.cancelled,
                    self.deadline,
                    limit,
                    stdout,
                )
            })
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
        self.record(command_record(
            &safe_args,
            started.elapsed(),
            code,
            &summary,
            &error,
        ));
        Output {
            stdout,
            stderr,
            success,
        }
    }
}

fn command_record(
    args: &str,
    duration: Duration,
    code: Option<i32>,
    summary: &str,
    error: &str,
) -> String {
    let args = args.replace('\r', "\\r").replace('\n', "\\n");
    let code = code.map_or_else(|| "—".into(), |n| n.to_string());
    let mut record = format!("$ svn {args} · {} ms · exit {code}", duration.as_millis());
    let (summary, error) = (summary.trim_end(), error.trim_end());
    let block = summary.contains(['\r', '\n']) || !error.is_empty();
    if !summary.is_empty() {
        record.push_str(if block { "\n" } else { " · " });
        record.push_str(summary);
    }
    if !error.is_empty() {
        record.push('\n');
        record.push_str(error);
    }
    record
}

pub fn reported_realm(message: &str) -> Option<&str> {
    message.split_inclusive('\n').find_map(|line| {
        let line = line.strip_suffix('\n')?;
        let realm = line.trim().strip_prefix("Authentication realm:")?.trim();
        (!realm.is_empty()).then_some(realm)
    })
}

fn cached_username(text: &str, matches_realm: impl Fn(&str) -> bool) -> Option<&str> {
    let mut matched = false;
    for line in text.lines() {
        if let Some(realm) = line.strip_prefix("Authentication realm:") {
            matched = matches_realm(realm.trim());
        } else if line.trim().is_empty() || line.starts_with("Credential kind:") {
            matched = false;
        } else if matched && let Some(username) = line.strip_prefix("Username:") {
            let username = username.trim();
            if !username.is_empty() && !username.chars().any(char::is_control) {
                return Some(username);
            }
        }
    }
    None
}

pub fn reported_fingerprint(message: &str) -> Option<String> {
    message.split_inclusive('\n').find_map(|line| {
        let (name, value) = line
            .strip_suffix('\n')?
            .trim()
            .trim_start_matches('-')
            .trim()
            .split_once(':')?;
        let value = value.trim();
        (name.to_ascii_lowercase().ends_with("fingerprint") && !value.is_empty())
            .then(|| value.to_ascii_lowercase())
    })
}

fn certificate_prompt_matches(text: &str, choice: &str, fingerprint: Option<&str>) -> bool {
    text.contains(choice)
        && fingerprint
            .is_none_or(|expected| reported_fingerprint(text).as_deref() == Some(expected))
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
    deadline: Option<Instant>,
    limit: Option<u64>,
    stdout: Option<std::fs::File>,
) -> std::io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(if password.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(stdout.map_or_else(Stdio::piped, Stdio::from))
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take().unwrap();
    thread::scope(|scope| {
        let stdout = scope.spawn(|| match (stdout, limit) {
            (Some(stdout), Some(limit)) => read_prefix(stdout, limit),
            (Some(stdout), None) => read_pipe(stdout),
            (None, _) => Ok(Vec::new()),
        });
        let stderr = scope.spawn(|| read_pipe(stderr));
        if let Some((mut stdin, password)) = child.stdin.take().zip(password) {
            let _ = writeln!(stdin, "{password}");
        }
        let until = deadline.unwrap_or_else(|| Instant::now() + Duration::from_secs(180));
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

fn read_prefix(mut pipe: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut pipe).take(limit).read_to_end(&mut bytes)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(bytes)
}

struct PromptProbe {
    child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    chunks: mpsc::Receiver<Vec<u8>>,
    reader: Option<thread::JoinHandle<()>>,
}

impl PromptProbe {
    fn start(mut command: Command) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Force SVN's prompts onto the pipes by detaching from the controlling terminal.
            // setsid also creates the process group used by stop_child.
            // SAFETY: the hook only calls setsid and captures errno on failure.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take();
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
        Ok(Self {
            child,
            input,
            chunks,
            reader: Some(reader),
        })
    }
}

impl Drop for PromptProbe {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            stop_child(&mut self.child);
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn accept_certificate(
    command: Command,
    cancelled: &AtomicBool,
    fingerprint: Option<&str>,
) -> std::io::Result<(bool, ExitStatus)> {
    let mut probe = PromptProbe::start(command)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut tail = Vec::new();
    let mut accepted = false;
    while !stopped(cancelled) && Instant::now() < deadline {
        match probe.chunks.recv_timeout(Duration::from_millis(30)) {
            Ok(bytes) => {
                tail.extend(bytes);
                if certificate_prompt_matches(
                    &String::from_utf8_lossy(&tail),
                    "(p)ermanently?",
                    fingerprint,
                ) && let Some(mut input) = probe.input.take()
                {
                    accepted = writeln!(input, "p").is_ok();
                }
                if tail.len() > 4096 {
                    tail.drain(..tail.len() - 2048);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(status) = probe.child.try_wait()? {
                    return Ok((accepted, status));
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    stop_child(&mut probe.child);
    let status = probe.child.wait()?;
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
    fn command_records_use_one_line_unless_output_or_errors_need_a_body() {
        let duration = Duration::from_millis(27);
        let log =
            |summary, stderr| command_record("status --xml", duration, Some(0), summary, stderr);
        let header = "$ svn status --xml · 27 ms · exit 0";
        assert_eq!(
            log("676 bytes\r\n\r\n", ""),
            format!("{header} · 676 bytes")
        );
        assert_eq!(log("\n  \n", "\n"), header);
        assert_eq!(
            log("Updating '.'\nAt revision 5.\n\n", ""),
            format!("{header}\nUpdating '.'\nAt revision 5.")
        );
        assert_eq!(
            log("676 bytes", "svn: warning\r\n\r\n"),
            format!("{header}\n676 bytes\nsvn: warning")
        );
        assert_eq!(
            command_record("update odd\nname", duration, Some(1), "", "svn: failed\n\n"),
            "$ svn update odd\\nname · 27 ms · exit 1\nsvn: failed"
        );
    }

    #[test]
    fn errors_and_output_are_safe_to_present() {
        assert_eq!(
            classify("svn: E170001: Authentication failed"),
            Failure::Authentication
        );
        for error in [
            "svn: E170001: HTTP 403 Forbidden",
            "svn: E215004: Access forbidden",
            "svn: E170001: Authorization failed",
        ] {
            assert_eq!(classify(error), Failure::Forbidden);
        }
        assert_eq!(
            classify("svn: E155036: Please see svn upgrade"),
            Failure::Upgrade
        );
        assert_eq!(
            classify("svn: E230001: Certificate expired and hostname mismatch"),
            Failure::Certificate(vec!["expired", "cn-mismatch"])
        );
        assert_eq!(
            classify(
                "svn: E230001: Server SSL certificate verification failed: certificate issued for a different hostname, issuer is not trusted"
            ),
            Failure::Certificate(vec!["unknown-ca", "cn-mismatch"])
        );
        assert_eq!(
            redact("https://admin:secret@server/a secret", Some("secret")),
            "https://***@server/a ***"
        );
    }

    #[test]
    fn credential_persistence_is_opt_in_and_passwords_stay_off_argv() {
        let mut command = Command::new("svn");
        Auth {
            username: Some("fixture".into()),
            password: Some("fixture-secret".into()),
            remember: true,
            ..Auth::default()
        }
        .configure(&mut command, &["update".into()]);
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "--username",
                "fixture",
                "--password-from-stdin",
                "--config-option",
                "servers:global:store-passwords=yes",
                "--config-option",
                "servers:global:store-auth-creds=yes",
                "--ignore-externals"
            ]
        );
        let mut command = Command::new("svn");
        Auth {
            password: Some("fixture-secret".into()),
            no_cache: true,
            ..Auth::default()
        }
        .configure(&mut command, &["log".into()]);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--password-from-stdin", "--no-auth-cache"]
        );
    }

    #[test]
    fn cache_listing_only_returns_the_username_from_the_matching_record() {
        let listing = concat!(
            "Authentication realm: <https://host:443> Team\r\n",
            "Password: [not shown]\r\n",
            "\r\n",
            "Username: unbound\r\n",
            "Authentication realm: <https://host:443> Team other\r\n",
            "Username: other\r\n",
            "\r\n",
            "Authentication realm: <https://host:443> Team\r\n",
            "Username: svn-用户\r\n",
        );
        assert_eq!(
            cached_username(listing, |realm| realm == "<https://host:443> Team"),
            Some("svn-用户")
        );
        assert_eq!(
            cached_username(listing, |realm| realm == "<https://another:443> Team"),
            None
        );
        assert_eq!(
            cached_username("Authentication realm: Team\nPassword: [not shown]", |_| {
                true
            }),
            None
        );
    }

    #[test]
    fn tls_probe_only_answers_the_expected_certificate_prompt() {
        let prompt = "Certificate information:\r\n - Fingerprint: A1:B2\r\n(R)eject, accept (t)emporarily or accept (p)ermanently? ";
        assert_eq!(reported_fingerprint(prompt).as_deref(), Some("a1:b2"));
        assert!(certificate_prompt_matches(
            prompt,
            "(t)emporarily",
            Some("a1:b2")
        ));
        assert!(!certificate_prompt_matches(
            prompt,
            "(p)ermanently?",
            Some("a1:b3")
        ));
        assert_eq!(
            reported_realm("Authentication realm: <svn://server:3690> Team\r\nPassword:"),
            Some("<svn://server:3690> Team")
        );
        assert!(reported_realm("Authentication realm: partial").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn prompt_probe_uses_pipes_in_a_detached_session() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"
if (exec </dev/tty) 2>/dev/null; then exit 1; fi
printf 'ready\n' >&2
IFS= read -r reply && [ "$reply" = 'from pipe' ]
"#,
        ]);
        let mut probe = PromptProbe::start(command).unwrap();
        let pid = probe.child.id() as libc::pid_t;
        // SAFETY: these calls only query the live child process.
        let (sid, pgid) = unsafe { (libc::getsid(pid), libc::getpgid(pid)) };
        assert_eq!((sid, pgid), (pid, pid));
        let mut buffer = Vec::new();
        while !buffer.ends_with(b"\n") {
            buffer.extend(probe.chunks.recv_timeout(Duration::from_secs(2)).unwrap());
        }
        assert_eq!(buffer, b"ready\n");
        writeln!(probe.input.take().unwrap(), "from pipe").unwrap();
        assert!(probe.child.wait().unwrap().success());
    }
}
