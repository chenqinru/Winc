//! 树形列表的绘制。行的样式与文件树共用（见 [`TreeRow`]），只绘制可见的行。

use std::ops::Range;

use super::*;
use crate::app::plugins::code::FileMark;
use crate::app::plugins::pages::{ItemIcon, TreeItem};
use crate::plugin_page::TreeRows;
use crate::view::workspace::sidebar::row::{
    RowMark, TreeRow, label_overflows, tree_label_x, tree_row_pill,
};
use crate::view::workspace::sidebar::{NAME_FADE, git_color};

/// 行的底色比行的两侧各内缩的宽度（逻辑像素），见 [`tree_row_pill`]。
const PILL_INSET: f32 = 8.0;
/// 右端的标记离行右边的距离（逻辑像素），与文件树的 Git 状态相同。
const END_INSET: f32 = 16.0;
/// 没有标记时文字离行右边的距离（逻辑像素），见 [`label_overflows`]。
const TEXT_INSET: f32 = 12.0;
/// 名称与右端的标记、标记与计数之间的间距（逻辑像素）。
const END_GAP: f32 = 6.0;
/// 名称与说明之间的间距（逻辑像素），与变更列表中文件名和目录的间距相同。
const DETAIL_GAP: f32 = 8.0;
/// 缩进再深也留给名称的宽度（逻辑像素），缩进到此为止不再增加。
const NAME_MIN: f32 = 48.0;
/// 剩下的宽度小于这个值（逻辑像素）时不再截短说明，直接略去。
const DETAIL_MIN: f32 = 24.0;
/// 箭头到勾选框中心、勾选框中心到图标左缘、图标右缘到文字的距离，与 Git 提交面板一致。
const ARROW_TO_CHECK: f32 = 16.0;
const CHECK_TO_ICON: f32 = 12.0;
const LABEL_GAP: f32 = 5.0;
const CHECK_HIT_WIDTH: f32 = 16.0;

/// 在 `slot` 中绘制标识为 `id` 的列表的各行 `rows`。
pub(super) fn draw(
    app: &mut App,
    frame: &mut Frame<'_>,
    paint: &mut RowPaint,
    (id, rows): (&Arc<str>, &TreeRows),
    slot: Rect,
) {
    let area = paint.area;
    // 停靠页面中铺到页面两侧，其余的使底色与所在列等宽。
    let flush = rows.full && paint.docked;
    let (x, w) = match flush {
        true => (area.x, area.w),
        false => (slot.x - PILL_INSET, slot.w + 2.0 * PILL_INSET),
    };
    let first = ((area.y - slot.y) / TREE_ROW).floor().max(0.0) as usize;
    // 选中行的底色与用鼠标还是键盘操作无关，焦点环只在使用键盘时绘制。
    let focused = paint.focus.as_deref() == Some(&**id) && app.keyboard_page() == Some(paint.doc);
    let search_enabled =
        rows.tree.searchable && !paint.background && app.keyboard_page() == Some(paint.doc);
    let mut ringed = paint.focused(id);
    if let Some(state) = app
        .plugin_page_mut(paint.doc)
        .and_then(|page| page.view.trees.get_mut(id))
    {
        ringed &= !state.has_selection() && !state.search_open;
        if !paint.background {
            state.view_h = area.h;
        }
    }
    let clip = match flush {
        true => area,
        false => area.intersect(Rect::new(slot.x, area.y, slot.w, area.h)),
    };
    let own = Rect::new(x, slot.y, w, TREE_ROW);
    let deepest = ((w - (tree_label_x(own, 0, 0.0) - x) - NAME_MIN - END_INSET) / TREE_INDENT)
        .max(0.0) as usize;
    let top = slot.y.max(clip.y);
    let tree_clip = clip.intersect(Rect::new(x, top, w, (slot.bottom() - top).max(0.0)));
    let capsule = search_enabled
        .then(|| {
            let state = app.plugin_page(paint.doc)?.view.trees.get(id)?;
            state.search_open.then(|| {
                let (current, total) = state.search_position(&rows.tree);
                Capsule::new(app, frame, tree_clip, &state.search, current, total)
            })
        })
        .flatten();
    if search_enabled && (focused || capsule.is_some()) {
        app.ime.cursor = Some(capsule.as_ref().map_or_else(
            || Rect::new(tree_clip.right() - 12.0, top, 1.0, TREE_ROW),
            |capsule| capsule.rect,
        ));
    }

    for (row, item) in rows.iter_from(first) {
        let y = slot.y + row as f32 * TREE_ROW;
        if y >= area.bottom() {
            break;
        }
        let place = TreeRow {
            rect: Rect::new(x, y, w, TREE_ROW),
            clip,
            depth: usize::from(item.depth).min(deepest),
            shift: 0.0,
        };
        let state = (app.plugin_page(paint.doc)).and_then(|page| page.view.trees.get(id));
        let look = Look {
            selected: state.is_some_and(|state| state.marks(item)),
            focused,
            flush,
            hovered: app.pointer.hover == Hover::PluginPage(app.hits.plugin_page.len()),
            // 未选中且未查找时，焦点环标出按方向键将要选中的第一行。
            ringed: ringed && row == 0,
            open: state.is_some_and(|state| state.is_open(item)),
            matches: state
                .filter(|_| capsule.is_some())
                .map_or((&[], &[]), |state| {
                    state.search_ranges(rows.tree_index(row), item)
                }),
            capsule: capsule.as_ref().map(|capsule| capsule.rect),
        };
        let lead = RowLead::new(place, item.checked.is_some(), item.icon.is_some());
        let cut = draw_item(app, frame, paint, rows, (item, place, lead), look);

        let hit = PageHit {
            stamp: paint.stamp,
            doc: paint.doc,
            id: Arc::clone(id),
            url: None,
            kind: HitKind::TreeRow(app.hits.page_items.len()),
            tip: item.tip.clone(),
        };
        let bounds = match flush {
            true => place.rect,
            false => Rect::new(slot.x, y, slot.w, TREE_ROW),
        };
        let check = item.checked.map(|_| {
            lead.check_rect(place.rect)
                .intersect(bounds)
                .intersect(area)
        });
        app.hits.page_items.push((Arc::clone(&item.id), cut, check));
        app.hits.plugin_page.push((bounds.intersect(area), hit));
    }
    if let Some(capsule) = capsule {
        capsule.draw(app, frame, tree_clip);
    }
}

