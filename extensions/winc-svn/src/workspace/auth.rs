use super::*;
use crate::{
    protocol::{CallError, input_params},
    svn::runner::{reported_fingerprint, reported_realm},
};

#[derive(Clone, Default)]
pub(super) struct Session {
    bindings: BTreeMap<String, RealmKey>,
    credentials: BTreeMap<RealmKey, Credentials>,
    usernames: BTreeMap<RealmKey, String>,
    certificates: BTreeMap<String, Certificate>,
    login_generation: u64,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RealmKey {
    origin: String,
    realm: Realm,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Realm {
    Reported(String),
    // A public read-only probe may not be challenged even when writes require a password.
    Target(String),
}

#[derive(Clone)]
struct Credentials {
    username: String,
    password: String,
    remember: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Certificate {
    failures: Vec<&'static str>,
    fingerprint: Option<String>,
}

pub(super) enum AuthError {
    Declined,
    Required,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptMode {
    /// A direct user action may ask Winc for credentials.
    Interactive,
    /// Reuse cached credentials or trust without opening a dialog.
    Silent,
}

impl From<CallError> for AuthError {
    fn from(error: CallError) -> Self {
        // New hosts send a stable code. Older responses may only carry a localized message.
        if error.code == Some(-32004)
            || (error.code.is_none()
                && (error
                    .message
                    .contains("is only allowed once within 5 seconds")
                    || error.message.contains("之后的 5 秒内有效，且只能用一次")))
        {
            Self::Required
        } else {
            Self::Failed(error.message)
        }
    }
}

impl From<String> for AuthError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

struct Endpoint {
    origin: String,
    host: String,
    scope: String,
    target: String,
}

fn without_peg(target: &str) -> &str {
    target.rsplit_once('@').map_or(target, |(base, revision)| {
        if revision.is_empty()
            || revision == "HEAD"
            || revision.bytes().all(|byte| byte.is_ascii_digit())
        {
            base
        } else {
            target
        }
    })
}

impl Endpoint {
    fn parse(target: &str) -> Option<Self> {
        let url = without_peg(target);
        let (scheme, rest) = url.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "svn" => 3690,
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if authority.is_empty() || authority.contains('@') || target.chars().any(char::is_control) {
            return None;
        }
        let (host, port) = if authority.ends_with(']') {
            (authority, default_port)
        } else if let Some((host, port)) = authority.rsplit_once(':') {
            (host, port.parse().ok()?)
        } else {
            (authority, default_port)
        };
        let host = host.to_ascii_lowercase();
        let origin = format!("{scheme}://{host}:{port}");
        Some(Self {
            scope: format!("{origin}/{}", path.trim_end_matches('/')),
            origin,
            host,
            target: target.into(),
        })
    }

    fn from_error(message: &str) -> Option<Self> {
        message
            .split(|ch: char| ch.is_whitespace() || "'\"<>".contains(ch))
            .find_map(Self::parse)
    }

    fn parent_target(&self) -> Option<String> {
        let (scheme, rest) = without_peg(&self.target).split_once("://")?;
        let (parent, _) = rest.trim_end_matches('/').rsplit_once('/')?;
        Some(svn::peg(&format!("{scheme}://{parent}")))
    }

    fn reported_realm(&self, realm: &str) -> Option<Realm> {
        if let Some((server, name)) = realm
            .strip_prefix('<')
            .and_then(|text| text.split_once('>'))
        {
            if Self::parse(server)?.origin != self.origin {
                return None;
            }
            return Some(Realm::Reported(name.trim().to_owned()));
        }
        Some(Realm::Reported(realm.to_owned()))
    }

    fn probe_realm(
        &self,
        runner: &Runner,
        target: &str,
        trust: Option<&Certificate>,
    ) -> Option<Realm> {
        runner
            .authentication_realm(
                target,
                trust.map_or(&[][..], |certificate| certificate.failures.as_slice()),
                trust.and_then(|certificate| certificate.fingerprint.as_deref()),
            )
            .and_then(|realm| self.reported_realm(&realm))
    }

    fn lookup_realm(
        &self,
        runner: &Runner,
        message: &str,
        trust: Option<&Certificate>,
        previous: Option<&RealmKey>,
    ) -> (RealmKey, bool) {
        let (reported, from_info) = match reported_realm(message) {
            Some(realm) => (self.reported_realm(realm), false),
            None => (self.probe_realm(runner, &self.target, trust), true),
        };
        let info_challenged = from_info && reported.is_some();
        let realm = reported
            .or_else(|| previous.map(|key| key.realm.clone()))
            .unwrap_or_else(|| Realm::Target(self.scope.clone()));
        (
            RealmKey {
                origin: self.origin.clone(),
                realm,
            },
            info_challenged,
        )
    }
}

fn endpoint(
    runner: &mut Runner,
    cwd: Option<&Path>,
    command: &[String],
) -> Result<Option<Endpoint>, ()> {
    let split = command
        .iter()
        .rposition(|arg| arg == "--")
        .unwrap_or(command.len());
    let (options, targets) = command.split_at(split);
    let mut urls =
        targets
            .iter()
            .skip(1)
            .chain(options.windows(2).filter_map(|pair| {
                matches!(pair[0].as_str(), "--old" | "--new").then_some(&pair[1])
            }))
            .filter_map(|url| Endpoint::parse(url));
    if let Some(first) = urls.next() {
        return if urls.any(|other| other.origin != first.origin) {
            Err(())
        } else {
            Ok(Some(first))
        };
    }
    let local_network = match options.first().map(String::as_str) {
        Some("status") => options
            .iter()
            .any(|arg| arg == "-u" || arg == "--show-updates"),
        Some("update" | "commit" | "log" | "blame") => true,
        _ => false,
    };
    if !local_network {
        return Ok(None);
    }
    let cwd_target = cwd.map(svn::target);
    let target = if options.first().is_some_and(|arg| arg == "commit") {
        cwd_target.as_ref().or_else(|| targets.get(1))
    } else {
        targets.get(1).or(cwd_target.as_ref())
    };
    let current = target.and_then(|target| {
        let result = runner.run(
            cwd,
            &args(&["info", "--show-item", "url"], [target.clone()]),
            &Auth::default(),
        );
        let url = result.text().ok()?.trim();
        Endpoint::parse(&svn::peg(url))
    });
    Ok(current)
}

fn prompt_input(
    call: &mut impl FnMut(&'static str, Value) -> Result<Value, CallError>,
    title: String,
    label: &str,
    placeholder: &str,
    value: &str,
    password: bool,
) -> Result<String, AuthError> {
    call(
        "winc/showInput",
        input_params(&title, label, placeholder, value, password),
    )?["value"]
        .as_str()
        .map(str::to_owned)
        .ok_or(AuthError::Declined)
}

fn prompt_pick(
    call: &mut impl FnMut(&'static str, Value) -> Result<Value, CallError>,
    title: String,
    labels: [impl AsRef<str>; 2],
) -> Result<u64, AuthError> {
    let items = labels.map(|label| json!({"label":label.as_ref()}));
    call("winc/showPick", json!({"title":title,"items":items}))?["index"]
        .as_u64()
        .filter(|&index| index < 2)
        .ok_or(AuthError::Declined)
}

impl Session {
    pub(super) fn login_generation(&self) -> u64 {
        self.login_generation
    }

    pub(super) fn run(
        &mut self,
        runner: &mut Runner,
        cwd: Option<&Path>,
        command: &[String],
        (chinese, prompts): (bool, PromptMode),
        mut call: impl FnMut(&'static str, Value) -> Result<Value, CallError>,
        mut notice: impl FnMut(&str),
    ) -> Result<Output, AuthError> {
        let tr = |en: &'static str, zh: &'static str| if chinese { zh } else { en };
        let request_endpoint = endpoint(runner, cwd, command);
        let mixed_origins = request_endpoint.is_err();
        let mut site = request_endpoint.ok().flatten();
        let mut realm = site
            .as_ref()
            .and_then(|site| self.bindings.get(&site.scope))
            .cloned();
        let mut credentials = realm
            .as_ref()
            .and_then(|key| self.credentials.get(key))
            .cloned();
        let mut trust: Option<Certificate> = None;
        let mut entered = false;
        let mut info_challenged = false;
        let mut cache_probe_target = None;
        let mut tried_permanent_trust = false;

        for _ in 0..8 {
            let flags = trust
                .as_ref()
                .map_or_else(Vec::new, |certificate| certificate.failures.clone());
            let auth = if let Some(credentials) = &credentials {
                Auth {
                    username: Some(credentials.username.clone()),
                    password: Some(credentials.password.clone()),
                    remember: credentials.remember,
                    no_cache: !credentials.remember,
                    trust: flags,
                }
            } else {
                Auth {
                    no_cache: trust.is_some(),
                    trust: flags,
                    ..Auth::default()
                }
            };
            let output = runner.run(cwd, command, &auth);
            if output.success {
                if let Some(credentials) = &mut credentials
                    && entered
                    && credentials.remember
                {
                    match cache_probe_target
                        .as_deref()
                        .and_then(|target| runner.cached_login(cwd, target, &auth.trust))
                    {
                        Some(true) if info_challenged => {}
                        Some(false) => {
                            credentials.remember = false;
                            notice(ui::localized_text(chinese, "passwordCacheUnavailable"));
                        }
                        _ => notice(ui::localized_text(chinese, "passwordCacheUnverified")),
                    }
                }
                if let Some((key, credentials)) = realm.zip(credentials) {
                    self.credentials.insert(key, credentials);
                }
                if entered {
                    self.login_generation += 1;
                }
                return Ok(output);
            }
            let reported = Endpoint::from_error(&output.stderr);
            let unexpected = site
                .as_ref()
                .zip(reported.as_ref())
                .is_some_and(|(expected, received)| expected.origin != received.origin);
            if site.is_none() {
                site = reported;
            }
            let context = cwd
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .or_else(|| site.as_ref().map(|site| site.host.clone()));
            let title = |label: &str| {
                context.as_ref().map_or_else(
                    || label.to_owned(),
                    |context| {
                        let context: String = context.chars().take(50).collect();
                        format!("{label} · {context}")
                    },
                )
            };
            match classify(&output.stderr) {
                Failure::Forbidden => {
                    return Err(format!(
                        "{}\n{}",
                        title(tr("SVN access forbidden", "没有 SVN 访问权限")),
                        output.stderr
                    )
                    .into());
                }
                Failure::Authentication if !mixed_origins && !unexpected => {
                    if entered {
                        return Err(output.stderr.into());
                    }
                    let previous = realm.take();
                    if let Some(site) = &site {
                        let (key, challenged) = site.lookup_realm(
                            runner,
                            &output.stderr,
                            trust.as_ref(),
                            previous.as_ref(),
                        );
                        realm = Some(key);
                        info_challenged = challenged;
                    }
                    if credentials.take().is_some()
                        && previous == realm
                        && let Some(key) = previous
                    {
                        self.credentials.remove(&key);
                    }
                    if let Some((site, key)) = site.as_ref().zip(realm.as_ref()) {
                        self.bindings.insert(site.scope.clone(), key.clone());
                        if let Some(saved) = self.credentials.get(key) {
                            credentials = Some(saved.clone());
                            continue;
                        }
                    }
                    if prompts == PromptMode::Silent {
                        return Err(AuthError::Required);
                    }
                    let default = realm
                        .as_ref()
                        .and_then(|key| self.usernames.get(key))
                        .cloned()
                        .or_else(|| {
                            let (site, key) = site.as_ref().zip(realm.as_ref())?;
                            if !matches!(key.realm, Realm::Reported(_)) {
                                return None;
                            }
                            runner.cached_username(|cached| {
                                cached.starts_with('<')
                                    && site.reported_realm(cached).as_ref() == Some(&key.realm)
                            })
                        })
                        .unwrap_or_default();
                    let username = prompt_input(
                        &mut call,
                        title(tr("SVN username", "SVN 用户名")),
                        tr("Username", "用户名"),
                        tr("Enter your SVN username", "请输入 SVN 用户名"),
                        &default,
                        false,
                    )?;
                    if let Some(key) = realm.as_ref() {
                        self.usernames.insert(key.clone(), username.clone());
                    }
                    let password = prompt_input(
                        &mut call,
                        title(tr("SVN password", "SVN 密码")),
                        tr("Password", "密码"),
                        tr("Enter your SVN password", "请输入 SVN 密码"),
                        "",
                        true,
                    )?;
                    let remember = prompt_pick(
                        &mut call,
                        title(tr("SVN credentials", "SVN 凭据")),
                        [
                            ui::localized_text(chinese, "rememberCredentials"),
                            ui::localized_text(chinese, "sessionCredentials"),
                        ],
                    )? == 0;
                    if remember && let Some(site) = &site {
                        let mut target = site.target.clone();
                        // A successful remote delete removes the original probe URL.
                        // Only use its parent if that URL also challenges for the same realm.
                        if matches!(
                            command.first().map(String::as_str),
                            Some("delete" | "del" | "remove" | "rm")
                        ) && let Some(key) = &realm
                            && let Some(parent_target) = site.parent_target()
                            && site
                                .probe_realm(runner, &parent_target, trust.as_ref())
                                .as_ref()
                                == Some(&key.realm)
                        {
                            target = parent_target;
                            info_challenged = true;
                        }
                        if !info_challenged {
                            info_challenged =
                                runner.cached_login(cwd, &target, &auth.trust) == Some(false);
                        }
                        cache_probe_target = Some(target);
                    }
                    credentials = Some(Credentials {
                        username,
                        password,
                        remember,
                    });
                    entered = true;
                }
                Failure::Certificate(failures)
                    if !mixed_origins && !unexpected && trust.is_none() =>
                {
                    let fingerprint = reported_fingerprint(&output.stderr).or_else(|| {
                        site.as_ref()
                            .and_then(|site| runner.certificate_fingerprint(&site.target))
                    });
                    let certificate = Certificate {
                        failures,
                        fingerprint,
                    };
                    let trusted = certificate.fingerprint.is_some()
                        && site.as_ref().is_some_and(|site| {
                            self.certificates.get(&site.origin) == Some(&certificate)
                        });
                    if trusted && !tried_permanent_trust {
                        trust = Some(certificate);
                        continue;
                    }
                    if !tried_permanent_trust || !trusted {
                        if prompts == PromptMode::Silent {
                            return Err(AuthError::Required);
                        }
                        let details: String = output.stderr.chars().take(180).collect();
                        let remember = prompt_pick(
                            &mut call,
                            title(tr("SVN TLS certificate", "SVN TLS 证书")),
                            [
                                format!(
                                    "{} · {details}",
                                    tr("Trust for this session", "仅本次会话信任")
                                ),
                                tr("Trust permanently using SVN", "由 SVN 永久信任").into(),
                            ],
                        )? == 1;
                        if let Some(site) = &site {
                            self.certificates
                                .insert(site.origin.clone(), certificate.clone());
                        }
                        if remember
                            && !tried_permanent_trust
                            && site.as_ref().is_some_and(|site| {
                                runner.remember_certificate(
                                    cwd,
                                    &site.target,
                                    certificate.fingerprint.as_deref(),
                                )
                            })
                        {
                            tried_permanent_trust = true;
                            continue;
                        }
                        if remember {
                            tried_permanent_trust = true;
                        }
                    }
                    if tried_permanent_trust {
                        notice(tr(
                            "SVN could not cache the certificate. Trusting it for this session.",
                            "SVN 未能保存证书，本次会话将临时信任。",
                        ));
                    }
                    trust = Some(certificate);
                }
                _ => return Err(output.stderr.into()),
            }
        }
        Err(tr("SVN authentication failed", "SVN 认证失败")
            .to_owned()
            .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn credential_choices_prefill_and_check_cache_reuse() {
        use std::{fs, os::unix::fs::PermissionsExt};

        for (mode, index, chinese, expected_notice) in [
            ("cached", 0, false, None),
            ("blocked", 0, true, Some("passwordCacheUnavailable")),
            ("public", 0, false, Some("passwordCacheUnverified")),
            ("session", 1, false, None),
            ("deleted", 0, false, None),
            (
                "deleted-other-realm",
                0,
                false,
                Some("passwordCacheUnverified"),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let executable = dir.path().join("svn");
            fs::write(dir.path().join("mode"), mode).unwrap();
            fs::write(
                &executable,
                r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
mode=$(cat "$dir/mode")
case " $* " in
  *stdin-only-fixture*|*' --show-passwords '*|*' --remove '*) exit 88 ;;
  *' --version '*) echo 1.14.5; exit 0 ;;
  *' auth '*)
    cat <<'EOF'
Credential kind: svn.simple
Authentication realm: <svn://unrelated:3690> Team
Username: wrong-host

Credential kind: svn.simple
Authentication realm: <svn://server:3690> Team extra
Username: wrong-realm

Credential kind: svn.simple
Authentication realm: <svn://SERVER:3690> Team
Password: auth-listing-fixture
Username: cached-user
EOF
    exit 0 ;;
  *' info '*)
    case " $* " in
      *' --force-interactive '*)
        case "$mode:$*" in
          deleted-other-realm:*' -- svn://server/repo') realm='Team extra' ;;
          *) realm='Team' ;;
        esac
        echo "Authentication realm: <svn://server:3690> $realm" >&2; exit 1 ;;
      *' --username '*|*' --password-from-stdin '*) exit 88 ;;
      *' --non-interactive --no-auth-cache '*) ;;
      *) exit 88 ;;
    esac
    echo info >> "$dir/probes"
    case "$mode:$*" in
      deleted*:*' -- svn://server/repo/leaf@')
        if [ -f "$dir/login" ]; then
          echo 'svn: E160013: Path not found' >&2; exit 1
        fi ;;
      deleted*:*' -- svn://server/repo')
        if [ -f "$dir/login" ]; then exit 0; fi ;;
    esac
    if [ "$mode" = public ] || { [ "$mode" = cached ] && [ -f "$dir/login" ]; }; then
      exit 0
    fi
    echo 'svn: E170001: Cannot read credentials' >&2
    exit 1 ;;
  *' ls '*' --password-from-stdin '*|*' delete '*' --password-from-stdin '*)
    IFS= read -r password
    [ "$password" = stdin-only-fixture ]
    if [ ! -f "$dir/login" ]; then
      case " $* " in
        *' --no-auth-cache '*) [ "$mode" = session ] ;;
        *' servers:global:store-auth-creds=yes '*) [ "$mode" != session ] ;;
        *) exit 88 ;;
      esac
    fi
    touch "$dir/login"
    exit 0 ;;
  *' ls '*|*' delete '*)
    echo 'svn: E170001: Authentication failed' >&2
    case "$mode" in
      cached|deleted*) ;;
      *) echo 'Authentication realm: <svn://server:3690> Team' >&2 ;;
    esac
    exit 1 ;;
  *) exit 88 ;;
