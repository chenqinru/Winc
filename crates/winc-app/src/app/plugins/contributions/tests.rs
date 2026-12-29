//! 检查跨平台的工具、命令和快捷键选择，以及命令条件的冲突判定。

use super::*;
use crate::app::CloseRequest;
use crate::app::terminal::{Dock, TermTab};

fn manifest(id: &str, entries: &str) -> InstalledPlugin {
    let text = r#"{"id":"ID","name":"ID","version":"1.0.0","winc":">=0.2.0",
        "permissions":["process"],"contributes":ENTRIES}"#
        .replace("ID", id)
        .replace("ENTRIES", entries);
    InstalledPlugin {
        folder: PathBuf::new(),
        raw_manifest: None,
        locales: Arc::default(),
        manifest: Plugin::parse(&text, winc_version::VERSION),
        assets: Arc::default(),
        development: false,
        bundled: false,
        overridden: false,
        duplicate: None,
        docs: Default::default(),
        reads: Arc::default(),
        install_stamp: 0,
    }
}

#[test]
fn platform_disjoint_entries_coexist_and_only_overlapping_entries_conflict() {
    let alpha = manifest(
        "alpha",
        r#"{
            "languageServers":[
                {"language":"rust","command":"rust-mac","platforms":["macos"]},
                {"language":"rust","command":"rust-linux","platforms":["linux"]},
                {"language":"rust","command":"rust-win","platforms":["windows"]}
            ],
            "formatters":[{"language":"rust","command":"format-mac","platforms":["macos"]}],
            "fixers":[{"language":"rust","command":"fix-linux","platforms":["linux"]}],
            "commands":[
                {"id":"open","title":"Open Linux","command":"open-linux","in":"terminal","platforms":["linux"]},
                {"id":"open","title":"Open Windows","command":"open-win","in":"terminal","platforms":["windows"]},
                {"id":"open","title":"Overlap","command":"overlap","in":"terminal","platforms":["windows"]}
            ],
            "keybindings":[
                {"key":"ctrl+alt+j","command":"alpha.open","platforms":["linux"]},
                {"key":"ctrl+alt+j","command":"alpha.open","platforms":["windows"]},
                {"key":"ctrl+alt+j","command":"alpha.open","platforms":["windows"]}
            ]
        }"#,
    );
    let beta = manifest(
        "beta",
        r#"{"formatters":[
            {"language":"rust","command":"format-win","platforms":["windows"]},
            {"language":"rust","command":"overlap","platforms":["macos"]}
        ]}"#,
    );
    let plugins = Plugins {
        catalog: Some(Arc::new(PluginCatalog {
            folder: PathBuf::new(),
            locale: crate::current_locale(),
            plugins: vec![alpha, beta],
            problem: None,
        })),
        on: vec![PluginStatus::On, PluginStatus::On],
        ..Plugins::default()
    };
    let mut state = State::default();
    for id in ["alpha", "beta"] {
        state.approve_plugin(id, "1.0.0", &[Permission::Process]);
    }
    let config = Config {
        plugins_enabled: Some(true),
        ..Default::default()
    };
    let (active, notes, _) =
        Contributions::collect(&plugins, &config, &state, Some(Platform::Windows));
    let format = |platform| active.tool(Task::Format, "rust", Some(platform));
    assert_eq!(
        format(Platform::Macos).map(|(cmd, _)| cmd.as_str()),
        Some("format-mac")
    );
    assert_eq!(
        format(Platform::Windows).map(|(cmd, _)| cmd.as_str()),
        Some("format-win")
    );
    assert!(format(Platform::Linux).is_none());
    for (platform, server) in [
        (Platform::Macos, "rust-mac"),
        (Platform::Linux, "rust-linux"),
        (Platform::Windows, "rust-win"),
    ] {
        let (commands, _) = tool_on(&active.lsp, "rust", Some(platform)).unwrap();
        assert_eq!(
            commands,
            &[winc_config::LspCommand::from(server.to_owned())]
        );
    }
    assert!(
        active
            .tool(Task::Fix, "rust", Some(Platform::Windows))
            .is_none()
    );
    assert!(
        active
            .tool(Task::Fix, "rust", Some(Platform::Linux))
            .is_some()
    );
    let indices = &active.command_ids["alpha.open"];
    assert_eq!(indices.len(), 2);
    for (index, platform) in indices.iter().zip([Platform::Linux, Platform::Windows]) {
        assert!(active.commands[*index].platforms.contains(platform));
    }
    let (stroke, second) = winc_keymap::parse_spec("ctrl+alt+j").unwrap();
    assert_eq!(
        active.shortcuts.has_key(stroke, second),
        Platform::LOCAL != Platform::Macos
    );
    assert_eq!(
        notes[0],
        [
            repeated("commands", "alpha.open"),
            conflict("keybindings", "ctrl+alt+j")
        ]
    );
    assert_eq!(notes[1], [conflict("formatters", "rust")]);
}