#[derive(Clone, Copy)]
struct RowLead {
    arrow_x: f32,
    check_x: f32,
    icon_x: f32,
    label_x: f32,
    cy: f32,
}

impl RowLead {
    fn new(place: TreeRow, has_check: bool, has_icon: bool) -> Self {
        let icon_and_gap = icons::FOLDER_WIDTH + LABEL_GAP;
        let base = tree_label_x(place.rect, place.depth, place.shift) - icon_and_gap;
        // 箭头沿用文件树缩进参考线的横坐标，勾选框放在箭头和图标之间。
        let arrow_x = base - 10.0;
        let check_x = arrow_x + ARROW_TO_CHECK;
        let icon_x = if has_check {
            check_x + CHECK_TO_ICON
        } else {
            base
        };
        let label_x = if has_icon {
            icon_x + icon_and_gap
        } else {
            icon_x
        };
        // 勾选框的边缘本身会取整，先统一取整行中心，使其与其他图标同轴。
        let cy = (place.rect.y + place.rect.h / 2.0).round();
        Self {
            arrow_x,
            check_x,
            icon_x,
            label_x,
            cy,
        }
    }

    fn check_rect(self, rect: Rect) -> Rect {
        Rect::new(
            self.check_x - CHECK_HIT_WIDTH / 2.0,
            rect.y,
            CHECK_HIT_WIDTH,
            rect.h,
        )
    }
}

/// 一行的显示状态。
#[derive(Debug, Clone, Copy)]
struct Look<'a> {
    /// 是否选中。
    selected: bool,
    /// 键盘焦点是否在列表上。
    focused: bool,
    /// 行是否铺到页面边缘，放不下的名称因此一直画到边缘。
    flush: bool,
    /// 指针是否在这一行上。
    hovered: bool,
    /// 是否画焦点环。
    ringed: bool,
    /// 是否展开。
    open: bool,
    matches: (&'a [Range<usize>], &'a [Range<usize>]),
    capsule: Option<Rect>,
}

