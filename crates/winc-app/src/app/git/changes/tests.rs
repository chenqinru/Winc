//! 行号栏改动标记的测试：按行范围取原文时保留各种换行符。

use super::*;

#[test]
fn lines_keep_their_endings() {
    let text = "a\nb\r\nc\rd";
    assert_eq!(lines_of(text, 0..1), "a\n");
    assert_eq!(lines_of(text, 1..3), "b\r\nc\r");
    assert_eq!(lines_of(text, 3..4), "d");
    assert_eq!(lines_of(text, 2..2), "");
    assert_eq!(lines_of(text, 0..9), text);
    assert_eq!(lines_of("a\n\nb", 1..3), "\nb");
    assert_eq!(lines_of("a\r\r\nb\n", 1..2), "\r\n");
    assert_eq!(lines_of("a\n", 1..2), "");
}

#[test]
fn plugin_marks_and_line_tail_text_suppress_git_inline_blame() {
    use winc_config::Config;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tracked.rs");
    std::fs::write(&path, "first\nsecond\n").unwrap();
    let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
    app.config.git_enabled = Some(true);
    app.config.plugins_enabled = Some(true);
    app.editor.workspace = Some(winc_editor::Workspace::open_later(dir.path()).unwrap());
    app.plugins = Some(Box::default());
    app.code_fake_documents("test.notes", &["rust"]);
    app.code_fake_start("test.notes", "test");
    app.open_path(&path);
    app.code_tick(std::time::Instant::now());
    let doc = app.editor.active().unwrap();
    let (id, revision) = (doc.id.0, doc.revision);
    assert!(app.active_inline_blame_key().is_some());

    let send = |app: &mut App, method, fields| {
        app.code_message("test.notes", &format!(
            r#"{{"method":"{method}","params":{{"document":{id},"revision":{revision},{fields}}}}}"#
        ));
    };
    send(
        &mut app,
        "winc/setDecorations",
        r#""items":[{"line":2,"text":"elsewhere"}]"#,
    );
    assert!(app.active_inline_blame_key().is_some());
    send(
        &mut app,
        "winc/setDecorations",
        r#""items":[{"line":1,"icon":"winc:check"}]"#,
    );
    assert!(app.active_inline_blame_key().is_some());
    send(
        &mut app,
        "winc/setDecorations",
        r#""items":[{"line":1,"text":"revision"}]"#,
    );
    assert!(app.active_inline_blame_key().is_none());

    send(&mut app, "winc/setDecorations", r#""items":[]"#);
    assert!(app.active_inline_blame_key().is_some());
    send(
        &mut app,
        "winc/setLineMarks",
        r#""marks":[],"baseline":{"title":"Base","text":""}"#,
    );
    assert!(app.active_inline_blame_key().is_none());
    app.code_fake_stop("test.notes");
    assert!(app.active_inline_blame_key().is_some());
}
