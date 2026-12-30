use super::{Workspace, ui::localized_text};
use crate::svn::runner::{Failure, classify};
use std::{borrow::Cow, io::Write};

const SUMMARY_LIMIT: usize = 120;

/// Pick a single user-facing reason without changing the command output record.
pub(super) fn svn_error_summary(error: &str, chinese: bool) -> Option<String> {
    svn_error_reason(error, chinese).map(truncate)
}

pub(super) fn display_error(error: &str, chinese: bool) -> Cow<'_, str> {
    if let Some(reason) = svn_error_summary(error, chinese) {
        return Cow::Owned(reason);
    }
    Cow::Borrowed(if is_svn_error(error) {
        localized_text(chinese, "svnSeeOutput")
    } else {
        error
    })
}

pub(super) fn common_svn_error_summary<'a>(
    mut errors: impl Iterator<Item = &'a str>,
    chinese: bool,
) -> Option<String> {
    let first = svn_error_reason(errors.next()?, chinese)?;
    errors
        .all(|error| svn_error_reason(error, chinese) == Some(first))
        .then(|| truncate(first))
}

fn svn_error_reason(error: &str, chinese: bool) -> Option<&str> {
    if !is_svn_error(error) {
        return None;
    }

    // Prefer specific causes to the generic connection error that may wrap them.
    let message = error.to_ascii_lowercase();
    let has_code = |wanted: &[&str]| error_codes(error).any(|code| wanted.contains(&code));
    let key = match classify(error) {
        Failure::Upgrade => Some("svnErrorUpgrade"),
        Failure::Forbidden => Some("svnErrorForbidden"),
        _ if has_code(&["E195020"]) || message.contains("mixed-revision working copy") => {
            Some("svnErrorMixedRevision")
        }
        _ if has_code(&["E155011", "E160028", "E170004"]) || message.contains("out of date") => {
            Some("svnErrorOutOfDate")
        }
        _ if has_code(&["E155015"]) || message.contains("remains in conflict") => {
            Some("svnErrorConflict")
        }
        _ if has_code(&["E155004"]) || message.contains("working copy locked") => {
            Some("svnErrorLocked")
        }
        _ if has_code(&["E170013"]) || message.contains("unable to connect") => {
            Some("svnErrorConnection")
        }
        _ => None,
    };
    if let Some(key) = key {
        return Some(localized_text(chinese, key));
    }

    // SVN prints the high-level failure before its cause. Hook output can be plain text.
    error.lines().rev().map(strip_diagnostic).find(|line| {
        let tail = line
            .trim_end_matches([':', ')', '.', ' '])
            .to_ascii_lowercase();
        !tail.is_empty() && !tail.ends_with("details follow") && !tail.ends_with("with output")
    })
}

fn is_svn_error(error: &str) -> bool {
    error_codes(error).next().is_some()
        || error.lines().any(|line| {
            line.trim_start()
                .strip_prefix("svn:")
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        })
}

pub(super) fn error_codes(error: &str) -> impl Iterator<Item = &str> {
    error
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .filter(|word| word.starts_with('E') && diagnostic_code(word))
}

fn diagnostic_code(word: &str) -> bool {
    matches!(word.as_bytes(), [b'E' | b'W', digits @ ..] if digits.len() == 6 && digits.iter().all(u8::is_ascii_digit))
}

fn strip_diagnostic(mut line: &str) -> &str {
    loop {
        line = line.trim();
        if let Some(rest) = line
            .strip_prefix("svn:")
            .or_else(|| line.strip_prefix("warning:"))
        {
            line = rest;
        } else if let Some((code, rest)) = line.split_at_checked(7)
            && diagnostic_code(code)
            && (rest.is_empty() || rest.starts_with([':', ' ', '\t']))
        {
            line = rest.strip_prefix(':').unwrap_or(rest);
        } else {
            return line;
        }
    }
}