/// 其他插件的语言服务器代替官方插件的，两者都不报告冲突，官方插件的声明仍在表中，排在最后。
#[test]
fn a_plugin_server_replaces_the_official_one_without_a_conflict() {
    let plugins = Plugins {
        catalog: Some(Arc::new(PluginCatalog {
            folder: PathBuf::new(),
            locale: crate::current_locale(),
            plugins: vec![
                manifest(
                    "winc.python",
                    r#"{"languageServers":[{"language":"python","command":"official"}]}"#,
                ),
                manifest(
                    "other",
                    r#"{"languageServers":[
                        {"language":"python","command":"first"},
                        {"language":"python","command":"second"}
                    ]}"#,
                ),
            ],
            problem: None,
        })),
        on: vec![PluginStatus::On, PluginStatus::On],
        ..Plugins::default()
    };
    let mut state = State::default();
    for id in ["winc.python", "other"] {
        state.approve_plugin(id, "1.0.0", &[Permission::Process]);
    }
    let source = winc_config::PluginSource {
        url: "https://github.com/DEEIX-AI/winc-plugins".to_owned(),
        commit: "a".repeat(40),
        path: Some("plugins/python".to_owned()),
        registry: None,
    };
    state.record_plugin_source("winc.python", source);
    let config = Config {
        plugins_enabled: Some(true),
        ..Default::default()
    };
    let platform = Some(Platform::LOCAL);
    let (active, notes, _) = Contributions::collect(&plugins, &config, &state, platform);
    let (commands, _) = tool_on(&active.lsp, "python", platform).unwrap();
    let command = |line: &str| winc_config::LspCommand::from(line.to_owned());
    assert_eq!(commands, &[command("first"), command("second")]);
    let listed: Vec<_> = (active.servers.iter())
        .map(|server| (server.line.as_str(), server.official))
        .collect();
    assert_eq!(
        listed,
        [("first", false), ("second", false), ("official", true)]
    );
    assert!(notes.iter().all(Vec::is_empty));
}

#[test]
fn load_plugin_localization_rejects_symlinks_and_oversized_files() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("plugin");
    let outside = dir.path().join("secret.ftl");
    std::fs::create_dir(&plugin_dir).unwrap();
    std::fs::write(&outside, "hello = world\n").unwrap();

    #[cfg(unix)]
    {
        let link = plugin_dir.join("ext.ftl");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let loc = plugin::PluginLocalization {
            id: "xx-test".to_owned(),
            name: "Test".to_owned(),
            path: PathBuf::from("ext.ftl"),
        };
        assert!(load_plugin_localization(&plugin_dir, &loc).is_err());

        let loc_dir = plugin_dir.join("locales");
        std::fs::create_dir(&loc_dir).unwrap();
        std::os::unix::fs::symlink(&outside, loc_dir.join("leak.ftl")).unwrap();
        let loc = plugin::PluginLocalization {
            id: "xx-test".to_owned(),
            name: "Test".to_owned(),
            path: PathBuf::from("locales"),
        };
        assert!(load_plugin_localization(&plugin_dir, &loc).is_err());
    }

    let huge = plugin_dir.join("huge.ftl");
    std::fs::write(&huge, vec![b'a'; (MAX_LOCALIZATION_BYTES + 1) as usize]).unwrap();
    let loc = plugin::PluginLocalization {
        id: "xx-test".to_owned(),
        name: "Test".to_owned(),
        path: PathBuf::from("huge.ftl"),
    };
    assert!(load_plugin_localization(&plugin_dir, &loc).is_err());
}

fn bundled_svn_app(editor: winc_editor::Editor) -> App {
    bundled_code_app(
        editor,
        include_str!("../../../../../../extensions/winc-svn/plugin.json"),
    )
}

fn bundled_code_app(editor: winc_editor::Editor, raw: &str) -> App {
    let manifest = Plugin::parse(raw, winc_version::VERSION).unwrap();
    assert!(manifest.problems.is_empty(), "{:?}", manifest.problems);
    let mut installed = self::manifest(&manifest.id, "{}");
    installed.manifest = Ok(manifest);
    installed.bundled = true;

    let mut app = App::for_test(editor, Config::default());
    app.plugins = Some(Box::new(Plugins {
        catalog: Some(Arc::new(PluginCatalog {
            folder: PathBuf::new(),
            locale: crate::current_locale(),
            plugins: vec![installed],
            problem: None,
        })),
        ..Plugins::default()
    }));
    app.refresh_plugins();
    app
}

