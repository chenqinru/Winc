use super::{ui::short_repo_names, *};
use std::fmt::Write as _;
use std::io::Read;

const METHOD: &str = "winc/generateCommitMessage";
// The host consumes the same five-second interaction grant as the picker.
const DIFF_TIME: Duration = Duration::from_secs(3);
const CONTEXT_TIME: Duration = Duration::from_secs(4);
const MODEL_TIMEOUT: Duration = Duration::from_secs(620);
const HOST_NOTIFIED: i64 = -32015;
const REQUEST_CANCELLED: i64 = -32800;
const FILE_LIMIT: usize = 16 << 10;
const PATCH_LIMIT: usize = 64 << 10;
const MAX_FILES: usize = 64;
const SUMMARY_LIMIT: usize = 36 << 10;
const RECENT: usize = 10;

pub(super) enum Generation {
    Collecting,
    Waiting {
        request: u64,
        expires: Instant,
        draft: String,
    },
}

struct RepositoryContext {
    root: PathBuf,
    name: String,
    branch: Option<String>,
    files: Vec<Change>,
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn toggle_generation(&mut self) -> Result<(), String> {
        if self.generation.is_some() {
            self.cancel_generation();
            return Ok(());
        }

        self.require_idle()?;
        let plan = self.commit_selection()?;
        let names = short_repo_names(plan.keys().map(PathBuf::as_path));
        let repos: Vec<_> = plan
            .iter()
            .map(|(root, paths)| RepositoryContext {
                root: root.clone(),
                name: names[root.as_path()].clone(),
                branch: self.repositories[root].branch.label(),
                files: paths
                    .iter()
                    .map(|path| self.repositories[root].changes[path].clone())
                    .collect(),
            })
            .collect();
        let started = Instant::now();
        let draft = self.message.clone();
        self.generation = Some(Generation::Collecting);
        let result = self.start_job(
            self.tr("Preparing commit context", "正在整理提交改动"),
            move |worker| {
                let context = collect(&repos, &mut worker.runner, started);
                (!worker.cancelled()).then_some(context)
            },
            move |app, context| {
                if !matches!(app.generation.take(), Some(Generation::Collecting)) {
                    return Ok(());
                }
                if let Some(context) = context {
                    let request = app
                        .client
                        .send(METHOD, context)
                        .map_err(|error| error.to_string())?;
                    app.generation = Some(Generation::Waiting {
                        request,
                        expires: Instant::now() + MODEL_TIMEOUT,
                        draft,
                    });
                }
                Ok(())
            },
        );
        if result.is_err() {
            self.generation = None;
        }
        result
    }

    pub(super) fn cancel_generation(&mut self) {
        match self.generation.take() {
            Some(Generation::Collecting) => self.cancel_job(),
            Some(Generation::Waiting { request, .. }) => {
                self.client.notify("$/cancelRequest", json!({"id":request}));
                self.render_changes();
            }
            None => {}
        }
    }

    pub(super) fn expire_generation(&mut self) {
        if matches!(self.generation, Some(Generation::Waiting { expires, .. }) if Instant::now() >= expires)
        {
            self.cancel_generation();
            self.notice(
                self.tr(
                    "Generating the commit message timed out",
                    "生成提交说明超时",
                ),
                true,
            );
        }
        // A stopped worker can disappear without posting a completion event.
        if self.job.is_none() && matches!(self.generation, Some(Generation::Collecting)) {
            self.generation = None;
            self.render_changes();
        }
    }