esac
"#,
            )
            .unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            let mut runner = Runner::default();
            runner.executable = executable;
            let mut session = Session::default();
            let command = if mode.starts_with("deleted") {
                args(
                    &["delete", "-m", "test"],
                    ["svn://server/repo/leaf@".into()],
                )
            } else {
                args(&["ls"], ["svn://server/repo".into()])
            };
            let mut notices = Vec::new();
            let result = session.run(
                &mut runner,
                None,
                &command,
                (chinese, PromptMode::Interactive),
                |method, params| match method {
                    "winc/showInput" if params["password"] == false => {
                        assert_eq!(params["value"], "cached-user");
                        Ok(json!({"value":"fixture"}))
                    }
                    "winc/showInput" => {
                        assert_eq!(params["value"], "");
                        Ok(json!({"value":"stdin-only-fixture"}))
                    }
                    "winc/showPick" => {
                        let labels = if chinese {
                            ["由 SVN 记住", "仅本次会话使用"]
                        } else {
                            ["Remember using SVN", "Use for this session"]
                        };
                        assert_eq!(
                            params["items"],
                            json!(labels.map(|label| json!({"label":label})))
                        );
                        Ok(json!({"index":index}))
                    }
                    _ => panic!("unexpected prompt"),
                },
                |text| notices.push(text.to_owned()),
            );
            assert!(result.is_ok(), "{mode}: {:?}", runner.records);
            assert_eq!(session.login_generation(), 1, "{mode}");
            assert_eq!(
                notices,
                expected_notice
                    .map(|key| ui::localized_text(chinese, key))
                    .as_slice(),
                "{mode}"
            );

            if !mode.starts_with("deleted") {
                let result = session.run(
                    &mut runner,
                    None,
                    &command,
                    (chinese, PromptMode::Silent),
                    |_, _| panic!("unexpected prompt on reuse"),
                    |_| panic!("unexpected notice on reuse"),
                );
                assert!(result.is_ok(), "{mode}: {:?}", runner.records);
                assert_eq!(session.login_generation(), 1, "{mode}");
            }
            let probes = fs::read_to_string(dir.path().join("probes")).unwrap_or_default();
            assert_eq!(
                probes.lines().count(),
                match mode {
                    "session" => 0,
                    "cached" | "deleted" | "deleted-other-realm" => 1,
                    _ => 2,
                },
                "{mode}"
            );
            assert!(runner.records.iter().all(|entry| {
                !entry.contains("stdin-only-fixture") && !entry.contains("auth-listing-fixture")
            }));
        }
    }

    #[test]
    fn authentication_distinguishes_expired_grants_from_user_cancellation() {
        for error in [
            CallError {
                code: Some(-32004),
                message: "localized host error".into(),
            },
            "winc/showInput is only allowed once within 5 seconds after a click".into(),
            "winc/showPick 只在点击插件、运行动作或打开其页面之后的 5 秒内有效，且只能用一次"
                .into(),
        ] {
            assert!(matches!(AuthError::from(error), AuthError::Required));
        }
        let mut cancelled = |_, _| Ok(json!({"value":null}));
        assert!(matches!(
            prompt_input(
                &mut cancelled,
                "SVN username".into(),
                "Username",
                "Enter your SVN username",
                "",
                false
            ),
            Err(AuthError::Declined)
        ));
        assert!(matches!(
            AuthError::from(CallError { code: Some(-32008), message: "Another dialog is open".into() }),
            AuthError::Failed(message) if message == "Another dialog is open"
        ));
    }
}