#[test]
fn scoped_context_menus_match_each_target_and_clear_when_the_plugin_stops() {
    use crate::app::input::context_menu::{MenuCommand, MenuEntry, MenuTarget};
    use crate::app::plugins::interface::{Conditions, PluginTarget};
    use winc_config::Json;

    let fixture = tempfile::tempdir().unwrap();
    let workspace = winc_config::files::canonicalize(fixture.path()).unwrap();
    let managed = workspace.join("checkout");
    let external = managed.join("external");
    let nested = external.join("registered");
    let unrelated = workspace.join("remotes");
    let git = workspace.join("git");
    let helper = workspace.join("test-helper.sh");
    let first = managed.join("first.txt");
    let second = managed.join("second.txt");
    for dir in [&nested, &unrelated, &git.join(".git")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    for file in [
        &helper,
        &first,
        &second,
        &external.join("excluded.txt"),
        &nested.join("included.txt"),
        &git.join("git.txt"),
    ] {
        std::fs::write(file, "fixture\n").unwrap();
    }
    let mut editor = winc_editor::Editor::default();
    editor.open_folder(&workspace).unwrap();
    let mut app = bundled_code_app(
        editor,
        r#"{
        "id":"acme.paths", "name":"Paths", "version":"1.0.0", "winc":">=0.2.0",
        "permissions":["process","commands"], "main":{"command":"worker"},
        "contributes":{
            "commands":[{"id":"batch","title":"Batch","command":"tool","args":["${files:paths}"],"in":"background"}],
            "menus":[
                {"title":"Manage","command":"main:acme.paths.manage","where":["file","folder","editor","tab"],"when":{"inScope":true}},
                {"command":"acme.paths.batch","where":["file","folder"],"when":{"inScope":true}}
            ]
        }
    }"#,
    );
    let count = |app: &App, target| {
        let mut items = Vec::new();
        app.add_plugin_menu(&target, &mut items);
        items
            .iter()
            .filter(|item| {
                matches!(
                    item,
                    MenuEntry::Item(MenuCommand::PluginContribution(_), true)
                )
            })
            .count()
    };
    let tree = |path: &Path| MenuTarget::Tree(Some(path.to_path_buf()));
    let plugin = "acme.paths";
    app.code_fake_start(plugin, "worker");
    assert_eq!(count(&app, tree(&first)), 0);
    let send = |app: &mut App, owner, roots: &[&Path], exclude: &[&Path]| {
        let paths = |paths: &[&Path]| {
            Json::Array(
                paths
                    .iter()
                    .map(|path| Json::String(path.to_string_lossy().into_owned()))
                    .collect(),
            )
        };
        let params = Json::object([("roots", paths(roots)), ("exclude", paths(exclude))]);
        app.code_message(
            owner,
            &format!(
                r#"{{"method":"winc/setScope","params":{}}}"#,
                params.compact()
            ),
        );
    };
    app.code_fake_start("other.plugin", "worker");
    send(&mut app, "other.plugin", &[&workspace], &[]);
    assert_eq!(count(&app, tree(&first)), 0);
    send(
        &mut app,
        plugin,
        &[&managed, &nested],
        &[&external, &nested],
    );
    for path in [&managed, &first, &nested, &nested.join("included.txt")] {
        assert!(count(&app, tree(path)) > 0, "{}", path.display());
    }
    for path in [
        &helper,
        &unrelated,
        &git.join("git.txt"),
        &external,
        &external.join("excluded.txt"),
    ] {
        assert_eq!(count(&app, tree(path)), 0, "{}", path.display());
    }

    let inside_tab = app.editor.open_tab(&first);
    let inside_doc = app.editor.documents[inside_tab].id;
    assert_eq!(count(&app, MenuTarget::Editor(inside_doc)), 1);
    assert_eq!(count(&app, MenuTarget::Tab(inside_doc)), 1);
    let outside_tab = app.editor.open_tab(&helper);
    let outside_doc = app.editor.documents[outside_tab].id;
    assert_eq!(count(&app, MenuTarget::Editor(outside_doc)), 0);
    assert_eq!(count(&app, MenuTarget::Tab(outside_doc)), 0);
    let outside = Conditions::new(
        &winc_config::plugin::When {
            in_scope: Some(false),
            ..Default::default()
        },
        plugin,
        true,
    );
    let input = app.interface_input(PluginTarget::File(&first), Some(Platform::LOCAL));
    assert!(!outside.matches(&input));
    assert!(outside.matches(&input.without_file()));

    let ws = app.editor.workspace.as_mut().unwrap();
    ws.toggle(ws.row_of(&managed).unwrap());
    ws.select(ws.row_of(&first));
    ws.toggle_selected(ws.row_of(&second).unwrap());
    assert_eq!(count(&app, tree(&first)), 1);
    let ws = app.editor.workspace.as_mut().unwrap();
    ws.toggle_selected(ws.row_of(&helper).unwrap());
    assert_eq!(count(&app, tree(&first)), 0);
    app.editor.workspace.as_mut().unwrap().select(None);

    app.code_message(
        plugin,
        r#"{"method":"winc/setScope","params":{"roots":["relative"]}}"#,
    );
    assert!(count(&app, tree(&first)) > 0);
    app.code_fake_stop(plugin);
    assert_eq!(count(&app, tree(&first)), 0);
    app.code_fake_start(plugin, "worker");
    assert_eq!(count(&app, tree(&first)), 0);
    send(&mut app, plugin, &[&managed], &[]);
    assert!(count(&app, tree(&first)) > 0);
    send(&mut app, plugin, &[], &[]);
    assert_eq!(count(&app, tree(&first)), 0);
}

#[test]
fn bundled_code_plugin_uses_its_declared_grants_without_user_approval() {
    let mut app = bundled_svn_app(winc_editor::Editor::default());
    assert!(app.contributions().unwrap().code.contains_key("winc.svn"));
    assert_eq!(app.sidebar_view_count(), winc_layout::BASE_VIEWS.len() + 1);
    app.set_plugin_page_visible("different.plugin", "changes", false);
    assert_eq!(app.sidebar_view_count(), winc_layout::BASE_VIEWS.len() + 1);
    app.set_plugin_page_visible("winc.svn", "changes", false);
    assert_eq!(app.sidebar_view_count(), winc_layout::BASE_VIEWS.len());
    assert!(app.plugin_at(0).unwrap().approval().is_none());
}

