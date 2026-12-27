use super::*;

// Native plugin controls use 28 px per icon button and 24 px for a compact select without its icon.
const ICON_BUTTON_WIDTH: u32 = 28;
const SELECT_WIDTH: u32 = 24;
const FOLDER_WIDTH: u32 = 20;
const PICKER_LINK_WIDTH: u32 = 11;
const GAPS: u32 = 6;

fn label_width(label: &str) -> u32 {
    label
        .chars()
        .map(|ch| match ch {
            ' ' => 4,
            '0'..='9' => 10,
            ch if ch.is_ascii() => 12,
            _ => 18,
        })
        .sum()
}

impl<W: Write + 'static> Workspace<W> {
    pub(super) fn toolbar(&self) -> Value {
        // At the smallest widths the More menu already exposes the items that don't fit.
        let show_update = self.toolbar_shows_update();
        let show_history = self.changes_width >= 6 * ICON_BUTTON_WIDTH + PICKER_LINK_WIDTH;
        let fixed_width =
            (3 + u32::from(show_update) + u32::from(show_history)) * ICON_BUTTON_WIDTH;
        let pending = self.pending_incoming();
        let count = format!("↓ {pending}");
        let wide_download = (50 + label_width(&count)).max(72);
        let show_count = pending > 0
            && self.changes_width >= fixed_width + wide_download + SELECT_WIDTH + 2 * GAPS;
        let buttons_width = fixed_width
            + if show_count {
                wide_download
            } else {
                ICON_BUTTON_WIDTH
            };
        let (select, gap) = self.toolbar_repository_select(buttons_width, show_count);
        let busy = self.job.is_some();
        let no_repositories = self.repositories.is_empty();
        let disabled = no_repositories || busy;
        let caption = self.tr("Check incoming", "检查远端更新");
        let mut incoming = icon_button("incoming-check", caption, "winc:download", disabled);
        if pending > 0 {
            incoming["text"] = count.clone().into();
            incoming["tooltip"] = format!("{} · {count}", self.tr("Update", "更新工作副本")).into();
            incoming["primary"] = true.into();
            incoming["compact"] = (!show_count).into();
        }
        let (layout_label, layout_icon) = if self.preferences.directory_tree {
            (
                self.tr("Switch to flat list", "切换到平铺列表"),
                "winc:list",
            )
        } else {
            (
                self.tr("Switch to directory tree", "切换到目录树"),
                "winc:folder",
            )
        };
        let mut children = vec![select];
        if show_update {
            children.push(icon_button(
                "update",
                self.tr("Update", "更新"),
                "winc:sync",
                disabled,
            ));
        }
        children.push(incoming);
        if show_history {
            children.push(icon_button(
                "history",
                self.tr("View log", "查看日志"),
                "winc:history",
                disabled,
            ));
        }
        children.extend([
            icon_button("path-layout", layout_label, layout_icon, no_repositories),
            self.refresh_or_cancel("refresh", self.tr("Refresh", "刷新")),
            icon_button("manage", self.tr("More", "更多"), "icons/more.svg", busy),
        ]);
        json!({"type":"box","id":"changes-toolbar","direction":"row","gap":gap,"children":children})
    }

    pub(super) fn toolbar_shows_update(&self) -> bool {
        self.changes_width >= 5 * ICON_BUTTON_WIDTH + PICKER_LINK_WIDTH
    }

    fn toolbar_repository_select(&self, buttons_width: u32, show_count: bool) -> (Value, u32) {
        let available = self.changes_width.saturating_sub(buttons_width);
        if available < SELECT_WIDTH {
            // At the host's narrowest width the chevron still opens the repository picker.
            return (
                json!({"type":"link","id":"repository-picker","text":"▾"}),
                0,
            );
        }
        let mut select = self.repository_select("repository", self.pick.as_deref());
        select["options"][0] = self.tr("All", "全部").into();
        if self.repositories.len() == 1 {
            select["value"] = 1.into();
        }
        let keep_folder =
            available >= SELECT_WIDTH + FOLDER_WIDTH + if show_count { 2 * GAPS } else { 0 };
        if !keep_folder {
            select["icon"] = Value::Null;
        }
        let spare = available - SELECT_WIDTH - if keep_folder { FOLDER_WIDTH } else { 0 };
        let title = select["options"][select["value"].as_u64().unwrap_or(0) as usize]
            .as_str()
            .unwrap_or_default();
        let label = label_width(title);
        let compact = label > spare;
        let gaps_room = if compact { spare } else { spare - label };
        let gap = (gaps_room / GAPS).min(4);
        select["tooltip"] = if self.pick.is_none() && self.repositories.len() != 1 {
            self.tr("All repositories", "全部仓库").into()
        } else {
            title.into()
        };
        if compact {
            select["value"] = Value::Null;
        }
        (select, gap)
    }

    pub(super) fn commit_card(&self) -> Value {
        json!({"type":"box","id":"commit-card","style":"card","gap":6,"children":[
            {"type":"input","id":"message","multiline":true,"value":self.message,
                "placeholder":self.tr("Commit message", "提交说明")},
            {"type":"box","direction":"row","gap":4,"children":[
                {"type":"button","id":"commit","text":format!("{} ({})", self.tr("Commit", "提交"), self.selected.len()),
                    "primary":true,"icon":"winc:git-commit","disabled":self.selected.is_empty() || self.job.is_some()},
                icon_button("messages", self.tr("Recent commit messages", "历史提交说明"), "winc:clock",
                    self.preferences.messages.is_empty() || self.job.is_some())
            ]}
        ]})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_controls_keep_their_place_at_narrow_widths() {
        let (_, input) = std::sync::mpsc::channel();
        let mut app = Workspace::new(Client::new(Vec::new(), input));
        let root = PathBuf::from("workspace/一个很长的仓库名称");
        app.repositories.insert(root.clone(), Repository::default());
        app.chinese = true;
        for width in [130, 150, 151, 164, 178, 179, 184, 192, 200, 216, 240, 280] {
            app.changes_width = width;
            let toolbar = app.toolbar();
            let controls = toolbar["children"].as_array().unwrap();
            let options = &controls[0];
            let select_width = if options["type"] == "link" {
                assert_eq!(options["id"], "repository-picker");
                PICKER_LINK_WIDTH
            } else {
                let label = options["value"]
                    .as_u64()
                    .and_then(|index| options["options"][index as usize].as_str());
                assert_eq!(options["options"][1], "一个很长的仓库名称");
                assert_eq!(options["tooltip"], "一个很长的仓库名称");
                SELECT_WIDTH
                    + label.map_or(0, label_width)
                    + if options["icon"].is_string() {
                        FOLDER_WIDTH
                    } else {
                        0
                    }
            };
            let buttons = &controls[1..];
            let used = select_width
                + buttons.len() as u32
                    * (ICON_BUTTON_WIDTH + toolbar["gap"].as_u64().unwrap() as u32);
            assert!(used <= width, "{used} exceeds {width}: {toolbar}");
            assert_eq!(
                buttons.iter().any(|button| button["id"] == "update"),
                width >= 151
            );
            assert_eq!(
                buttons.iter().any(|button| button["id"] == "history"),
                width >= 179
            );
            let layout = buttons
                .iter()
                .find(|button| button["id"] == "path-layout")
                .unwrap();
            assert_eq!(layout["compact"], true);
            assert_eq!(layout["disabled"], false);
            assert_eq!(layout["tooltip"], "切换到目录树");
            assert_eq!(layout["icon"], "winc:folder");
            assert_eq!(buttons.last().unwrap()["icon"], "icons/more.svg");
        }
        let repo = app.repositories.get_mut(&root).unwrap();
        repo.incoming
            .insert(root.join("new.txt"), xml::Incoming::Added);
        app.repositories
            .insert("workspace/another".into(), Repository::default());
        app.changes_width = 200;
        let toolbar = app.toolbar();
        assert_eq!(
            toolbar["children"]
                .as_array()
                .unwrap()
                .iter()
                .map(|node| node["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "repository",
                "update",
                "incoming-check",
                "history",
                "path-layout",
                "refresh",
                "manage"
            ]
        );
        assert_eq!(toolbar["children"][2]["primary"], true);
        assert_eq!(toolbar["children"][2]["compact"], true);
        app.pick = Some(root);
        app.changes_width = 280;
        let toolbar = app.toolbar();
        assert_eq!(toolbar["children"][2]["text"], "↓ 1");
        assert_eq!(toolbar["children"][2]["compact"], false);
        assert_eq!(toolbar["children"][2]["tooltip"], "更新工作副本 · ↓ 1");
        app.pick = Some("workspace/another".into());
        let toolbar = app.toolbar();
        assert_eq!(toolbar["children"][2]["tooltip"], "检查远端更新");
        assert!(toolbar["children"][2].get("primary").is_none());
        app.preferences.directory_tree = true;
        let toolbar = app.toolbar();
        assert_eq!(toolbar["children"][4]["icon"], "winc:list");
        assert_eq!(toolbar["children"][4]["tooltip"], "切换到平铺列表");
        assert_eq!(app.commit_card()["children"][0]["placeholder"], "提交说明");
    }
}
