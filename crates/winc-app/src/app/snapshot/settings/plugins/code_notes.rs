//! 代码插件报告的问题、机密设置、文件变化通知和项目列表的权限，以及窗口之间的消息。

use std::time::Instant;

use super::*;

fn message(id: Option<f64>, method: &str, params: &str) -> String {
    let id = id.map_or(String::new(), |id| format!(r#""id":{id},"#));
    format!(r#"{{"jsonrpc":"2.0",{id}"method":"{method}","params":{params}}}"#)
}

/// 打开四行的 `notes.rs`，插件 `acme.a` 跟踪它。
fn app_with_document(dir: &Path) -> App {
    let mut app = app_with(dir, false);
    app.config.plugins_enabled = Some(true);
    app.receive_plugins(Some(Arc::new(PluginCatalog::load(
        dir.join("plugins"),
        &[],
        || true,
    ))));
    app.code_fake_documents("acme.a", &["rust"]);
    app.code_fake_start("acme.a", "test");
    let path = dir.join("notes.rs");
    winc_backend::fs::write(&path, b"// a\n// b\n// c\n// d\n").unwrap();
    app.open_path(&path);
    app.code_tick(Instant::now());
    app.code_fake_sent("acme.a");
    app
}

#[test]
fn muted_line_decoration_displays_its_tooltip_and_revision_menu() {
    use crate::app::input::context_menu::MenuTarget;

    let dir = sample_folder("settings-plugin-muted-decoration");
    let mut app = app_with_document(&dir);
    let doc = app.editor.active().unwrap();
    let params = format!(
        r#"{{"document":{},"revision":{},"items":[{{"line":2,"id":"svn-r7","text":"Lin · r7 · 2026-12-28","tooltip":"Lin · r7\n2026-12-28","color":"muted","menu":[{{"id":"log","title":"Show SVN revision"}}]}}]}}"#,
        doc.id.0, doc.revision,
    );
    app.code_message("acme.a", &message(None, "winc/setDecorations", &params));
    let shown = app.plugin_notes(app.editor.active().unwrap());
    let note = shown.on(1).next().expect("muted note on line 2");
    assert_eq!(&*note.note.text, "Lin · r7 · 2026-12-28");
    assert_eq!(
        note.note.color.unwrap().of(&app.palette),
        app.palette.text_muted
    );
    let key = note.key;
    assert!(app.plugin_note_clickable(key));

    let (x, y) = app.mouse();
    app.hits
        .plugin_notes
        .push((cpui_render::Rect::new(x - 1.0, y - 1.0, 20.0, 12.0), key));
    assert_eq!(app.plugin_note_tip(key).unwrap().1, "Lin · r7\n2026-12-28");
    assert!(app.plugin_note_clicked(key));
    let MenuTarget::PluginNotes(menu) = app.overlays.context_menu.as_ref().unwrap().target.clone()
    else {
        panic!("expected the decoration menu");
    };
    app.plugin_note_chosen(&menu, 0);
    let clicked = app
        .code_fake_sent("acme.a")
        .into_iter()
        .filter_map(|body| Json::parse(&body))
        .find(|frame| frame.get("method").and_then(Json::as_str) == Some("winc/decorationClicked"))
        .unwrap();
    let params = clicked.get("params").unwrap();
    assert_eq!(params.get("id").and_then(Json::as_str), Some("svn-r7"));
    assert_eq!(params.get("item").and_then(Json::as_str), Some("log"));
    delete_for_test(&dir).unwrap();
}

#[test]
fn plugin_baseline_drives_native_changes_and_is_tied_to_its_provider() {
    use crate::app::git::changes::{ChangeTarget, mark_x};

    let dir = sample_folder("settings-plugin-line-baseline");
    let mut app = app_with_document(&dir);
    app.config.git_enabled = Some(false);
    app.relayout();
    let doc = app.editor.active().unwrap();
    let (id, revision) = (doc.id, doc.revision);
    let base = "// origin\n// b\n// c\n// previous\n";
    let update = |app: &mut App, baseline: Option<Json>| {
        let revision = app.editor.document(id).unwrap().revision;
        let mut fields = vec![
            ("document", Json::Number(id.0 as f64)),
            ("revision", Json::Number(revision as f64)),
            ("marks", Json::Array(vec![])),
        ];
        if let Some(baseline) = baseline {
            fields.push(("baseline", baseline));
        }
        app.code_message(
            "acme.a",
            &message(None, "winc/setLineMarks", &Json::object(fields).compact()),
        );
    };
    let baseline = Json::object([
        ("text", Json::String(base.into())),
        ("title", Json::String("Tracked version".into())),
    ]);
    update(&mut app, Some(baseline.clone()));
    let serial = app.plugin_line_baseline(id).unwrap().serial;
    update(&mut app, None);
    update(&mut app, Some(baseline.clone()));
    assert_eq!(app.plugin_line_baseline(id).unwrap().serial, serial);
    assert!(app.has_plugin_line_marks(id));

    let current = app.editor.active.unwrap();
    app.update_line_changes(current);
    let hunks = app.change_hunks(id);
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunks[1].new, 3..4);
    let layout = app.layout;
    let x = mark_x(layout.gutter, app.line_numbers_shown());
    let y = layout.text.y + app.fonts.line_height * 0.5;
    assert!(app.click_change_mark(x, y));
    let preview = app.change_preview().unwrap();
    assert_eq!(
        preview.lines[0].chars.iter().collect::<String>(),
        "// origin"
    );
    assert!(!preview.lines[0].words.is_empty());
    app.press_change(ChangeTarget::Next);
    assert_eq!(app.git.changes.popup.unwrap().hunk, 1);
    app.press_change(ChangeTarget::Revert);
    let source = app.editor.document(id).unwrap();
    assert_eq!(
        source.text().rope().unwrap().to_string(),
        "// a\n// b\n// c\n// previous\n"
    );
    assert!(source.revision > revision);
    app.run(winc_editor::Command::Undo);
    let original = "// a\n// b\n// c\n// d\n";
    assert_eq!(
        app.editor
            .document(id)
            .unwrap()
            .text()
            .rope()
            .unwrap()
            .to_string(),
        original
    );
    app.open_change_popup(0);
    app.press_change(ChangeTarget::ShowDiff);
    let diff = app.editor.active().unwrap().diff.as_ref().unwrap();
    assert_eq!(diff.old.title, "Tracked version");
    assert_eq!(diff.old.text.to_string(), base);
    assert_eq!(diff.new.text.to_string(), original);

    app.editor.active = Some(current);
    app.code_tick(Instant::now());
    app.open_change_popup(0);
    assert!(app.git.changes.popup.is_some());
    update(&mut app, Some(Json::Null));
    assert!(app.plugin_line_baseline(id).is_none());
    assert!(app.change_hunks(id).is_empty());
    assert!(app.git.changes.popup.is_none());
    update(&mut app, Some(baseline));
    app.update_line_changes(current);
    assert_eq!(app.change_hunks(id).len(), 2);
    app.open_change_popup(0);
    app.stop_code_plugins();
    assert!(app.plugin_line_baseline(id).is_none());
    assert!(app.change_hunks(id).is_empty());
    assert!(app.git.changes.popup.is_none());
    delete_for_test(&dir).unwrap();
}

/// 不能报告工作区以外文件的问题。进程停止后，它报告的问题从打开的文档和问题列表中去掉。
#[test]
fn reported_problems_end_with_the_process() {
    let dir = sample_folder("settings-plugin-problems");
    let mut app = app_with_document(&dir);
    app.code_fake_grants("acme.a", &[]);
    let doc = app.editor.active().unwrap();
    let path = Json::String(doc.path.as_ref().unwrap().to_string_lossy().into_owned());
    let params = format!(
        r#"{{"files":[{{"path":{},"items":[{{"start":{{"line":2,"column":1}},"message":"no"}}]}}]}}"#,
        path.compact()
    );
    app.code_message("acme.a", &message(None, "winc/setDiagnostics", &params));
    let shown = |app: &App| {
        let doc = app.editor.active().unwrap();
        (
            doc.diagnostics(0..4).count(),
            app.code_problem_items().count(),
        )
    };
    assert_eq!(shown(&app), (1, 1));
    let in_workspace = Json::String(dir.join("other.rs").to_string_lossy().into_owned());
    let in_workspace_params = format!(
        r#"{{"files":[{{"path":{},"items":[{{"start":{{"line":1,"column":1}},"message":"ok"}}]}}]}}"#,
        in_workspace.compact()
    );
    app.code_message(
        "acme.a",
        &message(None, "winc/setDiagnostics", &in_workspace_params),
    );
    assert_eq!(shown(&app), (1, 2));
    let outside = dir.join("../outside-secret.rs");
    let outside_json = Json::String(outside.to_string_lossy().into_owned());
    let outside_params = format!(
        r#"{{"files":[{{"path":{},"items":[{{"start":{{"line":1,"column":1}},"message":"no"}}]}}]}}"#,
        outside_json.compact()
    );
    app.code_message(
        "acme.a",
        &message(None, "winc/setDiagnostics", &outside_params),
    );
    assert_eq!(shown(&app), (1, 2));
    app.code_fake_stop("acme.a");
    assert_eq!(shown(&app), (0, 0));
    delete_for_test(&dir).unwrap();
}

/// 清单没有声明的机密设置不能读取，没有读取文件的权限时不能得知文件变化。
#[test]
fn secrets_and_file_changes_need_their_grants() {
    let dir = sample_folder("settings-plugin-grants");
    let mut app = app_with_document(&dir);
    app.code_fake_grants("acme.a", &[]);
    app.code_fake_sent("acme.a");
    app.code_message(
        "acme.a",
        &message(Some(1.0), "winc/getSecret", r#"{"key":"token"}"#),
    );
    let watch = message(Some(2.0), "winc/watchFiles", r#"{"patterns":["*"]}"#);
    app.code_message("acme.a", &watch);
    app.code_tick(Instant::now());
    app.code_files_changed(false, &[dir.join("notes.rs")], None);
    let sent = app.code_fake_sent("acme.a");
    let refused = sent.iter().filter(|body| body.contains("-32010")).count();
    assert_eq!(refused, 2, "{sent:?}");
    assert!(
        !sent.iter().any(|body| body.contains("winc/filesChanged")),
        "{sent:?}"
    );
    delete_for_test(&dir).unwrap();
}

/// 项目列表须有 `projects` 权限，获准后不需要文件权限就能打开其中的项目，其他目录仍不能打开。
#[test]
fn listed_projects_open_without_file_access() {
    use winc_config::plugin::Permission;
    let dir = sample_folder("settings-plugin-projects");
    let other = sample_folder("settings-plugin-projects-other");
    let hidden = sample_folder("settings-plugin-projects-hidden");
    let mut app = app_with_document(&dir);
    app.state.remember(&other);
    let error = |app: &mut App| {
        let sent = app.code_fake_sent("acme.a");
        let reply = Json::parse(sent.last().unwrap()).unwrap();
        let error = reply.get("error").and_then(|error| error.get("code"));
        (reply.clone(), error.cloned())
    };
    let list = message(Some(1.0), "winc/getProjects", r#"{"watch":true}"#);
    app.code_message("acme.a", &list);
    assert_eq!(error(&mut app).1, Some(Json::Number(-32010.0)));

    app.code_fake_grants("acme.a", &[Permission::Projects]);
    app.code_message("acme.a", &list);
    let reply = error(&mut app).0;
    let listed = reply
        .get("result")
        .and_then(|r| r.get("projects")?.as_array())
        .is_some_and(|list| {
            list.iter()
                .filter_map(|item| item.get("path")?.as_str())
                .any(|path| winc_editor::same_folder(Path::new(path), &other))
        });
    assert!(listed, "{}", reply.compact());

    let open = |app: &mut App, folder: &Path| {
        let params = Json::object([("path", Json::String(folder.to_str().unwrap().into()))]);
        let body = message(Some(2.0), "winc/openFolder", &params.compact());
        app.code_message("acme.a", &body);
    };
    open(&mut app, &other);
    assert_eq!(error(&mut app).1, Some(Json::Number(-32004.0)));
    app.code_interacted("acme.a");
    open(&mut app, &hidden);
    assert_eq!(error(&mut app).1, Some(Json::Number(-32010.0)));

    app.state.set_recent_pinned(&other, true);
    app.code_tick(Instant::now() + std::time::Duration::from_secs(1));
    let sent = app.code_fake_sent("acme.a").join("");
    assert!(sent.contains("winc/projectsChanged"), "{sent}");
    app.code_interacted("acme.a");
    open(&mut app, &other);
    assert!(
        app.editor
            .root()
            .is_some_and(|root| winc_editor::same_folder(root, &other))
    );
    for dir in [dir, other, hidden] {
        delete_for_test(&dir).unwrap();
    }
}

/// 消息只送到其他窗口中同一插件的进程，指定窗口时只送到那个窗口。
#[test]
fn plugin_messages_reach_the_same_plugin_in_other_windows() {
    let dirs = ["a", "b", "c"].map(|n| sample_folder(&format!("settings-plugin-messages-{n}")));
    let mut winc = crate::winc::Winc::new(None, None);
    let keys = [0, 1, 2].map(|i| winc.add_detached(app_with_document(&dirs[i])));
    winc.app(keys[2]).code_fake_start("acme.b", "test");
    let mut post = |params: &str| {
        let body = message(None, "winc/postMessage", params);
        winc.app(keys[0]).code_message("acme.a", &body);
        winc.settle_for_test();
        let other = winc.app(keys[2]).code_fake_sent("acme.b");
        assert!(!other.join("").contains("winc/message"));
        keys.map(|key| {
            let sent = winc.app(key).code_fake_sent("acme.a").join("");
            sent.contains(r#"{"window":0,"message":{"state":"running"}}"#)
        })
    };
    assert_eq!(
        post(r#"{"message":{"state":"running"}}"#),
        [false, true, true]
    );
    let one = r#"{"window":1,"message":{"state":"running"}}"#;
    assert_eq!(post(one), [false, true, false]);
    for dir in dirs {
        delete_for_test(&dir).unwrap();
    }
}
