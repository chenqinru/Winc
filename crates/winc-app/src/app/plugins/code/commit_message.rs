//! 插件通过 Winc 的 AI 设置生成提交信息，模型凭据仅由宿主使用。

use super::host::{Failure, Payload};
use super::messages::{Reason, Request};
use super::workspace::Receipt;
use super::*;
use crate::app::git::commit::generate::{describe, message_from, request};
use crate::app::lifecycle::notice::NoticeAction;
use crate::app::settings::ai_key;
use winc_editor::ai::{self, AiError, Endpoint};
use winc_editor::http::SendError;
use winc_layout::Setting;

pub(super) const METHOD: &str = "winc/generateCommitMessage";
/// 宿主已显示带设置入口的提示，插件无需再次提示。
const NOTIFIED: i32 = -32015;
/// 工作线程的内部证书错误码，在发送应答前转成 NOTIFIED。
const CERTIFICATE: i32 = -32016;
const MAX_CHANGES: usize = 128 << 10;
const MAX_BRANCH: usize = 4096;
const MAX_SUBJECT: usize = 1024;
const MAX_RECENT: usize = 20;
const MAX_MESSAGE: usize = 16 << 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Generate {
    changes: String,
    branch: Option<String>,
    subjects: Vec<String>,
}

pub(super) fn read(params: &Json) -> Result<Request, Reason> {
    let bad = |field| Reason::BadParams {
        method: METHOD,
        field,
    };
    let changes = params
        .get("changes")
        .and_then(Json::as_str)
        .filter(|text| text.len() <= MAX_CHANGES && !text.trim().is_empty())
        .ok_or_else(|| bad("changes"))?;
    let branch = match params.get("branch") {
        None | Some(Json::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|text| text.len() <= MAX_BRANCH)
                .ok_or_else(|| bad("branch"))?
                .to_owned(),
        ),
    };
    let subjects = match params.get("recentCommits") {
        None | Some(Json::Null) => Vec::new(),
        Some(value) => value
            .as_array()
            .filter(|items| items.len() <= MAX_RECENT)
            .ok_or_else(|| bad("recentCommits"))?
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .filter(|text| text.len() <= MAX_SUBJECT)
                    .map(|text| text.lines().next().unwrap_or_default().to_owned())
                    .ok_or_else(|| bad("recentCommits"))
            })
            .collect::<Result<_, _>>()?,
    };
    Ok(Request::GenerateCommitMessage(Generate {
        changes: changes.to_owned(),
        branch,
        subjects,
    }))
}

impl App {
    pub(super) fn code_generate_commit_message(
        &mut self,
        plugin: &str,
        id: Json,
        input: Generate,
        received: Instant,
        receipt: &Receipt,
    ) {
        let prepared = receipt.bind(None).and_then(|bound| {
            self.code_require_interaction(plugin, METHOD, received)?;
            let unset = |app: &mut App, text: &str, setting| {
                app.notify_with(
                    NoticeKind::Warning,
                    text,
                    NoticeAction::ShowSetting(setting),
                );
                (NOTIFIED, text.to_owned())
            };
            if !self.commit_generation_on() {
                return Err(unset(
                    self,
                    t!("git-generate-off"),
                    Setting::GitGenerateCommitMessage,
                ));
            }
            let endpoint = Endpoint::from_config(&self.config)
                .filter(|model| !model.model.is_empty())
                .ok_or_else(|| unset(self, t!("git-generate-unset"), Setting::AiModel))?;
            let template = self.read_commit_prompt().map_err(|error| {
                (
                    host::FAILED,
                    t!("git-generate-prompt-failed", error = error.to_string()),
                )
            })?;
            Ok((bound, endpoint, template))
        });
        let (bound, mut endpoint, template) = match prepared {
            Ok(ready) => ready,
            Err(error) => return self.code_answer(plugin, id, METHOD, Err(error)),
        };
        let language = winc_i18n::external_native_name().unwrap_or_else(|| {
            match winc_i18n::locale() {
                winc_i18n::Locale::ZhCn => "Simplified Chinese",
                winc_i18n::Locale::EnUs => "English",
            }
            .to_owned()
        });
        self.code_spawn(
            plugin,
            (id, METHOD, None),
            false,
            bound,
            move |cancel, bound| {
                let (mut system, prompt) = request(
                    template.as_deref(),
                    &language,
                    input.branch.as_deref(),
                    &input.subjects,
                    &input.changes,
                );
                if template.is_none() {
                    system = system.replacen("the Git commit message", "a commit message", 1);
                }
                endpoint.api_key = ai_key::effective(endpoint.api_key.take());
                if cancel.is_cancelled() || !bound.valid() {
                    return Err(host::cancelled());
                }
                let mut curl = crate::web::ai_curl();
                curl.args(["--user-agent", &format!("Winc/{}", winc_version::VERSION)]);
                let answer = ai::complete(&endpoint, &system, &prompt, curl, cancel)
                    .map_err(|error| public_error(error, endpoint.verify_certificate))?;
                let message = commit_text(answer, &endpoint);
                if message.is_empty() {
                    return Err(public_error(AiError::Empty, false));
                }
                let end = message.floor_char_boundary(message.len().min(MAX_MESSAGE));
                Ok(Payload::CommitMessage(message[..end].trim_end().to_owned()))
            },
        );
    }

