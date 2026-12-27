//! `tree` 节点：插件给出的树形列表，以及它在一个标签中的展开和选中状态。
//!
//! 各项按显示顺序平铺在一个数组中，每项记录其下各级子项的结尾，收起时整段跳过。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use winit::keyboard::ModifiersState;

use super::super::code::FileMark;
use super::{ButtonImage, NodeKind, PageState, PluginPage};

/// 一个页面中各树形列表合计最多的项数。
pub(crate) const MAX_TREE_ITEMS: usize = 10_000;
/// 树形列表的各项最多嵌套的层数。
pub(crate) const MAX_TREE_DEPTH: usize = 32;
/// 插件在这段时间内给出刚告知它的选中项时，视为对通知的回应，不移回选中。
const ECHO: Duration = Duration::from_secs(1);

/// 名称之前的图标。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ItemIcon {
    /// 文件名对应的类型图标。
    File(Box<str>),
    /// 文件树的目录图标，随展开状态开合。
    Folder,
    /// 内置图标或插件的 SVG，值为在 [`ItemTree::icons`] 中的序号。
    Image(u16),
}

/// 树行上下文菜单的一个动作。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TreeMenuItem {
    pub id: Box<str>,
    pub title: Box<str>,
    pub icon: Option<Box<str>>,
    pub disabled: bool,
}

/// 树形列表中的一项。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct TreeItem {
    /// 在所属列表中唯一的标识，随事件发回插件。
    pub id: Arc<str>,
    /// 名称。
    pub text: Box<str>,
    /// 名称之后的淡色说明，没有时为空串。
    pub detail: Box<str>,
    /// 名称之前的图标。
    pub icon: Option<ItemIcon>,
    /// 右端的状态标记，名称随之着色。
    pub mark: Option<FileMark>,
    /// 右端的计数。
    pub count: Option<u64>,
    /// 悬停时的提示。
    pub tip: Option<Arc<str>>,
    /// 所在的层，从 0 起。
    pub depth: u8,
    /// 上级项的序号。
    pub parent: Option<u32>,
    /// 其下各级子项之后的序号，没有子项时为自身的下一项。
    pub end: u32,
    /// 是否可以展开：有子项，或插件说明子项尚未给出。
    pub expandable: bool,
    /// 插件给出的展开状态，没有给出时为 `None`。显示的状态见 [`TreeState`]。
    pub expanded: Option<bool>,
    pub checked: Option<bool>,
    pub menu: Arc<[TreeMenuItem]>,
}

/// 插件给出的树形列表。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ItemTree {
    /// 各项，按全部展开时的显示顺序排列。
    pub items: Arc<[TreeItem]>,
    /// 各项用到的图标，不重复。
    pub icons: Arc<[ButtonImage]>,
    /// 插件给出的选中项的标识，内层为 `None` 时不选中任何项。没有给出时为 `None`。
    pub selected: Option<Option<Arc<str>>>,
    pub multi_select: bool,
    pub selected_items: Option<Arc<[Arc<str>]>>,
    /// 是否启用键入查找。
    pub searchable: bool,
}