#[test]
fn hiding_docked_pages_closes_the_tabs_without_stealing_editor_focus() {
    let mut editor = winc_editor::Editor::default();
    editor.new_untitled();
    let mut app = bundled_svn_app(editor);
    let document = app.editor.active().unwrap().id;
    app.show_plugin_dock_page("winc.svn", "history");
    let history = app.selected_dock_page().unwrap();
    app.show_plugin_dock_page("winc.svn", "output");
    let output = app.selected_dock_page().unwrap();
    assert_ne!(history, output);
    app.set_focus(Focus::Editor);

    app.set_plugin_page_visible("different.plugin", "output", false);
    app.set_plugin_page_visible("winc.svn", "output", true);
    assert_eq!(app.selected_dock_page(), Some(output));

    app.set_plugin_page_visible("winc.svn", "output", false);
    assert!(app.plugin_page(output).is_none());
    assert_eq!(app.dock_page_tabs().collect::<Vec<_>>(), [history]);
    assert_eq!(app.selected_dock_page(), Some(history));
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.active().unwrap().id, document);

    app.set_plugin_page_visible("winc.svn", "history", false);
    assert!(app.plugin_page(history).is_none());
    assert_eq!(app.dock_page_tabs().next(), None);
    assert_eq!(app.selected_dock_page(), None);
    assert!(
        !app.terminal
            .dock_visible(crate::app::terminal::Dock::Primary)
    );
    assert_eq!(app.focus, Focus::Editor);
    assert_eq!(app.editor.active().unwrap().id, document);
}

#[test]
fn hiding_an_editor_plugin_page_only_closes_matching_tabs() {
    let mut editor = winc_editor::Editor::default();
    editor.open_untitled_with("file.txt", "ordinary editor");
    let mut app = bundled_svn_app(editor);
    let document = app.editor.active().unwrap().id;
    let other = app
        .open_plugin_page("different.plugin", "history-tab", "Other")
        .unwrap()
        .0;
    let history = app
        .open_plugin_page("winc.svn", "history-tab", "SVN Log")
        .unwrap()
        .0;
    app.show_plugin_dock_page("winc.svn", "output");
    let output = app.selected_dock_page().unwrap();
    app.activate_tab(app.editor.index_of(document).unwrap());

    app.set_plugin_page_visible("winc.svn", "history-tab", true);
    assert!(app.plugin_page(history).is_some());
    app.set_plugin_page_visible("winc.svn", "history-tab", false);
    assert!(app.plugin_page(history).is_none());
    assert!(app.editor.index_of(history).is_none());
    assert!(app.plugin_page(other).is_some());
    assert_eq!(app.shown_dock_page(), Some(output));
    assert_eq!(app.editor.active().unwrap().id, document);
    assert_eq!(app.focus, Focus::Editor);
}

#[test]
fn find_searches_the_files_tree_in_an_editor_plugin_tab() {
    let mut editor = winc_editor::Editor::default();
    editor.open_untitled_with("file.txt", "ordinary editor");
    let mut app = bundled_svn_app(editor);
    let document = app.editor.active().unwrap().id;
    let history = app
        .open_plugin_page("winc.svn", "history-tab", "SVN Log")
        .unwrap()
        .0;
    app.code_fake_start("winc.svn", "test");
    app.code_message("winc.svn", r#"{"method":"winc/render","params":{"page":"history-tab","nodes":[
        {"type":"tree","id":"log-entries","items":[{"id":"1","text":"Initial revision"}]},
        {"type":"tree","id":"log-changes","searchable":true,"items":[{"id":"file","text":"file.txt"}]}
    ]}}"#);
    assert_eq!(app.focus, Focus::Editor);
    assert!(app.run_action(winc_keymap::Action::Find));
    let page = app.plugin_page(history).unwrap();
    assert!(!page.view.trees["log-entries"].search_open);
    assert!(page.view.trees["log-changes"].search_open);
    assert!(!app.bars.find.open);

    app.activate_tab(app.editor.index_of(document).unwrap());
    assert!(app.run_action(winc_keymap::Action::Find));
    assert!(app.bars.find.open);
}

fn workspace_switch_with_svn_history() -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("old");
    let target = dir.path().join("new");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&target).unwrap();
    let mut app = bundled_svn_app(winc_editor::Editor::default());
    app.config.terminal_enabled = Some(true);
    app.open_folder_now(&source);
    app.show_plugin_dock_page("winc.svn", "history");
    assert!(app.shown_dock_page().is_some());
    assert!(app.terminal.dock_visible(Dock::Primary));
    let target = winc_config::files::canonicalize(&target).unwrap();
    (app, dir, target)
}

#[test]
fn switching_workspace_from_a_plugin_dock_does_not_open_a_terminal() {
    for page_shown in [true, false] {
        let (mut app, _dir, target) = workspace_switch_with_svn_history();
        if !page_shown {
            app.select_dock_page(None);
            assert!(app.shown_dock_page().is_none());
        }
        assert!(app.dock_page_tabs().next().is_some());
        assert!(!app.terminal.dock_has_tabs(Dock::Primary));
        app.request_close(CloseRequest::Switch(target.clone()));
        assert_eq!(app.editor.root(), Some(target.as_path()));
        assert!(!app.terminal.dock_visible(Dock::Primary));
        assert!(!app.terminal.dock_has_tabs(Dock::Primary));

        app.set_plugin_page_visible("winc.svn", "history", false);
        assert!(app.dock_page_tabs().next().is_none());
        assert!(!app.terminal.dock_visible(Dock::Primary));
    }
}

