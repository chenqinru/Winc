//! 插件页面上树形列表的操作，规则与文件树相同：按下即选中，松开时展开或收起有子项的行，方向键
//! 移动选中的行。选中和展开由 Winc 立即显示，再以 `winc/change` 和 `winc/click` 告知插件。

use winc_config::Json;
use winc_theme::TREE_ROW;
use winit::keyboard::ModifiersState;

use super::super::pages::{ItemTree, PluginPage, TreeState};
use super::*;

/// 树形列表中的一项：所在页面、列表的标识和项的标识。
pub(crate) type PageItem = (DocumentId, Arc<str>, Arc<str>);

enum SearchKey<'a> {
    Open,
    Text(&'a str),
    Backspace,
    Escape,
    Step(bool),
    Activate,
    Check,
}

impl App {
    /// 页面 `doc` 上标识为 `id` 的列表和它的状态。
    fn page_tree(&self, doc: DocumentId, id: &str) -> Option<(ItemTree, &TreeState)> {
        let page = self.plugin_page(doc)?;
        Some((page.item_tree(id)?.clone(), page.view.trees.get(id)?))
    }

    /// 本帧第 `index` 个命中范围为列表的一行时，返回它所示的项。按下和松开据此核对是否为同一项。
    pub(crate) fn page_tree_row(&self, index: usize, at: (f32, f32)) -> Option<PageItem> {
        let (_, hit) = self.page_hit_at(index, at)?;
        let HitKind::TreeRow(at) = hit.kind else {
            return None;
        };
        let (item, _, _) = self.hits.page_items.get(at)?;
        Some((hit.doc, hit.id, Arc::clone(item)))
    }

    /// 命中范围 `hit` 所在的行没有完整显示时，返回完整的名称和说明。`at` 是本帧各行中的序号。
    pub(super) fn tree_row_tip(&self, hit: &PageHit, at: usize) -> Option<Arc<str>> {
        let (item, _, _) = self.hits.page_items.get(at).filter(|(_, cut, _)| *cut)?;
        let tree = self.plugin_page(hit.doc)?.item_tree(&hit.id)?;
        let item = &tree.items[tree.find(item)?];
        Some(match item.detail.is_empty() {
            true => Arc::from(&*item.text),
            false => Arc::from(format!("{}\n{}", item.text, item.detail)),
        })
    }

    /// 在列表的一行 `row` 上按下：立即选中，键盘焦点移到列表。松开时才算点击。
    pub(in crate::app) fn press_tree_row(&mut self, row: &PageItem) {
        let (doc, id, item) = row;
        let Some((tree, _)) = self.page_tree(*doc, id) else {
            return;
        };
        let Some(at) = tree.find(item).filter(|_| self.page_visible(*doc)) else {
            return;
        };
        self.page_interaction(Some(*doc));
        self.leave_page_field(*doc);
        if self.preview_page() == Some(*doc) {
            self.focus_preview(true);
        }
        self.set_focus(self.page_home_focus(*doc));
        if let Some(page) = self.plugin_page_mut(*doc) {
            page.focus = Some(id.to_string());
            page.view.selection = None;
        }
        self.select_tree_item(*doc, id, &tree, at, self.pointer.modifiers);
        self.report_page_focus();
    }

    /// 点击了页面 `doc` 的列表 `id` 中的项 `item`，或在它上面按了回车：选中它，展开或收起它的
    /// 子项，然后通知插件。内容中已没有这一项时不做什么。
    pub(super) fn click_tree_item(&mut self, doc: DocumentId, id: &str, item: &str) {
        let Some((tree, _)) = self.page_tree(doc, id) else {
            return;
        };
        let Some(at) = tree.find(item) else {
            return;
        };
        let item = &tree.items[at];
        if !tree.multi_select {
            self.select_tree_item(doc, id, &tree, at, ModifiersState::empty());
        }
        if item.expandable {
            self.toggle_tree_item(doc, id, &tree, at);
        }
        let (id, item) = (id.to_owned(), item.id.to_string());
        self.send_page_event(doc, PageEvent::ClickItem { id, item });
    }