/// 在 `place` 处绘制一项，返回名称或说明是否没有完整显示。
///
/// 放不下时先截短说明，再让名称在末尾淡出。右端的标记和计数始终完整。
fn draw_item(
    app: &App,
    frame: &mut Frame<'_>,
    paint: &mut RowPaint,
    rows: &TreeRows,
    (item, place, lead): (&TreeItem, TreeRow, RowLead),
    look: Look<'_>,
) -> bool {
    let p = &*app.palette;
    let (rect, area) = (place.rect, place.clip);
    let (size, small) = (app.fonts.ui, app.fonts.ui_small);
    let group_header =
        item.expandable && item.icon.is_none() && item.mark.is_none() && item.count.is_some();
    let text_size = if group_header { small } else { size };

    // 有查找胶囊的行从胶囊左侧开始排，避免盖住名称、说明和状态标记。
    let covered = look
        .capsule
        .filter(|capsule| capsule.y < rect.bottom() && capsule.bottom() > rect.y);
    let text_right = covered.map_or(rect.right() - TEXT_INSET, |capsule| capsule.x - 4.0);
    let mut end = text_right - (END_INSET - TEXT_INSET);
    let change = match item.mark {
        Some(FileMark::Change(change)) => Some(change),
        Some(FileMark::Ignored) | None => None,
    };
    let mark = change.map(|change| {
        let mark = RowMark::new(app, frame, change, item.expandable);
        end -= mark.width;
        (mark, end, change)
    });
    let count = item.count.map(|count| {
        let text = count.to_string();
        if mark.is_some() {
            end -= END_GAP;
        }
        end -= frame.measure(Font::ui(small), &text);
        (text, end)
    });
    let marked = mark.is_some() || count.is_some();

    let RowLead {
        arrow_x,
        check_x,
        icon_x,
        label_x,
        cy,
    } = lead;
    let label_end = label_x + frame.measure(Font::ui(text_size), &item.text);
    let overflows = look.flush && label_overflows(rect, label_end);
    let limit = match marked {
        true => end - END_GAP,
        false => text_right,
    };
    let cut = label_end > limit;
    let right = if overflows && !marked && covered.is_none() {
        rect.right()
    } else {
        limit
    };

    let fill = row_color(p, look.selected, look.focused, look.hovered);
    let (pill, radii) = tree_row_pill(rect, overflows);
    if let Some(color) = fill {
        frame.rect_clipped(pill, radii, color, area);
    }
    if look.ringed {
        super::super::dialog::focus_outline(frame, pill, RADIUS_ROW, p.accent, paint.ring);
    }

    place.draw_lead(app, frame, None, None);
    if item.expandable {
        let turn = if look.open {
            std::f32::consts::FRAC_PI_2
        } else {
            0.0
        };
        icons::chevron_turned(frame, (arrow_x, cy), 6.0, turn, p.text_dim, area);
    }
    if let Some(checked) = item.checked {
        icons::checkbox(
            frame,
            (check_x, cy),
            checked.then_some(true),
            p.accent,
            p.text_dim.alpha(0.55),
            p.text_on_accent,
            area,
        );
    }
    match &item.icon {
        Some(ItemIcon::Folder) => {
            icons::folder(frame, (icon_x, cy - 6.0), look.open, p.folder, area);
        }
        Some(ItemIcon::File(name)) => {
            let inset = (icons::FOLDER_WIDTH - icons::FILE_WIDTH) / 2.0;
            draw_file_icon(frame, app, (icon_x + inset, cy), name, area);
        }
        Some(ItemIcon::Image(at)) => {
            if let Some(icon) = rows.tree.icons.get(usize::from(*at)) {
                let center = (icon_x + icons::FOLDER_WIDTH / 2.0, cy);
                draw_coloured_icon(app, frame, icon, p.text_muted, area, |_| center);
            }
        }
        None => {}
    }

    let color = match item.mark {
        Some(FileMark::Change(change)) => git_color(p, change),
        Some(FileMark::Ignored) => p.text_dim,
        None if group_header => p.text_muted,
        None => p.text,
    };
    let clip = Rect::new(area.x, area.y, (right - area.x).max(0.0), area.h).intersect(area);
    label(
        frame,
        app,
        text_size,
        (label_x, rect),
        &item.text,
        color,
        clip,
    );
    if cut {
        place.fade_end(app, frame, (right, NAME_FADE), (paint.base, fill));
    }
    draw_matches(
        app,
        frame,
        (&item.text, look.matches.0, text_size),
        (label_x, rect),
        clip,
    );

    let mut shortened = cut;
    if !item.detail.is_empty() {
        let x = label_end + DETAIL_GAP;
        let room = limit - x;
        let fits = frame.measure(Font::ui(small), &item.detail) <= room;
        shortened |= !fits;
        if fits || room >= DETAIL_MIN {
            let shown = clipped_with(&mut paint.labels, frame, &item.detail, (small, room), true);
            let original = if fits {
                shown
            } else {
                shown.strip_suffix('…').unwrap_or(shown)
            };
            ui_text_small(frame, app, x, rect, shown, p.text_dim, clip);
            draw_matches(
                app,
                frame,
                (original, look.matches.1, small),
                (x, rect),
                clip,
            );
        }
    }

    if let Some((text, x)) = &count {
        ui_text_small(frame, app, *x, rect, text, p.text_dim, area);
    }
    if let Some((mark, x, change)) = mark {
        if item.expandable {
            let radius = mark.width / 2.0;
            let dot = Rect::new(x, cy - radius, mark.width, mark.width);
            frame.rect_clipped(dot, radius, git_color(p, change), area);
        } else {
            mark.draw(app, frame, x, &place);
        }
    }
    shortened
}