#[test]
fn switching_workspace_from_a_terminal_keeps_the_terminal_open() {
    let (mut app, _dir, target) = workspace_switch_with_svn_history();
    let tab = TermTab::new(1, app.terminal_size());
    app.terminal.tabs.push(tab);
    app.focus_terminal_dock(Dock::Primary);
    assert!(app.shown_dock_page().is_none());
    assert!(app.dock_page_tabs().next().is_some());
    assert!(app.terminal.dock_has_tabs(Dock::Primary));

    app.request_close(CloseRequest::Switch(target.clone()));
    assert_eq!(app.editor.root(), Some(target.as_path()));
    assert!(app.terminal.dock_visible(Dock::Primary));
    assert!(app.terminal.dock_has_tabs(Dock::Primary));
    app.set_plugin_page_visible("winc.svn", "history", false);
    assert!(app.terminal.dock_visible(Dock::Primary));
}

#[test]
fn terminal_session_keeps_tabs_but_saves_the_dock_as_closed_behind_a_plugin_page() {
    let (mut app, _dir, _) = workspace_switch_with_svn_history();
    let cwd = app.editor.root().unwrap().to_path_buf();
    let mut tab = TermTab::new(1, app.terminal_size());
    tab.cwd = cwd.as_os_str().as_encoded_bytes().to_vec();
    app.terminal.tabs.push(tab);

    let saved = app.terminal_session_with_tabs(&[]).unwrap();
    assert_eq!(saved.tabs, [cwd]);
    assert!(!saved.open);

    app.focus_terminal_dock(Dock::Primary);
    let saved = app.terminal_session_with_tabs(&[]).unwrap();
    assert!(saved.open);
}

fn svn_tree(docked: bool) -> (App, winc_editor::DocumentId, &'static str) {
    let mut app = bundled_svn_app(winc_editor::Editor::default());
    app.code_fake_start("winc.svn", "test");
    let (page, tree, doc) = if docked {
        app.show_plugin_dock_page("winc.svn", "history");
        ("history", "log-changes", app.shown_dock_page().unwrap())
    } else {
        let view = app
            .plugins
            .as_ref()
            .unwrap()
            .pages
            .view_of("winc.svn", "changes")
            .unwrap();
        app.show_plugin_view(view);
        ("changes", "changes-tree", app.shown_sidebar_page().unwrap())
    };
    let render = r#"{"method":"winc/render","params":{"page":"PAGE","nodes":[
        {"type":"input","id":"log-filter"},
        {"type":"tree","id":"log-entries","multiSelect":true,"items":[
            {"id":"r3","text":"r3 · legacy refactor"},{"id":"r2","text":"r2 · config"},{"id":"r1","text":"r1 · init"}]},
        {"type":"tree","id":"TREE","searchable":true,"items":[
            {"id":"first","text":"Client.ts"},{"id":"second","text":"client.test.ts"}]},
        {"type":"tree","id":"other","items":[{"id":"another","text":"other"}]}]}}"#
        .replace("PAGE", page)
        .replace("TREE", tree);
    app.code_message("winc.svn", &render);
    (app, doc, tree)
}