impl ItemTree {
    /// 返回标识为 `id` 的项的序号。
    pub(crate) fn find(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|item| &*item.id == id)
    }

    /// 第 `at` 项和它的各级上级的标识，从下往上排列。
    fn lineage(&self, at: usize) -> Vec<Arc<str>> {
        let item = |at: usize| self.items.get(at);
        std::iter::successors(item(at), |own| item(own.parent? as usize))
            .map(|own| Arc::clone(&own.id))
            .collect()
    }

    /// 各项的文字（含提示）的字符数，计入页面的文字总量。
    pub(super) fn chars(&self) -> usize {
        let count = |text: &str| text.chars().count();
        (self.items.iter())
            .map(|item| {
                count(&item.text)
                    + count(&item.detail)
                    + item.tip.as_deref().map_or(0, count)
                    + item
                        .menu
                        .iter()
                        .map(|action| count(&action.title))
                        .sum::<usize>()
            })
            .sum()
    }

    /// 各项和图标的字节数，计入页面的内存预算。
    pub(super) fn bytes(&self) -> usize {
        let shared = |text: &str| text.len() + 16;
        let items: usize = (self.items.iter())
            .map(|item| {
                let icon = match &item.icon {
                    Some(ItemIcon::File(name)) => name.len(),
                    _ => 0,
                };
                size_of::<TreeItem>()
                    + shared(&item.id)
                    + item.text.len()
                    + item.detail.len()
                    + icon
                    + item.tip.as_deref().map_or(0, shared)
                    + item
                        .menu
                        .iter()
                        .map(|action| {
                            size_of::<TreeMenuItem>()
                                + action.id.len()
                                + action.title.len()
                                + action.icon.as_deref().map_or(0, str::len)
                        })
                        .sum::<usize>()
            })
            .sum();
        let selected = self.selected.iter().flatten().map(|id| shared(id));
        items
            + selected.sum::<usize>()
            + self
                .selected_items
                .iter()
                .flat_map(|ids| ids.iter())
                .map(|id| shared(id))
                .sum::<usize>()
            + self.icons.iter().map(ButtonImage::bytes).sum::<usize>()
    }
}

/// 一项的展开状态。
#[derive(Debug, Clone, Copy)]
struct Fold {
    /// 插件上次给出的取值。
    given: Option<bool>,
    /// 是否展开。
    open: bool,
}

#[derive(Debug, Clone, Copy)]
enum TreeSelection {
    Single,
    Range,
    Toggle,
}

impl TreeSelection {
    fn from_modifiers(modifiers: ModifiersState) -> Self {
        if modifiers.shift_key() {
            Self::Range
        } else if modifiers.super_key() || modifiers.control_key() || modifiers.alt_key() {
            Self::Toggle
        } else {
            Self::Single
        }
    }
}

#[derive(Debug, Clone, Default)]
struct MultiSelection {
    given: Option<Arc<[Arc<str>]>>,
    ids: BTreeSet<Arc<str>>,
    anchor: Option<Arc<str>>,
    told: VecDeque<(BTreeSet<Arc<str>>, Instant)>,
}

/// 树形列表在一个标签中的状态。
///
/// 插件给出的取值与上次不同时才采用，重复给出或不给出时保留用户的选择。
#[derive(Debug, Clone, Default)]
pub(crate) struct TreeState {
    /// 上次核对的各项，内容未变时不再核对。
    items: Option<Arc<[TreeItem]>>,
    /// 插件上次给出的选中项，见 [`ItemTree::selected`]。
    given: Option<Option<Arc<str>>>,
    /// 插件给出的选中项尚未出现在内容中，出现后再选中。
    pending: bool,
    /// 选中项和它的各级上级的标识，从下往上排列，没有选中时为空。
    selected: Vec<Arc<str>>,
    /// 近期告知插件的选中项。
    told: Vec<(Arc<str>, Instant)>,
    multi: Option<MultiSelection>,
    /// 可以展开的项和插件给出过取值的项的展开状态。
    folds: HashMap<Arc<str>, Fold>,
    /// 展开状态的版本号，布局据此判断是否重排。
    pub revision: u64,
    /// 上次绘制时列表所在滚动区域的高度（逻辑像素）。
    pub view_h: f32,
    /// 查找胶囊已打开，快捷键打开时可以还没有输入。
    pub search_open: bool,
    /// 当前快速查找的内容，以及按树行顺序保存的命中项。
    pub search: String,
    matches: Arc<[SearchMatch]>,
}

#[derive(Debug, Clone)]
struct SearchMatch {
    at: usize,
    text: Vec<Range<usize>>,
    detail: Vec<Range<usize>>,
}