    pub(super) fn check_tree_item(&mut self, doc: DocumentId, id: &str, item: &str) {
        let Some((tree, _)) = self.page_tree(doc, id) else {
            return;
        };
        let Some(checked) = tree.find(item).and_then(|at| tree.items[at].checked) else {
            return;
        };
        self.send_page_event(
            doc,
            PageEvent::CheckItem {
                id: id.into(),
                item: item.into(),
                checked: !checked,
            },
        );
    }

    pub(in crate::app) fn page_tree_menu_target(
        &self,
        at: (f32, f32),
    ) -> Option<crate::app::input::context_menu::MenuTarget> {
        let Hover::PluginPage(index) = self.hover_at(at.0, at.1) else {
            return None;
        };
        let row = self.page_tree_row(index, at)?;
        let (tree, _) = self.page_tree(row.0, &row.1)?;
        let actions = &tree.items[tree.find(&row.2)?].menu;
        (!actions.is_empty())
            .then(|| crate::app::input::context_menu::MenuTarget::PageTree(row, actions.clone()))
    }

    pub(in crate::app) fn choose_page_tree_action(
        &mut self,
        (doc, id, item): PageItem,
        action: &str,
    ) {
        if self.page_visible(doc) {
            self.send_page_event(
                doc,
                PageEvent::TreeAction {
                    id: id.to_string(),
                    item: item.to_string(),
                    action: action.into(),
                },
            );
        }
    }

    /// 选中 `tree` 中的第 `at` 项。选中项改变时告知插件。
    fn select_tree_item(
        &mut self,
        doc: DocumentId,
        id: &str,
        tree: &ItemTree,
        at: usize,
        modifiers: ModifiersState,
    ) {
        let Some(page) = self.plugin_page_mut(doc) else {
            return;
        };
        let plugin = (!page.detached()).then(|| page.plugin.clone());
        let Some(state) = page.view.trees.get_mut(id) else {
            return;
        };
        let change = if tree.multi_select {
            state.select_items(tree, at, modifiers).map(|ids| {
                (
                    "selectedItems",
                    Json::Array(ids.iter().map(|id| Json::String(id.to_string())).collect()),
                )
            })
        } else {
            state
                .select(tree, at)
                .then(|| ("selected", Json::String(tree.items[at].id.to_string())))
        };
        if let Some((property, value)) = change {
            self.queue_tree_selection(doc, Arc::from(id), property, value);
            if let Some(plugin) = plugin {
                self.code_interacted(&plugin);
            }
        }
        self.request_redraw();
    }

    /// 把节点 `id` 的选中项 `value` 留待以 `winc/change` 合并发送，属性为 `selected`。
    pub(super) fn queue_page_selection(&mut self, doc: DocumentId, id: Arc<str>, value: Json) {
        self.queue_tree_selection(doc, id, "selected", value);
    }

    fn queue_tree_selection(
        &mut self,
        doc: DocumentId,
        id: Arc<str>,
        property: &'static str,
        value: Json,
    ) {
        let Some(plugins) = self.plugins.as_mut() else {
            return;
        };
        let persistent = plugins
            .pages
            .get(doc)
            .is_some_and(|page| page.editing.persists(&id, false));
        plugins.pages.queue_change(doc, id, property, value);
        if persistent {
            if let Some(page) = plugins.pages.get_mut(doc) {
                page.local_revision += 1;
            }
            self.page_modified(doc);
        }
    }

    /// 切换 `tree` 中第 `at` 项的展开状态并告知插件。
    fn toggle_tree_item(&mut self, doc: DocumentId, id: &str, tree: &ItemTree, at: usize) {
        let item = &tree.items[at];
        let Some(page) = self.plugin_page_mut(doc) else {
            return;
        };
        let Some(state) = page.view.trees.get_mut(id) else {
            return;
        };
        let open = state.toggle(item);
        page.view.revision += 1;
        let (id, item) = (id.to_owned(), item.id.to_string());
        self.send_page_event(doc, PageEvent::Expand { id, item, open });
        self.request_redraw();
    }