#[test]
fn status_icon_draws_inside_the_item_and_adds_to_its_hit_width() {
    use crate::app::StatusItem;
    use crate::app::plugins::pages::IconPixels;
    use crate::app::snapshot::OffscreenRenderer;
    use cpui_render::Renderer;
    use std::time::{Duration, Instant};

    let mut app = bundled_svn_app(winc_editor::Editor::default());
    app.code_fake_start("winc.svn", "test");
    let mut renderer = Renderer::offscreen(1280.0, 820.0, 1.0, app.palette.frame_bg)
        .unwrap()
        .with_threads(1);
    renderer.set_font_system(app.frame.fonts.clone());
    app.frame.renderer = Some(OffscreenRenderer::unpooled(renderer));
    app.measure_fonts();
    let hit = |app: &App| {
        app.hits
            .status
            .iter()
            .copied()
            .find(|(_, item)| matches!(item, StatusItem::Plugin(_)))
            .unwrap()
    };
    let text = "trunk · working copy";
    app.code_message(
        "winc.svn",
        &format!(r#"{{"method":"winc/setStatus","params":{{"id":"svn","text":"{text}"}}}}"#),
    );
    app.paint_now();
    let (plain, item) = hit(&app);

    app.code_message("winc.svn", &format!(
        r#"{{"method":"winc/setStatus","params":{{"id":"svn","text":"{text}","icon":"winc:git-branch"}}}}"#
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    let (_, _, icon) = app.code_status_items(false).next().unwrap();
    let icon = icon.unwrap();
    while !matches!(
        icon.coloured(&app, 12, app.palette.text_muted),
        IconPixels::Ready(_)
    ) {
        assert!(Instant::now() < deadline, "status icon did not rasterize");
        std::thread::sleep(Duration::from_millis(5));
    }
    app.paint_now();
    let (with_icon, same_item) = hit(&app);
    assert_eq!(item, same_item);
    assert!((with_icon.w - plain.w - 17.0).abs() < 0.01);
    assert!((with_icon.right() - plain.right()).abs() < 0.01);
    let snapshot = app.frame.renderer.as_ref().unwrap().snapshot().unwrap();
    // The old left edge is now where the label starts. This strip only contains the icon.
    let y = (with_icon.y + with_icon.h / 2.0).round() as usize;
    let scan = &snapshot.pixels[y * snapshot.width as usize + with_icon.x.ceil() as usize
        ..y * snapshot.width as usize + plain.x.floor() as usize];
    assert!(
        scan.iter().any(|&pixel| pixel != scan[0]),
        "missing icon pixels"
    );
}

#[test]
fn full_plugin_columns_fill_the_painted_area_and_report_their_width() {
    use crate::app::plugins::code::CodePage;
    use crate::app::plugins::pages::{PageState, PageWidth};
    use crate::app::snapshot::OffscreenRenderer;
    use cpui_render::Renderer;
    use std::time::{Duration, Instant};
    use winc_config::Json;

    let plugin = "fixture.width";
    let mut app = App::for_test(winc_editor::Editor::default(), Config::default());
    app.plugins = Some(Box::default());
    app.code_fake_plugin(plugin).unwrap().pages = [("editor", false), ("dock", true)]
        .map(|(id, dock)| CodePage {
            id: id.into(),
            title: id.into(),
            opens: Vec::new(),
            preview: None,
            sidebar: false,
            section: false,
            panel: false,
            dock,
            icon: None,
        })
        .into();
    let mut renderer = Renderer::offscreen(2200.0, 840.0, 1.0, app.palette.frame_bg)
        .unwrap()
        .with_threads(1);
    renderer.set_font_system(app.frame.fonts.clone());
    app.frame.renderer = Some(OffscreenRenderer::unpooled(renderer));
    app.measure_fonts();
    let doc = app.show_code_page(plugin, "editor", None).unwrap().0;
    app.show_plugin_dock_page(plugin, "dock");
    let dock = app.shown_dock_page().unwrap();
    app.relayout();
    app.code_fake_start(plugin, "test");

    let render = |app: &mut App, page, mode: &str| {
        let nodes = r#"[
            {"type":"box","direction":"row","gap":6,"children":[
                {"type":"box","id":"left","maxHeight":160,"children":[
                    {"type":"tree","id":"rows","items":[{"id":"left-row","text":"Revision"}]}]},
                {"type":"box","id":"right","maxHeight":160,"children":[
                    {"type":"tree","id":"details","items":[{"id":"right-row","text":"File"}]}]}
            ]}
        ]"#;
        app.code_message(plugin, &format!(
            r#"{{"method":"winc/render","params":{{"page":"{page}","width":"{mode}","nodes":{nodes}}}}}"#
        ));
    };
    let update = |app: &mut App, mode: &str| {
        app.code_message(plugin, &format!(
            r#"{{"method":"winc/update","params":{{"page":"editor","id":"rows"{mode},"node":{{"type":"tree","items":[{{"id":"left-row","text":"Revision"}}]}}}}}}"#
        ));
    };
    let mode = |app: &App| match &app.plugin_page(doc).unwrap().state {
        PageState::Ready(tree) => tree.width,
        _ => panic!("plugin page has not rendered"),
    };
    render(&mut app, "editor", "unknown");
    assert_eq!(mode(&app), PageWidth::Standard);
    update(&mut app, r#","width":"wide""#);
    assert_eq!(mode(&app), PageWidth::Wide);
    update(&mut app, r#","width":"full""#);
    assert_eq!(mode(&app), PageWidth::Full);
    update(&mut app, r#","width":"wide""#);
    update(&mut app, "");
    assert_eq!(mode(&app), PageWidth::Full);
    render(&mut app, "editor", "wide");
    assert_eq!(mode(&app), PageWidth::Wide);

    let now = Instant::now();
    app.code_tick(now);
    app.code_fake_sent(plugin);
    render(&mut app, "editor", "full");
    render(&mut app, "dock", "full");
    app.code_tick(now + Duration::from_millis(110));
    app.paint_now();
    let resized: Vec<_> = app
        .code_fake_sent(plugin)
        .iter()
        .filter_map(|message| Json::parse(message))
        .filter(|message| message.get("method").and_then(Json::as_str) == Some("winc/pageResized"))
        .collect();
    for (doc, name, padding) in [(doc, "editor", 32.0), (dock, "dock", 8.0)] {
        let area = app.page_area(doc);
        let expected = (area.w - 2.0 * padding).floor();
        assert!(expected > 1200.0);
        assert!(
            resized.iter().any(|frame| {
                let params = frame.get("params").unwrap();
                params.get("page").and_then(Json::as_str) == Some(name)
                    && params.get("width").and_then(Json::as_number) == Some(f64::from(expected))
            }),
            "{name}: {resized:?}"
        );
        let hit = |id: &str| {
            app.hits
                .plugin_page
                .iter()
                .find(|(_, hit)| hit.doc == doc && &*hit.id == id)
                .unwrap()
                .0
        };
        let (list, detail) = (hit("rows"), hit("details"));
        assert!((list.x - area.x - padding).abs() <= 1.0, "{name}: {list:?}");
        assert!(
            (area.right() - detail.right() - padding).abs() <= 2.0,
            "{name}: {detail:?}"
        );
        assert!(
            (list.w - detail.w).abs() <= 1.0,
            "{name}: {list:?} {detail:?}"
        );
    }
}

#[test]
fn picker_blink_rebuilds_hits_for_a_visible_plugin_sidebar() {
    use crate::app::Hover;
    use crate::app::lifecycle::damage::FrameDamage;
    use crate::app::plugins::page_input::HitKind;
    use crate::app::snapshot::OffscreenRenderer;
    use cpui_render::Renderer;

    let (mut app, doc, tree) = svn_tree(false);
    let mut renderer = Renderer::offscreen(1280.0, 820.0, 1.0, app.palette.frame_bg)
        .unwrap()
        .with_threads(1);
    renderer.set_font_system(app.frame.fonts.clone());
    app.frame.renderer = Some(OffscreenRenderer::unpooled(renderer));
    app.measure_fonts();
    app.window.focused = true;
    app.panels.sidebar.motion = None;
    app.open_palette();
    app.paint_now();

    assert_eq!(app.focus, Focus::Picker);
    assert!(app.page_visible(doc));
    assert!(app.has_recorded_blink_rects());
    let (index, (rect, _)) = app
        .hits
        .plugin_page
        .iter()
        .enumerate()
        .find(|(_, (_, hit))| {
            hit.doc == doc && &*hit.id == tree && matches!(hit.kind, HitKind::TreeRow(_))
        })
        .unwrap();
    let mouse = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    app.pointer.mouse = mouse;
    let hover = app.hover_at(mouse.0, mouse.1);
    assert_eq!(hover, Hover::PluginPage(index));
    app.pointer.hover = hover;
    app.request_redraw();
    app.paint_now();
    let row = app.page_tree_row(index, mouse).unwrap();
    let hits = app.hits.plugin_page.len();
    let items = app.hits.page_items.len();

    for visible in [false, true] {
        // Simulate a back buffer that missed a full frame and needs the sidebar redrawn.
        app.frame.renderer.as_mut().unwrap().invalidate();
        app.frame.dirty = false;
        app.blink.visible = visible;
        app.request_blink_redraw();
        assert_eq!(app.frame.incremental.damage, FrameDamage::Blink);
        app.paint_now();

        assert!(!app.last_frame_was_partial());
        assert_eq!(app.hits.plugin_page.len(), hits);
        assert_eq!(app.hits.page_items.len(), items);
        assert_eq!(app.pointer.hover, hover);
        assert_eq!(app.hover_at(mouse.0, mouse.1), hover);
        assert_eq!(app.page_tree_row(index, mouse), Some(row.clone()));
    }
}

fn wait_svn_diff(app: &mut App, request: i32) -> winc_config::Json {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        app.code_wake("winc.svn");
        let response = app
            .code_fake_sent("winc.svn")
            .iter()
            .filter_map(|body| winc_config::Json::parse(body))
            .find(|body| {
                body.get("id").and_then(winc_config::Json::as_number) == Some(f64::from(request))
            });
        if let Some(response) = response {
            return response;
        }
        assert!(Instant::now() < deadline, "winc/showDiff did not reply");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn typing_on_the_svn_sidebar_uses_the_first_tree_without_a_focused_node() {
    let (mut app, doc, tree) = svn_tree(false);
    let page = app.plugin_page(doc).unwrap();
    assert!(page.focus.is_none());
    assert_eq!(app.page_tree_target(), Some((doc, tree)));
    assert!(app.page_tree_text("CLIENT"));
    let page = app.plugin_page(doc).unwrap();
    assert_eq!(page.focus.as_deref(), Some(tree));
    let state = &page.view.trees[tree];
    assert_eq!(state.selected().map(AsRef::as_ref), Some("first"));
    let item = &page.item_tree(tree).unwrap().items[0];
    assert_eq!(
        state.search_ranges(0, item).0,
        std::slice::from_ref(&(0..6))
    );
}

#[test]
fn plugin_diff_keeps_tree_focus_on_open_and_replacement() {
    use winit::keyboard::{Key, NamedKey};

    for docked in [false, true] {
        let (mut app, doc, tree) = svn_tree(docked);
        let focus = app.focus;
        app.press_tree_row(&(doc, tree.into(), "first".into()));
        assert!(app.page_tree_text("client"));
        let mut tab = None;
        for request in [1, 2] {
            let message = r#"{"id":REQUEST,"method":"winc/showDiff","params":{
                "id":"selected-change","title":"Client.ts",
                "left":{"text":"old"},"right":{"text":"new"}}}"#
                .replace("REQUEST", &request.to_string());
            app.code_message("winc.svn", &message);
            let result = wait_svn_diff(&mut app, request);
            let current = app.editor.active().unwrap();
            assert!(current.diff.is_some(), "{result:?}");
            assert_eq!(
                result
                    .get("result")
                    .and_then(|result| result.get("tab"))
                    .and_then(winc_config::Json::as_number),
                Some(current.id.0 as f64),
                "{result:?}"
            );
            assert_eq!(*tab.get_or_insert(current.id), current.id);
            assert_eq!(app.focus, focus);
            assert_eq!(app.page_tree_target(), Some((doc, tree)));
            assert_eq!(
                app.plugin_page(doc).unwrap().view.trees[tree].search,
                "client"
            );
        }
        assert!(app.page_tree_search_key(&Key::Named(NamedKey::ArrowDown)));
        assert_eq!(
            app.plugin_page(doc).unwrap().view.trees[tree]
                .selected()
                .map(AsRef::as_ref),
            Some("second")
        );
        assert!(app.page_tree_text("."));
        assert!(app.page_tree_search_key(&Key::Named(NamedKey::ArrowUp)));
        assert_eq!(
            app.plugin_page(doc).unwrap().view.trees[tree].search,
            "client."
        );
    }
}

#[test]
fn find_shortcut_opens_an_empty_tree_capsule_and_escape_closes_it() {
    use crate::app::snapshot::{OffscreenRenderer, paint_once};
    use cpui_render::Renderer;
    use winit::keyboard::{Key, NamedKey};

    let (mut app, doc, tree) = svn_tree(false);
    let mut renderer = Renderer::offscreen(640.0, 480.0, 1.0, app.palette.frame_bg)
        .unwrap()
        .with_threads(1);
    renderer.set_font_system(app.frame.fonts.clone());
    app.frame.renderer = Some(OffscreenRenderer::unpooled(renderer));
    app.measure_fonts();
    let shortcut = if cfg!(target_os = "macos") {
        "cmd+f"
    } else {
        "ctrl+f"
    };
    let (stroke, _) = winc_keymap::parse_spec(shortcut).unwrap();
    assert!(app.on_shortcut(stroke));
    let state = &app.plugin_page(doc).unwrap().view.trees[tree];
    assert!(state.search_open && state.search.is_empty());
    paint_once(&mut app);
    assert!(app.ime.cursor.unwrap().w > 1.0);
    assert!(app.page_tree_search_key(&Key::Named(NamedKey::Escape)));
    assert!(!app.plugin_page(doc).unwrap().view.trees[tree].search_open);
    paint_once(&mut app);
    assert_eq!(app.ime.cursor.unwrap().w, 1.0);
    assert!(app.on_shortcut(stroke));
    app.set_focus(Focus::Editor);
    assert!(!app.plugin_page(doc).unwrap().view.trees[tree].search_open);
}

#[test]
fn history_search_routes_to_file_details_without_stealing_revision_navigation() {
    use crate::app::snapshot::{OffscreenRenderer, paint_once};
    use cpui_render::Renderer;
    use winit::keyboard::{Key, ModifiersState, NamedKey};

    let (mut app, doc, files) = svn_tree(true);
    let revisions = "log-entries";
    let press = |app: &mut App, key| {
        let key = Key::Named(key);
        if !app.page_tree_search_key(&key) {
            app.page_key_in(doc, &key);
        }
    };
    app.press_tree_row(&(doc, revisions.into(), "r3".into()));
    press(&mut app, NamedKey::ArrowDown);
    press(&mut app, NamedKey::Enter);
    let sent = app.code_fake_sent("winc.svn");
    assert!(sent.iter().any(|message| {
        message.contains("winc/click")
            && message.contains(r#""id":"log-entries""#)
            && message.contains(r#""item":"r2""#)
    }));
    app.pointer.modifiers = ModifiersState::SHIFT;
    press(&mut app, NamedKey::ArrowDown);
    app.pointer.modifiers = ModifiersState::empty();
    let page = app.plugin_page(doc).unwrap();
    let left = page.item_tree(revisions).unwrap();
    assert!(!left.searchable);
    assert!(page.view.trees[revisions].marks(&left.items[1]));
    assert!(page.view.trees[revisions].marks(&left.items[2]));

    let mut renderer = Renderer::offscreen(900.0, 640.0, 1.0, app.palette.frame_bg)
        .unwrap()
        .with_threads(1);
    renderer.set_font_system(app.frame.fonts.clone());
    app.frame.renderer = Some(OffscreenRenderer::unpooled(renderer));
    app.measure_fonts();
    assert!(app.page_tree_text("CLIENT"));
    paint_once(&mut app);
    assert!(app.ime.cursor.unwrap().w > 1.0);
    let page = app.plugin_page(doc).unwrap();
    assert_eq!(page.focus.as_deref(), Some(revisions));
    assert!(!page.view.trees[revisions].search_open);
    let right = page.item_tree(files).unwrap();
    assert_eq!(
        page.view.trees[files].search_ranges(0, &right.items[0]).0,
        std::slice::from_ref(&(0..6))
    );
    press(&mut app, NamedKey::ArrowDown);
    press(&mut app, NamedKey::Enter);
    let sent = app.code_fake_sent("winc.svn");
    assert!(sent.iter().any(|message| {
        message.contains("winc/click")
            && message.contains(r#""id":"log-changes""#)
            && message.contains(r#""item":"second""#)
    }));
    app.code_message(
        "winc.svn",
        r#"{"id":3,"method":"winc/showDiff","params":{
        "title":"client.test.ts","left":{"text":"old"},"right":{"text":"new"}}}"#,
    );
    let reply = wait_svn_diff(&mut app, 3);
    assert!(reply.get("error").is_none(), "{reply:?}");
    assert!(app.editor.active().unwrap().diff.is_some());
    assert_eq!(app.focus, Focus::DockPage);

    press(&mut app, NamedKey::Escape);
    press(&mut app, NamedKey::ArrowUp);
    let page = app.plugin_page(doc).unwrap();
    assert_eq!(page.focus.as_deref(), Some(revisions));
    assert_eq!(
        page.view.trees[revisions].selected().unwrap().as_ref(),
        "r2"
    );
    assert!(!page.view.trees[files].search_open);
    let shortcut = if cfg!(target_os = "macos") {
        "cmd+f"
    } else {
        "ctrl+f"
    };
    let (stroke, _) = winc_keymap::parse_spec(shortcut).unwrap();
    assert!(app.on_shortcut(stroke));
    assert!(app.plugin_page(doc).unwrap().view.trees[files].search_open);
    press(&mut app, NamedKey::ArrowUp);
    assert_eq!(
        app.plugin_page(doc).unwrap().view.trees[revisions]
            .selected()
            .unwrap()
            .as_ref(),
        "r2"
    );
    press(&mut app, NamedKey::Escape);
    app.focus_page_field(doc, "log-filter".into());
    assert_eq!(app.page_tree_target(), None);
    assert!(!app.page_tree_text("client"));
}