    pub(super) fn generation_response(&mut self, frame: &Value) -> bool {
        if !matches!(self.generation, Some(Generation::Waiting { request, .. }) if frame["id"] == request)
        {
            return false;
        }
        let Some(Generation::Waiting { draft, .. }) = self.generation.take() else {
            return false;
        };
        if let Some(error) = frame.get("error") {
            let code = error["code"].as_i64();
            if !matches!(code, Some(HOST_NOTIFIED | REQUEST_CANCELLED)) {
                let message = error["message"].as_str().unwrap_or_else(|| {
                    self.tr("Couldn't generate the commit message", "无法生成提交说明")
                });
                let error = protocol::CallError {
                    code,
                    message: message.into(),
                };
                self.report_error(&error.into_error_string());
            }
        } else if let Some(message) = frame["result"]["message"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
        {
            // Do not overwrite a draft the user edited while waiting for the model.
            if self.message == draft {
                self.message = message.to_owned();
                self.client.notify(
                    "winc/setInput",
                    json!({"page":"changes","id":"message","value":self.message}),
                );
            }
        } else {
            self.notice(
                self.tr("The model returned no commit message", "模型未返回提交说明"),
                true,
            );
        }
        self.render_changes();
        true
    }
}

fn collect(repos: &[RepositoryContext], runner: &mut Runner, started: Instant) -> Value {
    let diff_until = started + DIFF_TIME;
    runner.set_deadline(diff_until);
    let mut summary = String::from("Selected Subversion changes:\n");
    let mut patches = Vec::new();
    let mut sampled = 0;
    let mut listed = 0;
    for repo in repos {
        let mut counts = BTreeMap::<&str, usize>::new();
        for change in &repo.files {
            *counts.entry(change.mark()).or_default() += 1;
        }
        let branch = repo.branch.as_deref().unwrap_or("repository root");
        let _ = writeln!(
            summary,
            "\n{} ({}) · {} selected",
            one_line(&repo.name, 200),
            one_line(branch, 200),
            repo.files.len()
        );
        for (state, count) in counts {
            let _ = writeln!(summary, "  {state}: {count}");
        }
        for change in &repo.files {
            if listed == 100 || summary.len() >= SUMMARY_LIMIT {
                break;
            }
            listed += 1;
            let label = one_line(
                &change
                    .path
                    .strip_prefix(&repo.root)
                    .unwrap_or(&change.path)
                    .to_string_lossy(),
                256,
            );
            let patch = if sampled < MAX_FILES && Instant::now() < diff_until {
                sampled += 1;
                file_patch(runner, &repo.root, change, &label)
            } else {
                Patch::Omitted
            };
            let note = match patch {
                Patch::Text(text) => {
                    patches.push(text);
                    ""
                }
                Patch::Binary => " (binary)",
                Patch::Omitted => " (patch omitted)",
            };
            let _ = writeln!(summary, "  {} {label}{note}", change.mark());
        }
        if summary.len() >= SUMMARY_LIMIT {
            break;
        }
    }
    let total: usize = repos.iter().map(|repo| repo.files.len()).sum();
    if listed < total {
        let _ = writeln!(summary, "[{} additional selected paths]", total - listed);
    }
    summary.push_str("\nSelected patches:\n");
    let mut remaining = PATCH_LIMIT;
    for (index, patch) in patches.iter().enumerate() {
        let share = remaining / (patches.len() - index);
        let start = summary.len();
        push_patch(&mut summary, patch, share);
        remaining -= summary.len() - start;
    }

    let until = started + CONTEXT_TIME;
    let mut log = Vec::new();
    for (index, repo) in repos.iter().enumerate() {
        let now = Instant::now();
        let share = until.saturating_duration_since(now) / (repos.len() - index) as u32;
        if share.is_zero() {
            break;
        }
        // Keep history best-effort and non-interactive. A slow server cannot consume the entire grant.
        runner.set_deadline(now + share);
        let output = runner.run_prefix(
            &repo.root,
            &args(
                &["log", "--xml", "--limit", "10", "-r", "HEAD:1"],
                [svn::target(&repo.root)],
            ),
            64 << 10,
        );
        if let Ok(items) = output.text().and_then(xml::log) {
            log.extend(items.into_iter().take(RECENT));
        }
    }
    log.sort_by(|left, right| {
        right
            .date
            .cmp(&left.date)
            .then(right.revision.cmp(&left.revision))
    });
    let subjects: Vec<_> = log
        .iter()
        .filter_map(|item| item.message.lines().next().map(|line| one_line(line, 512)))
        .filter(|line| !line.is_empty())
        .take(RECENT)
        .collect();
    let branch = match repos {
        [repo] => repo.branch.as_ref().map(|label| one_line(label, 512)),
        _ => Some(
            repos
                .iter()
                .filter_map(|repo| {
                    repo.branch.as_ref().map(|branch| {
                        format!("{}: {}", one_line(&repo.name, 100), one_line(branch, 100))
                    })
                })
                .take(10)
                .collect::<Vec<_>>()
                .join(", "),
        )
        .filter(|label| !label.is_empty()),
    };
    json!({"changes":summary,"branch":branch,"recentCommits":subjects})
}

enum Patch {
    Text(String),
    Binary,
    Omitted,
}

fn file_patch(runner: &mut Runner, root: &Path, change: &Change, label: &str) -> Patch {
    // SVN diff skips missing paths until they are scheduled for deletion.
    if change.item == "missing" {
        let output = runner.run_prefix(
            root,
            &args(&["cat", "-r", "BASE"], [svn::target(&change.path)]),
            (FILE_LIMIT + 1) as u64,
        );
        return if output.success {
            file_content_patch(&output.stdout, label, "/dev/null", '-')
        } else {
            Patch::Omitted
        };
    }
    if change.item != "unversioned" {
        let output = runner.run_prefix(
            root,
            &args(
                &["diff", "--internal-diff", "--depth", "empty"],
                [svn::target(&change.path)],
            ),
            (FILE_LIMIT + 1) as u64,
        );
        if !output.success {
            return Patch::Omitted;
        }
        let Some(text) = utf8_prefix(&output.stdout) else {
            return Patch::Binary;
        };
        if text
            .lines()
            .any(|line| line == "Cannot display: file marked as a binary type.")
        {
            return Patch::Binary;
        }
        if !text.trim().is_empty() {
            return Patch::Text(limit_patch(text));
        }
        if change.item != "added" {
            return Patch::Omitted;
        }
    }
    new_file(&change.path, label)
}

fn new_file(path: &Path, label: &str) -> Patch {
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return Patch::Omitted;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return Patch::Omitted;
    };
    let mut content = Vec::new();
    if file
        .take((FILE_LIMIT + 1) as u64)
        .read_to_end(&mut content)
        .is_err()
    {
        return Patch::Omitted;
    }
    file_content_patch(&content, "/dev/null", label, '+')
}