    /// 展开页面 `doc` 的列表 `id` 中选中项的各级上级，使它显示出来。
    pub(in crate::app::plugins) fn open_to_tree_selection(&mut self, doc: DocumentId, id: &str) {
        let Some((tree, state)) = self.page_tree(doc, id) else {
            return;
        };
        let parent = |at: usize| tree.items[at].parent.map(|at| at as usize);
        let selected = state.selected().and_then(|item| tree.find(item));
        let closed: Vec<usize> = std::iter::successors(selected.and_then(parent), |&at| parent(at))
            .filter(|&at| !state.is_open(&tree.items[at]))
            .collect();
        for at in closed {
            self.toggle_tree_item(doc, id, &tree, at);
        }
    }

    /// 键盘是否可以操作页面中的树，包含当前聚焦的树和键入查找的树。
    pub(in crate::app) fn page_tree_focused(&self) -> bool {
        self.keyboard_tree_page().is_some_and(|page| {
            page.focus
                .as_deref()
                .is_some_and(|id| page.item_tree(id).is_some())
                || page.searchable_tree().is_some()
        })
    }

    fn keyboard_tree_page(&self) -> Option<&PluginPage> {
        if self.focus == Focus::PageField {
            return None;
        }
        self.plugin_page(self.page_with_keyboard()?)
    }

    /// 键入查找及输入法提交的目标，可以和普通导航所在的树不同。
    pub(in crate::app) fn page_tree_target(&self) -> Option<(DocumentId, &str)> {
        let page = self.keyboard_tree_page()?;
        Some((page.doc, page.searchable_tree()?))
    }

    /// 页面或查找目标改变时结束旧树的查询。
    pub(in crate::app) fn settle_page_tree_search(&mut self) {
        let Some(plugins) = &self.plugins else { return };
        if !plugins
            .pages
            .iter()
            .any(|page| page.view.trees.values().any(|state| state.search_open))
        {
            return;
        }
        let target = self
            .page_tree_target()
            .map(|(doc, id)| (doc, id.to_owned()));
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let mut changed = false;
        for page in plugins.pages.iter_mut() {
            for (id, state) in &mut page.view.trees {
                if !target
                    .as_ref()
                    .is_some_and(|(doc, key)| *doc == page.doc && key == &**id)
                {
                    changed |= state.clear_search();
                }
            }
        }
        if changed {
            self.request_redraw();
        }
    }

    pub(in crate::app) fn open_page_tree_search(&mut self) -> bool {
        let Some((doc, id)) = self.page_tree_target() else {
            return false;
        };
        let id = id.to_owned();
        self.tree_search_input(doc, &id, SearchKey::Open)
    }

    pub(in crate::app) fn page_tree_text(&mut self, text: &str) -> bool {
        let Some((doc, id)) = self.page_tree_target() else {
            return false;
        };
        let id = id.to_owned();
        self.tree_search_input(doc, &id, SearchKey::Text(text))
    }

    pub(in crate::app) fn page_tree_search_key(&mut self, key: &Key) -> bool {
        let Some((doc, id)) = self.page_tree_target() else {
            return false;
        };
        let key = match key {
            Key::Named(NamedKey::Backspace) => SearchKey::Backspace,
            Key::Named(NamedKey::Escape) => SearchKey::Escape,
            Key::Named(NamedKey::ArrowUp) => SearchKey::Step(false),
            Key::Named(NamedKey::ArrowDown) => SearchKey::Step(true),
            Key::Named(NamedKey::Enter) => SearchKey::Activate,
            Key::Named(NamedKey::Space) => SearchKey::Check,
            Key::Character(text) if text == " " => SearchKey::Check,
            _ => return false,
        };
        let id = id.to_owned();
        self.tree_search_input(doc, &id, key)
    }