fn draw_matches(
    app: &App,
    frame: &mut Frame<'_>,
    (text, ranges, size): (&str, &[Range<usize>], f32),
    (x, row): (f32, Rect),
    clip: Rect,
) {
    let font = Font::ui(size);
    let baseline = ui_baseline(app, row, size);
    let background = Color::hex(if app.palette.dark { 0xE8C547 } else { 0xFFE566 });
    let ink = Color::hex(0x181A1F);
    for range in ranges {
        let end = range.end.min(text.len());
        if range.start >= end {
            break;
        }
        let left = x + frame.measure_in(font, text, 0..range.start);
        if left >= clip.right() {
            break;
        }
        let matched = range.start..end;
        let width = frame.measure_in(font, text, matched.clone());
        let rect = Rect::new(left - 1.0, row.y + 4.0, width + 2.0, row.h - 8.0);
        frame.rect_clipped(rect, 3.0, background, clip);
        frame.text_in(font, (left, baseline), text, matched, ink, clip);
    }
}

struct Capsule {
    rect: Rect,
    query: String,
    count: String,
    count_x: f32,
    empty: bool,
}

impl Capsule {
    fn new(
        app: &App,
        frame: &mut Frame<'_>,
        area: Rect,
        query: &str,
        current: Option<usize>,
        total: usize,
    ) -> Self {
        let hint = query.is_empty().then(|| t!("workspace-find-placeholder"));
        let count = if hint.is_some() {
            String::new()
        } else {
            format!("· {}/{}", current.map_or(0, |at| at + 1), total)
        };
        let size = app.fonts.ui_small;
        let count_w = frame.measure(Font::ui(size), &count);
        let room = (area.w * 0.52 - count_w - 16.0).max(0.0);
        let query = ellipsize(frame, hint.unwrap_or(query), size, room).into_owned();
        let query_w = frame.measure(Font::ui(size), &query);
        let w = query_w + count_w + 16.0;
        let rect = Rect::new(area.right() - w - 4.0, area.y + 2.0, w, TREE_ROW - 4.0);
        Self {
            rect,
            query,
            count,
            count_x: rect.x + query_w + 10.0,
            empty: total == 0,
        }
    }

    fn draw(&self, app: &App, frame: &mut Frame<'_>, clip: Rect) {
        let p = &*app.palette;
        let has_query = !self.count.is_empty();
        frame.rect_clipped(self.rect, 6.0, p.popup_bg, clip);
        let text = if has_query { p.text } else { p.text_muted };
        let count = if has_query && self.empty {
            p.error
        } else {
            p.text_dim
        };
        ui_text_small(
            frame,
            app,
            self.rect.x + 6.0,
            self.rect,
            &self.query,
            text,
            clip,
        );
        ui_text_small(
            frame,
            app,
            self.count_x,
            self.rect,
            &self.count,
            count,
            clip,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_lead_matches_commit_spacing_and_keeps_the_arrow_outside_the_checkbox() {
        let rect = Rect::new(20.0, 48.0, 220.0, TREE_ROW);
        let place = TreeRow {
            rect,
            clip: rect,
            depth: 2,
            shift: -3.0,
        };
        let lead = RowLead::new(place, true, true);
        assert_eq!(lead.arrow_x, rect.x + 18.0 + 2.0 * TREE_INDENT - 3.0);
        assert_eq!(lead.check_x - lead.arrow_x, 16.0);
        assert_eq!(lead.icon_x - lead.check_x, 12.0);
        assert_eq!(lead.label_x - lead.icon_x - icons::FOLDER_WIDTH, 5.0);
        assert_eq!(lead.cy, rect.y + rect.h / 2.0);

        let hit = lead.check_rect(rect);
        assert_eq!(hit, Rect::new(lead.check_x - 8.0, rect.y, 16.0, rect.h));
        assert!(hit.contains(lead.check_x - 6.0, lead.cy));
        assert!(hit.contains(lead.check_x + 6.0, lead.cy));
        assert!(!hit.contains(lead.arrow_x + 3.0, lead.cy));

        let group = RowLead::new(place, true, false);
        assert_eq!(group.label_x - lead.check_x, 12.0);
        assert_eq!(group.cy, lead.cy);
        let unchecked = RowLead::new(place, false, true);
        assert_eq!(
            unchecked.label_x,
            tree_label_x(rect, place.depth, place.shift)
        );
        assert_eq!(unchecked.cy, lead.cy);
    }

    #[test]
    fn tree_lead_snaps_the_shared_center_on_fractional_rows() {
        let rect = Rect::new(20.0, 48.5, 220.0, TREE_ROW);
        let place = TreeRow {
            rect,
            clip: rect,
            depth: 0,
            shift: 0.0,
        };
        let lead = RowLead::new(place, true, true);
        assert_eq!(lead.cy, 49.0 + rect.h / 2.0);
        assert_eq!(lead.cy - 6.0, (rect.y + rect.h / 2.0 - 6.0).round());
        assert!(lead.check_rect(rect).contains(lead.check_x, lead.cy));
    }
}