fn truncate(reason: &str) -> String {
    if let Some((end, _)) = reason.char_indices().nth(SUMMARY_LIMIT) {
        let mut summary = reason[..end].to_owned();
        summary.pop();
        summary.push('…');
        summary
    } else {
        reason.to_owned()
    }
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn svn_operation_failure(&self, title: &str, error: &str) -> String {
        let title = localized_text(self.chinese, title);
        match svn_error_summary(error, self.chinese) {
            Some(reason) => format!("{title}{}{reason}", self.tr(": ", "：")),
            None => format!(
                "{title}{}{}",
                self.tr(". ", "，"),
                localized_text(self.chinese, "svnSeeOutput")
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_svn_errors_have_localized_reasons() {
        for (diagnostics, en, zh) in [
            (
                &[
                    "svn: E155011: File changed",
                    "E160028",
                    "E170004",
                    "svn: File is OUT OF DATE",
                ][..],
                "Working copy is out of date. Update first",
                "工作副本已过期，请先更新",
            ),
            (
                &[
                    "E195020",
                    "svn: Cannot merge into mixed-revision working copy [1:2]",
                ],
                "Working copy has mixed revisions; update first",
                "工作副本包含混合修订，请先更新后再合并",
            ),
            (
                &["E155015", "svn: 'file' remains in conflict"],
                "Unresolved conflicts remain",
                "存在未解决的冲突",
            ),
            (
                &["E155004", "svn: Working copy locked"],
                "Working copy is locked. Run Cleanup first",
                "工作副本已锁定，请先执行清理",
            ),
            (
                &["svn: E155036: Please see svn upgrade"],
                "Working copy format is too old. Upgrade first",
                "工作副本格式过旧，请先升级",
            ),
            (
                &["svn: E170013: Unable to connect\nsvn: E175013: 403 Forbidden"],
                "Access forbidden",
                "没有访问权限",
            ),
            (
                &["E170013", "svn: unable to connect to repository"],
                "Unable to connect to the SVN server",
                "无法连接到 SVN 服务器",
            ),
        ] {
            for error in diagnostics {
                assert_eq!(
                    svn_error_summary(error, false).as_deref(),
                    Some(en),
                    "{error}"
                );
                assert_eq!(
                    svn_error_summary(error, true).as_deref(),
                    Some(zh),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn extracts_the_cause_from_a_diagnostic_chain() {
        let raw = "svn: E165001: Commit failed (details follow):\n\
                   svn: E165001: Commit blocked by pre-commit hook (exit code 1) with output:\n\
                   \nRecord a ticket number in the commit message.\n\
                   svn: E200001: Additional diagnostics (details follow):";
        assert_eq!(
            svn_error_summary(raw, false).as_deref(),
            Some("Record a ticket number in the commit message.")
        );
        assert_eq!(
            svn_error_summary(
                " svn: warning: W200001: svn: E123456: A concrete reason",
                false
            )
            .as_deref(),
            Some("A concrete reason")
        );
    }

    #[test]
    fn counts_unicode_characters_and_leaves_business_messages_alone() {
        let limit = "中".repeat(SUMMARY_LIMIT);
        assert_eq!(
            svn_error_summary(&format!("svn: {limit}"), true),
            Some(limit.clone())
        );
        let summary = svn_error_summary(&format!("svn: {limit}后续"), true).unwrap();
        assert_eq!(summary.chars().count(), SUMMARY_LIMIT);
        assert_eq!(summary, format!("{}…", "中".repeat(SUMMARY_LIMIT - 1)));
        for business in [
            "Select files to commit",
            "This name cannot be written to svn:ignore",
            "svn:ignore rules cannot be empty",
            "The selected list is out of date",
            "Select E1550112 as the name",
        ] {
            assert_eq!(svn_error_summary(business, false), None, "{business}");
        }
        let generic = "svn: E200001: Command failed (details follow):";
        assert_eq!(svn_error_summary(generic, false), None);
        assert_eq!(display_error(generic, false), "See SVN Output for details.");
    }

    #[test]
    fn compares_batch_reasons_before_truncating() {
        let shared = "a".repeat(SUMMARY_LIMIT);
        let first = format!("svn: E200001: {shared} first");
        let second = format!("svn: E200002: {shared} second");
        assert_eq!(
            common_svn_error_summary([first.as_str(), second.as_str()].into_iter(), false),
            None
        );
    }
}