    fn tree_search_input(&mut self, doc: DocumentId, id: &str, key: SearchKey<'_>) -> bool {
        let Some((tree, state)) = self.page_tree(doc, id) else {
            return false;
        };
        let allowed = state.search_open || matches!(key, SearchKey::Open | SearchKey::Text(_));
        if !allowed {
            return false;
        }
        self.page_interaction(Some(doc));
        self.set_page_keyboard(true);
        let Some(page) = self.plugin_page_mut(doc) else {
            return false;
        };
        let Some(state) = page.view.trees.get_mut(id) else {
            return false;
        };
        let revision = state.revision;
        if let SearchKey::Text(text) = key
            && !state.search_text(&tree, text)
        {
            return false;
        }
        let new_focus = page.focus.is_none();
        if new_focus {
            page.focus = Some(id.to_owned());
        }
        let at = match key {
            SearchKey::Open => {
                state.search_open = true;
                None
            }
            SearchKey::Text(_) => state.first_match(),
            SearchKey::Backspace => {
                state.search_backspace(&tree);
                state.first_match()
            }
            SearchKey::Escape => {
                state.clear_search();
                None
            }
            SearchKey::Step(down) => state.step_match(&tree, down),
            SearchKey::Activate | SearchKey::Check => {
                let (current, _) = state.search_position(&tree);
                if let Some(item) = current.and_then(|_| state.selected()) {
                    let item = Arc::clone(item);
                    if matches!(key, SearchKey::Activate) {
                        self.click_tree_item(doc, id, &item);
                    } else if tree
                        .find(&item)
                        .is_some_and(|at| tree.items[at].checked.is_some())
                    {
                        self.check_tree_item(doc, id, &item);
                    }
                    self.reveal_page_focus(doc, id);
                }
                return true;
            }
        };
        if let Some(at) = at {
            state.open_search_path(&tree, at);
        }
        if revision != state.revision {
            page.view.revision += 1;
        }
        if let Some(at) = at {
            self.select_tree_item(doc, id, &tree, at, ModifiersState::empty());
        }
        if at.is_some() || new_focus || matches!(key, SearchKey::Open) {
            self.reveal_page_focus(doc, id);
        }
        if new_focus {
            self.report_page_focus();
        }
        self.request_redraw();
        true
    }