/// 在转成小写的字符上匹配，再把命中位置映射回原文的 UTF-8 字节区间。
fn match_ranges(text: &str, query: &[char], fuzzy: bool) -> Vec<Range<usize>> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let chars: Vec<_> = text
        .char_indices()
        .flat_map(|(start, ch)| {
            let end = start + ch.len_utf8();
            ch.to_lowercase().map(move |lower| (lower, start, end))
        })
        .collect();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut push = |start, end| match ranges.last_mut() {
        Some(last) if last.end >= start => last.end = last.end.max(end),
        _ => ranges.push(start..end),
    };
    if fuzzy {
        let mut matched = 0;
        for (ch, start, end) in chars {
            if ch == query[matched] {
                push(start, end);
                matched += 1;
                if matched == query.len() {
                    return ranges;
                }
            }
        }
        return Vec::new();
    }
    for window in chars.windows(query.len()) {
        if window.iter().map(|&(ch, ..)| ch).eq(query.iter().copied()) {
            push(window[0].1, window[window.len() - 1].2);
        }
    }
    ranges
}

impl TreeState {
    /// 将普通按键或输入法提交的文字接到查询之后。
    pub(crate) fn search_text(&mut self, tree: &ItemTree, text: &str) -> bool {
        let before = self.search.len();
        if text
            .chars()
            .any(|ch| !ch.is_control() && !ch.is_whitespace())
        {
            self.search
                .extend(text.chars().filter(|ch| !ch.is_control()));
        }
        if self.search.len() == before {
            return false;
        }
        self.search_open = true;
        self.update_search(tree);
        true
    }

    pub(crate) fn search_backspace(&mut self, tree: &ItemTree) {
        if let Some((start, _)) = self.search.grapheme_indices(true).next_back() {
            self.search.truncate(start);
            if self.search.is_empty() {
                self.clear_search();
            } else {
                self.update_search(tree);
            }
        }
    }

    pub(crate) fn clear_search(&mut self) -> bool {
        if !self.search_open {
            return false;
        }
        self.search_open = false;
        self.search.clear();
        self.matches = Arc::default();
        true
    }