    pub(super) fn code_commit_message_failure(&mut self, error: &mut Failure) {
        if error.0 == CERTIFICATE {
            self.notify_with(
                NoticeKind::Error,
                &error.1,
                NoticeAction::ShowSetting(Setting::AiVerifyCertificate),
            );
            error.0 = NOTIFIED;
        }
    }
}

/// 服务端可能回显认证信息。先移除密钥，再按原生提交信息规则清理文本。
fn commit_text(mut answer: String, endpoint: &Endpoint) -> String {
    let header_keys = endpoint.headers.iter().filter_map(|(header, value)| {
        match header.to_ascii_lowercase().as_str() {
            "authorization" => Some(
                value
                    .split_once(' ')
                    .map_or(value.as_str(), |(_, key)| key)
                    .trim(),
            ),
            "api-key" | "x-api-key" | "x-goog-api-key" => Some(value.trim()),
            _ => None,
        }
    });
    for key in endpoint.api_key.as_deref().into_iter().chain(header_keys) {
        if !key.is_empty() && answer.contains(key) {
            answer = answer.replace(key, "***");
        }
    }
    message_from(&answer)
}

/// 接口的错误正文和 curl 原始诊断可能包含认证信息，仅返回安全的原因和状态码。
fn public_error(error: AiError, verify: bool) -> Failure {
    let error = match error {
        AiError::Status(code, _) => AiError::Status(code, None),
        AiError::Send(SendError::Curl { code, .. }) => AiError::Send(SendError::Curl {
            code,
            stderr: String::new(),
        }),
        AiError::Send(SendError::Cancelled) => return host::cancelled(),
        error => error,
    };
    let (reason, certificate) = describe(error, verify);
    (
        if certificate {
            CERTIFICATE
        } else {
            host::FAILED
        },
        t!("git-generate-failed", error = reason),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use winc_config::Config;
    use winc_editor::Editor;

    const PLUGIN: &str = "fixture.commit";
    const GENERATE: &str =
        r#"{"id":1,"method":"winc/generateCommitMessage","params":{"changes":"M README.md"}}"#;

    fn app() -> App {
        let mut app = App::for_test(Editor::default(), Config::default());
        app.plugins = Some(Box::default());
        app.code_fake_start(PLUGIN, "test");
        app
    }

    fn error_code(app: &mut App) -> i32 {
        app.code_fake_sent(PLUGIN)
            .iter()
            .filter_map(|body| Json::parse(body))
            .find_map(|body| Some(body.get("error")?.get("code")?.as_number()? as i32))
            .unwrap()
    }

    #[test]
    fn parameters_require_changes_and_bound_each_part_of_the_prompt() {
        for json in [
            r#"{}"#,
            r#"{"changes":" "}"#,
            r#"{"changes":42}"#,
            r#"{"changes":"a","branch":[]}"#,
            r#"{"changes":"a","recentCommits":[true]}"#,
        ] {
            assert!(read(&Json::parse(json).unwrap()).is_err(), "{json}");
        }
        let request = Json::object([("changes", Json::String("a".repeat(MAX_CHANGES)))]);
        assert!(read(&request).is_ok());
        let request = Json::object([("changes", Json::String("a".repeat(MAX_CHANGES + 1)))]);
        assert!(read(&request).is_err());
        let request = Json::object([
            ("changes", Json::String("a".into())),
            (
                "recentCommits",
                Json::Array(vec![Json::String("subject".into()); MAX_RECENT + 1]),
            ),
        ]);
        assert!(read(&request).is_err());
        let valid =
            Json::parse(r#"{"changes":"diff","branch":"trunk","recentCommits":["Subject\nBody"]}"#)
                .unwrap();
        assert_eq!(
            read(&valid).unwrap(),
            Request::GenerateCommitMessage(Generate {
                changes: "diff".into(),
                branch: Some("trunk".into()),
                subjects: vec!["Subject".into()]
            })
        );
    }

    #[test]
    fn missing_settings_show_actions_only_after_user_interaction() {
        let mut app = app();
        app.code_message(PLUGIN, GENERATE);
        assert_eq!(error_code(&mut app), super::super::editor::NO_INTERACTION);
        assert!(app.notices.top().is_none());

        app.code_interacted(PLUGIN);
        app.code_message(PLUGIN, GENERATE);
        assert_eq!(error_code(&mut app), NOTIFIED);
        assert!(matches!(
            app.notices.top().unwrap().action,
            Some(NoticeAction::ShowSetting(Setting::GitGenerateCommitMessage))
        ));

        app.config.git_generate_commit_message = Some(true);
        app.code_interacted(PLUGIN);
        app.code_message(PLUGIN, GENERATE);
        assert_eq!(error_code(&mut app), NOTIFIED);
        assert!(matches!(
            app.notices.top().unwrap().action,
            Some(NoticeAction::ShowSetting(Setting::AiModel))
        ));
    }

    #[test]
    fn certificate_failures_keep_provider_details_private() {
        let mut app = app();
        let mut error = public_error(
            AiError::Send(SendError::Curl {
                code: Some(60),
                stderr: "private diagnostic".into(),
            }),
            true,
        );
        assert_eq!(error.0, CERTIFICATE);
        app.code_commit_message_failure(&mut error);
        assert_eq!(error.0, NOTIFIED);
        assert!(matches!(
            app.notices.top().unwrap().action,
            Some(NoticeAction::ShowSetting(Setting::AiVerifyCertificate))
        ));
        assert!(!error.1.contains("private diagnostic"));
        let (_, error) = public_error(
            AiError::Status(401, Some("private diagnostic".into())),
            true,
        );
        assert!(error.contains("401"));
        assert!(!error.contains("private diagnostic"));
    }

    #[test]
    fn model_replies_cannot_echo_the_api_key_back_to_plugins() {
        let config = Config {
            ai_model: Some("fixture".into()),
            ai_api_key: Some("fixture-key".into()),
            ..Config::default()
        };
        let mut endpoint = Endpoint::from_config(&config).unwrap();
        endpoint
            .headers
            .insert("Authorization".into(), "Bearer fixture-header".into());
        assert_eq!(
            commit_text(
                "```text\nMention fixture-key and fixture-header\n```".into(),
                &endpoint
            ),
            "Mention *** and ***"
        );
    }

    #[test]
    fn cancel_request_stops_the_generation_job_and_suppresses_its_result() {
        let mut app = app();
        let receipt = app.plugins.as_ref().unwrap().code.source.capture();
        let id = Json::Number(1.0);
        let (ready, waiting) = std::sync::mpsc::channel();
        let (finish, release) = std::sync::mpsc::channel();
        app.code_spawn(
            PLUGIN,
            (id, METHOD, None),
            false,
            receipt,
            move |cancel, _| {
                ready.send(cancel.clone()).unwrap();
                release.recv_timeout(Duration::from_secs(3)).unwrap();
                Ok(Payload::CommitMessage("late result".into()))
            },
        );
        let cancel = waiting.recv_timeout(Duration::from_secs(3)).unwrap();
        app.code_message(PLUGIN, r#"{"method":"$/cancelRequest","params":{"id":1}}"#);
        assert!(cancel.is_cancelled());
        finish.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            app.code_take_replies(PLUGIN);
            if let Some(reply) = app
                .code_fake_sent(PLUGIN)
                .into_iter()
                .find(|frame| frame.contains("\"id\":1"))
            {
                assert!(reply.contains("-32800"), "{reply}");
                assert!(!reply.contains("late result"));
                break;
            }
            assert!(Instant::now() < until, "no cancellation reply");
            std::thread::yield_now();
        }
    }
}