    /// 键盘焦点在页面 `doc` 的树形列表上时处理按键 `key`，返回是否已处理。
    ///
    /// `↑` `↓` 移动选中的行，`Home` `End` 选中第一行、最后一行，`PageUp` `PageDown` 翻一屏。
    /// `→` 展开或进入第一个子项，`←` 收起或回到上级。回车和空格等于点击。列表为空时不处理。
    pub(super) fn tree_key(&mut self, doc: DocumentId, key: &Key, space: bool) -> bool {
        let Some(id) = self.plugin_page(doc).and_then(|page| page.focus.clone()) else {
            return false;
        };
        let Some((tree, state)) = self.page_tree(doc, &id) else {
            return false;
        };
        let rows = state.shown(&tree);
        let Some(last) = rows.len().checked_sub(1) else {
            return false;
        };
        let current = state.row(&tree, &rows);
        let row = current.unwrap_or(0);
        let at = rows[row] as usize;
        let item = &tree.items[at];
        let open = state.is_open(item);
        // 翻一屏移动的行数为可见整行数减一，翻页后原来的最后一行仍然可见。
        let page = ((state.view_h / TREE_ROW).floor() as usize)
            .saturating_sub(1)
            .max(1);

        let next = match key {
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown) if current.is_none() => 0,
            Key::Named(NamedKey::ArrowUp) => row.saturating_sub(1),
            Key::Named(NamedKey::ArrowDown) => (row + 1).min(last),
            Key::Named(NamedKey::PageUp) => row.saturating_sub(page),
            Key::Named(NamedKey::PageDown) => (row + page).min(last),
            Key::Named(NamedKey::Home) => 0,
            Key::Named(NamedKey::End) => last,
            Key::Named(NamedKey::ArrowRight) if open => (row + 1).min(last),
            Key::Named(NamedKey::ArrowLeft) if !open => {
                let parent = item
                    .parent
                    .and_then(|at| rows.iter().position(|&r| r == at));
                parent.unwrap_or(row)
            }
            Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight) => {
                if item.expandable {
                    let page = self.plugin_page(doc).filter(|page| !page.detached());
                    if let Some(plugin) = page.map(|page| page.plugin.clone()) {
                        self.code_interacted(&plugin);
                    }
                    self.toggle_tree_item(doc, &id, &tree, at);
                    self.reveal_page_focus(doc, &id);
                }
                return true;
            }
            _ if space || *key == Key::Named(NamedKey::Enter) => {
                if current.is_some() {
                    if space && item.checked.is_some() {
                        self.check_tree_item(doc, &id, &item.id);
                    } else {
                        self.click_tree_item(doc, &id, &item.id);
                    }
                    self.reveal_page_focus(doc, &id);
                }
                return true;
            }
            _ => return false,
        };
        if current != Some(next) {
            let modifiers = if matches!(key, Key::Named(NamedKey::ArrowUp | NamedKey::ArrowDown)) {
                self.pointer.modifiers & ModifiersState::SHIFT
            } else {
                ModifiersState::empty()
            };
            self.select_tree_item(doc, &id, &tree, rows[next] as usize, modifiers);
        }
        self.reveal_page_focus(doc, &id);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::event::Ime;

    const PLUGIN: &str = "acme.tree";

    fn fixture() -> (App, DocumentId) {
        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        app.plugins = Some(Box::default());
        app.code_fake_start(PLUGIN, "test");
        let (doc, _) = app.open_page_tab(PLUGIN, "list", None, "Tree").unwrap();
        app.code_message(
            PLUGIN,
            r#"{"method":"winc/render","params":{"page":"list","nodes":[
                {"type":"tree","id":"files","multiSelect":true,"searchable":true,"items":[
                    {"id":"dir","text":"src","items":[
                        {"id":"a","text":"Client.ts","detail":"文件","checked":false},
                        {"id":"b","text":"client.test.ts","checked":false}]},
                    {"id":"c","text":"other.ts","checked":true}]},
                {"type":"tree","id":"other","searchable":true,"items":[{"id":"dir","text":"src"}]}]}}"#,
        );
        app.press_tree_row(&(doc, "files".into(), "c".into()));
        app.code_fake_sent(PLUGIN);
        (app, doc)
    }

    fn state(app: &App, doc: DocumentId) -> &TreeState {
        &app.plugin_page(doc).unwrap().view.trees["files"]
    }

    #[test]
    fn search_keys_wrap_activate_and_preserve_checkbox_and_multi_selection() {
        let (mut app, doc) = fixture();
        let key = |app: &mut App, key| app.page_tree_search_key(&Key::Named(key));
        let selected = |app: &App| state(app, doc).selected().unwrap().to_string();
        assert!(app.page_tree_text("CLIENT"));
        assert_eq!(selected(&app), "a");
        assert!(matches!(
            &app.plugin_page(doc).unwrap().view.reveal,
            Some(Reveal::Node(id)) if id == "files"
        ));
        assert!(key(&mut app, NamedKey::ArrowUp));
        assert_eq!(selected(&app), "b");
        assert!(key(&mut app, NamedKey::ArrowDown));
        assert_eq!(selected(&app), "a");
        assert!(key(&mut app, NamedKey::ArrowDown));
        assert_eq!(selected(&app), "b");
        assert!(key(&mut app, NamedKey::Enter));
        assert!(key(&mut app, NamedKey::Space));
        assert_eq!(state(&app, doc).search, "CLIENT");
        assert!(key(&mut app, NamedKey::Backspace));
        assert_eq!(state(&app, doc).search, "CLIEN");
        assert_eq!(selected(&app), "a");
        assert!(key(&mut app, NamedKey::ArrowDown));
        assert!(key(&mut app, NamedKey::Escape));
        assert_eq!(selected(&app), "b");
        assert!(state(&app, doc).search.is_empty());
        assert!(!key(&mut app, NamedKey::Space));
        app.page_key_in(doc, &Key::Named(NamedKey::Space));
        app.pointer.modifiers = ModifiersState::SHIFT;
        app.page_key_in(doc, &Key::Named(NamedKey::ArrowUp));
        let (tree, state) = app.page_tree(doc, "files").unwrap();
        assert!(state.marks(&tree.items[1]) && state.marks(&tree.items[2]));
        assert_eq!(tree.items[2].checked, Some(false));
        app.flush_page_inputs();
        let messages = app.code_fake_sent(PLUGIN);
        assert!(
            messages
                .iter()
                .any(|message| message.contains("selectedItems"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("winc/click") && message.contains(r#""item":"b""#))
        );
        assert_eq!(
            messages
                .iter()
                .filter(|message| message.contains(r#""property":"checked""#)
                    && message.contains(r#""value":true"#)
                    && message.contains(r#""item":"b""#))
                .count(),
            2
        );
    }

    #[test]
    fn search_commits_ime_text_and_clears_on_tree_or_page_focus_change() {
        let (mut app, doc) = fixture();
        assert!(app.takes_text());
        app.on_ime(Ime::Preedit("wenjian".into(), None));
        assert!(state(&app, doc).search.is_empty());
        app.on_ime(Ime::Preedit(String::new(), None));
        app.on_ime(Ime::Commit("文件".into()));
        assert_eq!(state(&app, doc).search, "文件");
        assert_eq!(state(&app, doc).selected().unwrap().as_ref(), "a");
        for expected in ["文", ""] {
            assert!(app.page_tree_search_key(&Key::Named(NamedKey::Backspace)));
            assert_eq!(state(&app, doc).search, expected);
        }
        assert_eq!(state(&app, doc).selected().unwrap().as_ref(), "a");
        assert!(app.page_tree_text("no match"));
        assert!(app.page_tree_search_key(&Key::Named(NamedKey::Enter)));
        let sent = app.code_fake_sent(PLUGIN);
        assert!(!sent.iter().any(|message| message.contains("winc/click")));
        app.on_ime(Ime::Preedit("late".into(), None));
        app.press_tree_row(&(doc, "other".into(), "dir".into()));
        app.settle_focus();
        assert!(state(&app, doc).search.is_empty());
        app.on_ime(Ime::Commit("迟到".into()));
        assert!(
            app.plugin_page(doc).unwrap().view.trees["other"]
                .search
                .is_empty()
        );
        assert!(app.page_tree_text("s"));
        app.open_page_tab(PLUGIN, "next", None, "Next").unwrap();
        assert!(
            app.plugin_page(doc).unwrap().view.trees["other"]
                .search
                .is_empty()
        );
    }

    #[test]
    fn ime_is_disabled_when_the_focused_page_only_has_a_non_searchable_tree() {
        let (mut app, doc) = fixture();
        assert!(app.takes_text());
        app.code_message(
            PLUGIN,
            r#"{"method":"winc/render","params":{"page":"list","nodes":[
                {"type":"tree","id":"files","items":[{"id":"c","text":"other.ts"}]}]}}"#,
        );
        app.press_tree_row(&(doc, "files".into(), "c".into()));
        assert!(app.page_tree_focused());
        assert_eq!(app.page_tree_target(), None);
        assert!(!app.takes_text());
    }

    #[test]
    fn search_paints_highlights_and_capsule_without_adding_a_row() {
        use crate::app::snapshot::{OffscreenRenderer, paint_once};
        use cpui_render::Renderer;

        let (mut app, _) = fixture();
        let mut renderer = Renderer::offscreen(420.0, 320.0, 1.0, app.palette.frame_bg)
            .unwrap()
            .with_threads(1);
        renderer.set_font_system(app.frame.fonts.clone());
        app.frame.renderer = Some(OffscreenRenderer::unpooled(renderer));
        app.measure_fonts();
        assert!(app.page_tree_text("client"));
        paint_once(&mut app);
        assert!(app.ime.cursor.unwrap().w > 1.0);

        let row = |app: &App| {
            app.hits
                .plugin_page
                .iter()
                .find_map(|(rect, hit)| {
                    let HitKind::TreeRow(at) = hit.kind else {
                        return None;
                    };
                    (app.hits.page_items[at].0.as_ref() == "a").then_some(*rect)
                })
                .unwrap()
        };
        let scan = |app: &App| {
            let image = app.frame.renderer.as_ref().unwrap().snapshot().unwrap();
            let row = row(app);
            let from = (row.y + 5.0) as usize * image.width as usize + row.x as usize;
            image.pixels[from..from + row.w as usize].to_vec()
        };
        let highlighted = scan(&app);
        let bounds = row(&app);
        assert!(app.page_tree_search_key(&Key::Named(NamedKey::Escape)));
        paint_once(&mut app);
        assert_eq!(app.ime.cursor.unwrap().w, 1.0);
        assert_eq!(row(&app), bounds);
        assert_ne!(scan(&app), highlighted);
    }
}