    fn update_search(&mut self, tree: &ItemTree) {
        if self.search.is_empty() {
            self.matches = Arc::default();
            return;
        }
        let query: Vec<_> = self.search.chars().flat_map(char::to_lowercase).collect();
        let find = |fuzzy| {
            tree.items
                .iter()
                .enumerate()
                .filter_map(|(at, item)| {
                    let text = match_ranges(&item.text, &query, fuzzy);
                    let detail = match_ranges(&item.detail, &query, fuzzy);
                    (!text.is_empty() || !detail.is_empty()).then_some(SearchMatch {
                        at,
                        text,
                        detail,
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut matches = find(false);
        if matches.is_empty() {
            matches = find(true);
        }
        for hit in &matches {
            self.open_search_path(tree, hit.at);
        }
        self.matches = matches.into();
    }

    pub(crate) fn open_search_path(&mut self, tree: &ItemTree, at: usize) {
        let parent = |at: usize| tree.items[at].parent.map(|at| at as usize);
        for at in std::iter::successors(parent(at), |&at| parent(at)) {
            let item = &tree.items[at];
            if !self.is_open(item) {
                self.toggle(item);
            }
        }
    }

    pub(crate) fn first_match(&self) -> Option<usize> {
        self.matches.first().map(|hit| hit.at)
    }

    pub(crate) fn search_position(&self, tree: &ItemTree) -> (Option<usize>, usize) {
        let current = self.selected().and_then(|id| {
            self.matches
                .iter()
                .position(|hit| tree.items.get(hit.at).is_some_and(|item| item.id == *id))
        });
        (current, self.matches.len())
    }

    pub(crate) fn step_match(&self, tree: &ItemTree, down: bool) -> Option<usize> {
        let (current, count) = self.search_position(tree);
        let last = count.checked_sub(1)?;
        let next = match (current, down) {
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) if at > 0 => at - 1,
            (None, true) => 0,
            _ => last,
        };
        Some(self.matches[next].at)
    }

    pub(crate) fn search_ranges(
        &self,
        at: usize,
        item: &TreeItem,
    ) -> (&[Range<usize>], &[Range<usize>]) {
        self.matches
            .binary_search_by_key(&at, |hit| hit.at)
            .ok()
            .filter(|_| {
                self.items
                    .as_ref()
                    .and_then(|items| items.get(at))
                    .is_some_and(|current| {
                        current.id == item.id
                            && current.text == item.text
                            && current.detail == item.detail
                    })
            })
            .map_or((&[], &[]), |i| {
                (&self.matches[i].text, &self.matches[i].detail)
            })
    }

    /// 项 `item` 是否展开着。
    pub(crate) fn is_open(&self, item: &TreeItem) -> bool {
        item.expandable
            && match self.folds.get(&item.id) {
                Some(fold) => fold.open,
                None => item.expanded == Some(true),
            }
    }

    /// 依次返回 `tree` 中显示出来的各项的序号，收起的项的子项不计入。
    pub(crate) fn shown(&self, tree: &ItemTree) -> Vec<u32> {
        let mut rows = Vec::new();
        let mut at = 0;
        while let Some(item) = tree.items.get(at) {
            rows.push(at as u32);
            at = match self.is_open(item) {
                true => at + 1,
                false => item.end as usize,
            };
        }
        rows
    }

    /// 选中项的标识。
    pub(crate) fn selected(&self) -> Option<&Arc<str>> {
        self.selected.first()
    }

    /// 显示出来的项 `item` 是否标为选中：它就是选中项，或选中项在它收起的子项之下。
    pub(crate) fn marks(&self, item: &TreeItem) -> bool {
        if let Some(multi) = &self.multi {
            return multi.ids.contains(&item.id);
        }
        self.selected.first() == Some(&item.id)
            || !self.is_open(item) && self.selected.contains(&item.id)
    }

    /// 选中项在显示出来的各行 `rows` 中的位置，它在收起的项之下时为显示出来的最近的上级。
    pub(crate) fn row(&self, tree: &ItemTree, rows: &[u32]) -> Option<usize> {
        self.selected.iter().find_map(|id| {
            rows.iter()
                .position(|&at| tree.items[at as usize].id == *id)
        })
    }

    /// 选中 `tree` 中的第 `at` 项，已经选中时返回 `false`。
    pub(crate) fn select(&mut self, tree: &ItemTree, at: usize) -> bool {
        self.pending = false;
        let path = tree.lineage(at);
        if path.is_empty() || path.first() == self.selected.first() {
            return false;
        }
        self.selected = path;
        self.tell();
        true
    }

    pub(crate) fn select_items(
        &mut self,
        tree: &ItemTree,
        at: usize,
        modifiers: ModifiersState,
    ) -> Option<Vec<Arc<str>>> {
        let gesture = TreeSelection::from_modifiers(modifiers);
        let id = Arc::clone(&tree.items.get(at)?.id);
        let range = if matches!(gesture, TreeSelection::Range) {
            let rows = self.shown(tree);
            let end = rows.iter().position(|&row| row as usize == at)?;
            let start = self
                .multi
                .as_ref()
                .and_then(|multi| multi.anchor.as_ref())
                .and_then(|anchor| {
                    rows.iter()
                        .position(|&row| tree.items[row as usize].id == *anchor)
                })
                .or_else(|| self.row(tree, &rows))
                .unwrap_or(end);
            Some((
                Arc::clone(&tree.items[rows[start] as usize].id),
                rows[start.min(end)..=start.max(end)]
                    .iter()
                    .map(|&row| Arc::clone(&tree.items[row as usize].id))
                    .collect(),
            ))
        } else {
            None
        };
        let multi = self.multi.as_mut()?;
        let mut ids = BTreeSet::new();
        if let Some((anchor, range)) = range {
            multi.anchor = Some(anchor);
            ids = range;
        } else {
            multi.anchor = Some(Arc::clone(&id));
            if matches!(gesture, TreeSelection::Toggle) {
                ids.clone_from(&multi.ids);
            }
            if !ids.remove(&id) {
                ids.insert(id);
            }
        }
        self.selected = tree.lineage(at);
        if multi.ids == ids {
            return None;
        }
        multi.ids = ids;
        multi.told.retain(|(_, at)| at.elapsed() < ECHO);
        multi.told.push_back((multi.ids.clone(), Instant::now()));
        if multi.told.len() > 8 {
            multi.told.pop_front();
        }
        Some(
            tree.items
                .iter()
                .filter(|item| multi.ids.contains(&item.id))
                .map(|item| Arc::clone(&item.id))
                .collect(),
        )
    }

    pub(crate) fn has_selection(&self) -> bool {
        self.multi
            .as_ref()
            .map_or_else(|| self.selected().is_some(), |multi| !multi.ids.is_empty())
    }

    /// 切换项 `item` 的展开状态，返回是否展开。
    pub(crate) fn toggle(&mut self, item: &TreeItem) -> bool {
        let open = !self.is_open(item);
        let given = item.expanded;
        self.folds
            .insert(Arc::clone(&item.id), Fold { given, open });
        self.revision = super::tree::next_revision();
        open
    }

    /// 记下选中项已告知插件，不再保留早先的。
    fn tell(&mut self) {
        self.told.retain(|(_, at)| at.elapsed() < ECHO);
        let now = Instant::now();
        self.told
            .extend(self.selected.first().map(|id| (Arc::clone(id), now)));
    }

    /// 按新内容 `tree` 核对状态，返回选中项是否因为已不在内容中而改变。
    ///
    /// 选中项消失后改选仍在的最近的上级，与文件树相同。
    fn sync(&mut self, tree: &ItemTree) -> bool {
        let same = (self.items.as_ref()).is_some_and(|old| Arc::ptr_eq(old, &tree.items));
        if !tree.searchable {
            self.clear_search();
        }
        if !same {
            self.items = Some(Arc::clone(&tree.items));
            self.sync_folds(tree);
            if !self.search.is_empty() {
                self.update_search(tree);
            }
        }
        if tree.multi_select {
            self.sync_multi(tree, same);
            return false;
        }
        if self.multi.take().is_some() {
            self.given = None;
            self.selected.clear();
        }
        if same && tree.selected == self.given {
            return false;
        }
        if tree.selected != self.given {
            self.given.clone_from(&tree.selected);
            self.pending =
                (tree.selected.as_ref()).is_some_and(|chosen| !self.echoes(chosen.as_ref()));
        }
        if self.pending
            && let Some(chosen) = &tree.selected
        {
            let at = chosen.as_ref().and_then(|id| tree.find(id));
            if at.is_some() || chosen.is_none() {
                self.pending = false;
                self.selected = at.map_or_else(Vec::new, |at| tree.lineage(at));
                return false;
            }
        }
        let Some(old) = self.selected.first().cloned() else {
            return false;
        };
        // 仍在的项可能换了上级，重新记下它的各级上级。
        let at = self.selected.iter().find_map(|id| tree.find(id));
        self.selected = at.map_or_else(Vec::new, |at| tree.lineage(at));
        let moved = self.selected.first() != Some(&old);
        if moved {
            self.tell();
        }
        moved
    }

    fn sync_multi(&mut self, tree: &ItemTree, same: bool) {
        let given = tree.selected_items.clone().or_else(|| {
            tree.selected
                .as_ref()
                .map(|item| item.iter().cloned().collect::<Vec<_>>().into())
        });
        let multi = self.multi.get_or_insert_with(MultiSelection::default);
        if same && given == multi.given {
            return;
        }
        if given != multi.given {
            if let Some(ids) = &given {
                let ids: BTreeSet<_> = ids.iter().cloned().collect();
                if !multi
                    .told
                    .iter()
                    .any(|(told, at)| *told == ids && at.elapsed() < ECHO)
                {
                    multi.ids = ids;
                    self.selected.clear();
                    multi.anchor = None;
                }
            }
            multi.given = given;
        }
        if !same {
            let known: BTreeSet<_> = tree.items.iter().map(|item| &item.id).collect();
            multi.ids.retain(|id| known.contains(id));
        }
        let cursor = self
            .selected
            .iter()
            .find_map(|id| tree.find(id))
            .or_else(|| {
                tree.items
                    .iter()
                    .position(|item| multi.ids.contains(&item.id))
            });
        self.selected = cursor.map_or_else(Vec::new, |at| tree.lineage(at));
        if multi
            .anchor
            .as_ref()
            .is_none_or(|id| tree.find(id).is_none())
        {
            multi.anchor = self.selected.first().cloned();
        }
    }

    /// 采用插件新给出的展开状态，不再记录已不在内容中的项。
    fn sync_folds(&mut self, tree: &ItemTree) {
        let old = std::mem::take(&mut self.folds);
        let mut changed = false;
        for item in tree.items.iter() {
            let given = item.expanded;
            if !item.expandable && given.is_none() {
                continue;
            }
            let before = old.get(&item.id);
            let open = match before {
                Some(fold) if given.is_none() || given == fold.given => fold.open,
                _ => given == Some(true),
            };
            changed |= before.is_none_or(|fold| fold.open != open);
            self.folds
                .insert(Arc::clone(&item.id), Fold { given, open });
        }
        if changed {
            self.revision = super::tree::next_revision();
        }
    }

    /// 插件给出的选中项 `chosen` 是否只是对近期通知的回应。用户可能已经选中了别的项，此时不移回。
    fn echoes(&self, chosen: Option<&Arc<str>>) -> bool {
        self.told
            .iter()
            .any(|(id, at)| Some(id) == chosen && at.elapsed() < ECHO)
    }
}

impl PluginPage {
    /// 优先查找焦点所在的树，否则用当前标签按文档顺序显示的第一棵可查找的树。
    pub(in crate::app::plugins) fn searchable_tree(&self) -> Option<&str> {
        if let Some(id) = self.focus.as_deref()
            && self.item_tree(id).is_some_and(|tree| tree.searchable)
        {
            return Some(id);
        }
        let PageState::Ready(content) = &self.state else {
            return None;
        };
        content.item_trees().into_iter().find_map(|(id, tree)| {
            (tree.searchable && self.item_tree(id).is_some()).then_some(id.as_ref())
        })
    }

    /// 标识为 `id` 的显示出来的树形列表。
    pub(crate) fn item_tree(&self, id: &str) -> Option<&ItemTree> {
        let PageState::Ready(content) = &self.state else {
            return None;
        };
        match &content.visible(id, &self.view)?.kind {
            NodeKind::Tree(tree) => Some(tree),
            _ => None,
        }
    }

    /// 内容变化之后核对各树形列表的状态，返回选中项因此改变的列表和新的选中项。
    pub(crate) fn sync_trees(&mut self) -> Vec<(Arc<str>, Option<Arc<str>>)> {
        let PageState::Ready(content) = &self.state else {
            return Vec::new();
        };
        let mut old = std::mem::take(&mut self.view.trees);
        let mut moved = Vec::new();
        for (id, tree) in content.item_trees() {
            let mut state = old.remove(id).unwrap_or_default();
            if state.sync(tree) {
                moved.push((Arc::clone(id), state.selected().cloned()));
            }
            self.view.trees.insert(Arc::clone(id), state);
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(multi_select: bool) -> ItemTree {
        let items = ["a", "hidden", "c", "d"]
            .into_iter()
            .enumerate()
            .map(|(at, id)| TreeItem {
                id: Arc::from(id),
                text: id.into(),
                detail: "".into(),
                icon: None,
                mark: None,
                count: None,
                tip: None,
                depth: u8::from(at == 1),
                parent: (at == 1).then_some(0),
                end: if at == 0 { 2 } else { at as u32 + 1 },
                expandable: at == 0,
                expanded: None,
                checked: None,
                menu: Arc::from([]),
            })
            .collect::<Vec<_>>();
        ItemTree {
            items: items.into(),
            icons: Arc::from([]),
            selected: Some(Some(Arc::from("a"))),
            multi_select,
            selected_items: None,
            searchable: true,
        }
    }

    #[test]
    fn search_ranges_cover_case_insensitive_substrings_and_fuzzy_gaps() {
        assert_eq!(
            match_ranges("Client/client", &['c', 'l'], false),
            [0..2, 7..9]
        );
        assert_eq!(
            match_ranges("CLIENT.ts", &['c', 'n', 't'], true),
            [0..1, 4..6]
        );
        assert!(match_ranges("client", &['t', 'c'], true).is_empty());
        assert_eq!(
            match_ranges("İ文件.9", &['i', '文'], true),
            std::slice::from_ref(&(0..5))
        );
        assert_eq!(
            match_ranges("项目/文件.9", &['文', '件', '.', '9'], false),
            std::slice::from_ref(&(7..15))
        );
    }

    #[test]
    fn search_prefers_substrings_across_the_tree_and_opens_all_hit_paths() {
        let mut tree = tree(false);
        let items = Arc::make_mut(&mut tree.items);
        items[0].end = 3;
        items[1].expandable = true;
        items[1].end = 3;
        items[2].parent = Some(1);
        items[2].text = "C-l-i.txt".into();
        items[3].detail = "src/CLI.rs".into();

        let mut state = TreeState::default();
        state.sync(&tree);
        assert!(state.search_text(&tree, "cli"));
        assert_eq!(state.first_match(), Some(3));
        assert!(!state.is_open(&tree.items[0]));
        assert_eq!(
            state.search_ranges(3, &tree.items[3]).1,
            std::slice::from_ref(&(4..7))
        );

        let mut updated = tree.clone();
        Arc::make_mut(&mut updated.items)[3].detail = "".into();
        state.sync(&updated);
        assert_eq!(state.first_match(), Some(2));
        assert_eq!(state.shown(&updated), [0, 1, 2, 3]);
        assert_eq!(
            state.search_ranges(2, &updated.items[2]).0,
            [0..1, 2..3, 4..5]
        );
        assert!(state.search_ranges(3, &tree.items[3]).1.is_empty());
    }

    #[test]
    fn multi_selection_uses_visible_order_and_keeps_its_anchor() {
        let tree = tree(true);
        let mut state = TreeState::default();
        state.sync(&tree);
        let select = |state: &mut TreeState, at, modifiers| {
            state
                .select_items(&tree, at, modifiers)
                .unwrap()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            select(&mut state, 3, ModifiersState::SHIFT),
            ["a", "c", "d"]
        );
        assert_eq!(select(&mut state, 2, ModifiersState::SHIFT), ["a", "c"]);
        assert!(state.marks(&tree.items[0]) && state.marks(&tree.items[2]));
        assert!(!state.marks(&tree.items[1]) && !state.marks(&tree.items[3]));
        for shortcut in [
            ModifiersState::SUPER,
            ModifiersState::CONTROL,
            ModifiersState::ALT,
        ] {
            assert_eq!(select(&mut state, 3, shortcut), ["a", "c", "d"]);
            assert_eq!(select(&mut state, 3, shortcut), ["a", "c"]);
        }
        assert_eq!(select(&mut state, 3, ModifiersState::empty()), ["d"]);
        assert_eq!(
            select(&mut state, 3, ModifiersState::SUPER),
            Vec::<String>::new()
        );
    }

    #[test]
    fn single_selection_and_plugin_supplied_multi_selection_are_compatible() {
        let mut tree = tree(false);
        let mut state = TreeState::default();
        state.sync(&tree);
        assert_eq!(state.selected().map(AsRef::as_ref), Some("a"));
        assert!(state.select(&tree, 2));
        assert!(!state.marks(&tree.items[0]));
        tree.multi_select = true;
        tree.selected_items = Some(
            [
                Arc::from("c"),
                Arc::from("d"),
                Arc::from("d"),
                Arc::from("missing"),
            ]
            .into(),
        );
        state.sync(&tree);
        assert!(state.marks(&tree.items[2]) && state.marks(&tree.items[3]));
        assert!(!state.marks(&tree.items[0]));
        tree.multi_select = false;
        state.sync(&tree);
        assert_eq!(state.selected().map(AsRef::as_ref), Some("a"));
    }
}