fn file_content_patch(content: &[u8], old: &str, new: &str, marker: char) -> Patch {
    let Some(text) = utf8_prefix(content) else {
        return Patch::Binary;
    };
    let mut patch = format!("--- {old}\n+++ {new}\n");
    for line in text.lines() {
        let _ = writeln!(patch, "{marker}{line}");
    }
    Patch::Text(limit_patch(&patch))
}

fn utf8_prefix(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

fn limit_patch(text: &str) -> String {
    let mut patch = String::new();
    push_patch(&mut patch, text, FILE_LIMIT);
    patch
}

fn push_patch(output: &mut String, text: &str, budget: usize) {
    let marker = "\n[Patch truncated]\n";
    if text.len() < budget {
        output.push_str(text);
        if !text.ends_with('\n') {
            output.push('\n');
        }
    } else if budget > marker.len() {
        let end = text.floor_char_boundary((budget - marker.len()).min(text.len()));
        output.push_str(&text[..end]);
        output.push_str(marker);
    }
}

fn one_line(text: &str, limit: usize) -> String {
    text[..text.floor_char_boundary(text.len().min(limit))]
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_fit_the_budget_without_split_utf8_or_binary_content() {
        let text = "目录\n".repeat(FILE_LIMIT);
        let patch = limit_patch(&text);
        assert!(patch.len() <= FILE_LIMIT);
        assert!(patch.starts_with("目录\n"));
        assert!(patch.ends_with("[Patch truncated]\n"));
        let mut shared = String::new();
        push_patch(&mut shared, &text, 51);
        assert!(shared.len() <= 51);
        assert!(shared.ends_with("[Patch truncated]\n"));
        assert_eq!(utf8_prefix(b"text\0secret"), None);
        assert_eq!(utf8_prefix(&[0xff]), None);
        assert_eq!(utf8_prefix(b"abc\xe5"), Some("abc"));
    }
}
