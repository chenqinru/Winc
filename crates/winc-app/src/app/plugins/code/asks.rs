//! 插件请用户选择或输入：`winc/showPick` 用快速打开面板列出各项，`winc/showInput` 用插件输入
//! 对话框显示一个输入框，`winc/showConfirm` 弹出确认框，`winc/chooseFile` 和 `winc/saveFile` 弹出系统的打开和保存面板。
//!
//! 每个插件同时至多有一个在等待用户。选中、提交时立即应答，用户关掉面板或对话框、或别的内容
//! 取代了它时，[`App::code_tick`] 发现后应答 `null`。系统的打开面板由系统管理，选完或取消时
//! 应答 `{paths}`。进程停止时面板或对话框随之关闭，不再应答。

use winc_config::plugin::{Input, InputType};

use super::messages::{Reason, Request, plain};
use super::*;
use crate::app::input::palette::{needle, rate};
use crate::app::lifecycle::alert::{AlertButton, AlertHandle};
use crate::app::plugins::inputs::{PluginFieldKind, PluginInputField, PluginInputMode};
use crate::app::plugins::pages::MAX_FIELD_TEXT;

/// `winc/showPick` 最多的项数。
pub(super) const MAX_ITEMS: usize = 1000;
/// 标题最多保留的字符数。
pub(super) const MAX_TITLE: usize = 100;
/// 每项的文字和说明、输入框的提示最多保留的字符数。
pub(super) const MAX_LABEL: usize = 200;
/// 确认框正文的字符数上限。
pub(super) const MAX_CONFIRM_DETAIL: usize = 16_384;
const SHOW_CONFIRM: &str = "winc/showConfirm";
/// 插件已有选择或输入在等待用户、或 Winc 正显示别的列表或对话框时返回的错误码。
const ASK_BUSY: i32 = -32008;

/// 请用户选择或输入的请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ask {
    /// `winc/showPick`。
    Pick(PickRequest),
    /// `winc/showInput`。
    Input(InputRequest),
    /// `winc/showConfirm`。
    Confirm(ConfirmRequest),
    /// `winc/chooseFile`。
    Files(FilesRequest),
    /// `winc/saveFile`。
    SaveFile(SaveFileRequest),
}

/// `winc/chooseFile` 的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FilesRequest {
    /// 标题，没有时为空串。
    title: String,
    /// 只能选这些扩展名（不含点）的文件，为空时不限。
    extensions: Vec<String>,
    /// 是否可以多选。
    multiple: bool,
}

/// 打开面板中的一次选择：请求所属的进程和序号，以及面板的参数。
#[derive(Debug, Clone)]
pub(crate) struct FilesAsk {
    /// 所属插件。
    pub(crate) plugin: String,
    /// 请求所在进程的启动序号，进程重新启动后的结果被丢弃。
    pub(crate) generation: u64,
    /// 请求在进程中的序号。
    pub(crate) token: u64,
    /// 面板标题，没有时为空串。
    pub(crate) title: String,
    /// 只能选这些扩展名（不含点）的文件，为空时不限。
    pub(crate) extensions: Vec<String>,
    /// 是否可以多选。
    pub(crate) multiple: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SaveFileRequest {
    pub(crate) title: String,
    pub(crate) name: String,
    pub(crate) dir: Option<PathBuf>,
    pub(crate) extensions: Vec<String>,
}

/// 系统保存面板及其所属的插件请求。只返回用户确认的路径。
#[derive(Debug, Clone)]
pub(crate) struct SaveFileAsk {
    pub(crate) plugin: String,
    pub(crate) generation: u64,
    pub(crate) token: u64,
    pub(crate) request: SaveFileRequest,
}

/// 请求的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AskKind {
    Pick,
    Input,
    Confirm,
    Files,
}

/// `winc/showPick` 的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PickRequest {
    /// 标题。
    title: String,
    /// 各项的文字与说明，没有说明时为空串。
    items: Vec<(String, String)>,
    /// 筛选框的提示，空串表示用默认的提示。
    placeholder: String,
    /// 起初选中的项。
    selected: usize,
}

/// `winc/showInput` 的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InputRequest {
    /// 标题。
    title: String,
    /// 字段标签，空串表示使用默认标签。
    label: String,
    /// 起初的文字。
    value: String,
    /// 输入框的提示。
    placeholder: String,
    /// 是否遮盖输入的文字。
    password: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ConfirmRequest {
    title: String,
    detail: String,
    confirm: String,
    destructive: bool,
}

/// 由窗口持有，进程退出后仍能按身份关掉这个确认框。
pub(in crate::app) struct PendingConfirm {
    plugin: String,
    generation: u64,
    token: u64,
    alert: AlertHandle,
}

/// 进程正在等待用户的请求。
#[derive(Debug)]
pub(super) struct Asking {
    /// 请求在进程中的序号，面板或对话框据此对应到请求。
    token: u64,
    /// 请求的标识。
    pub(super) id: Json,
    /// 请求的种类。
    kind: AskKind,
}

#[cfg(test)]
impl Asking {
    pub(super) fn files_for_test(token: u64, id: Json) -> Self {
        Self {
            token,
            id,
            kind: AskKind::Files,
        }
    }
}

/// 快速打开面板中列出的插件选项。
#[derive(Debug, Clone)]
pub(crate) struct PluginPick {
    /// 所属插件。
    pub(crate) plugin: String,
    /// 对应的请求序号。
    pub(crate) token: u64,
    /// 面板右端的文字：标题和插件名称。
    pub(crate) hint: String,
    /// 筛选框的提示。
    pub(crate) placeholder: String,
    /// 各项的文字与说明。
    pub(crate) rows: Vec<(String, String)>,
}

/// `winc/chooseFile` 的应答。
fn files_result(paths: &[String]) -> Json {
    let list = paths.iter().cloned().map(Json::String).collect();
    Json::object([("paths", Json::Array(list))])
}

/// 读取 `params` 中的可选文字 `key`，控制字符换成空格并截取前 `max` 个字符。
fn optional_text(
    params: &Json,
    key: &'static str,
    max: usize,
    method: &'static str,
) -> Result<String, Reason> {
    match params.get(key) {
        None | Some(Json::Null) => Ok(String::new()),
        Some(Json::String(text)) => Ok(plain(text, max, false)),
        Some(_) => Err(Reason::BadParams { method, field: key }),
    }
}

/// 读取 `params` 中必需的标题。
fn title(params: &Json, method: &'static str) -> Result<String, Reason> {
    match params.get("title") {
        Some(Json::String(title)) => Ok(plain(title, MAX_TITLE, false).trim().to_owned()),
        _ => Err(Reason::BadParams {
            method,
            field: "title",
        }),
    }
}

/// 读取 `winc/showPick` 的参数：1 到 [`MAX_ITEMS`] 项，每项有非空的 `label` 和可选的 `detail`。
pub(super) fn show_pick(params: &Json) -> Result<Request, Reason> {
    let method = "winc/showPick";
    let bad = |field| Reason::BadParams { method, field };
    let title = title(params, method)?;
    let items = (params.get("items").and_then(Json::as_array))
        .filter(|items| (1..=MAX_ITEMS).contains(&items.len()))
        .ok_or_else(|| bad("items"))?;
    let items = (items.iter())
        .map(|item| {
            let label = (item.get("label").and_then(Json::as_str))
                .map(|label| plain(label, MAX_LABEL, false))
                .filter(|label| !label.trim().is_empty())
                .ok_or_else(|| bad("label"))?;
            let detail = optional_text(item, "detail", MAX_LABEL, method)?;
            Ok((label, detail))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let placeholder = optional_text(params, "placeholder", MAX_LABEL, method)?;
    let selected = match params.get("selected") {
        None | Some(Json::Null) => 0,
        Some(Json::Number(n)) if n.fract() == 0.0 && *n >= 0.0 && (*n as usize) < items.len() => {
            *n as usize
        }
        Some(_) => return Err(bad("selected")),
    };
    Ok(Request::Ask(Ask::Pick(PickRequest {
        title,
        items,
        placeholder,
        selected,
    })))
}

/// 扩展名个数上限。
pub(super) const MAX_EXTENSIONS: usize = 16;
/// 每个扩展名的字符数上限。
const MAX_EXTENSION: usize = 16;

/// 读取 `winc/chooseFile` 的参数：可选的 `title`、不含点的 `extensions` 和 `multiple`。
pub(super) fn choose_file(params: &Json) -> Result<Request, Reason> {
    let method = "winc/chooseFile";
    let title = optional_text(params, "title", MAX_TITLE, method)?;
    let extensions = extensions(params, method)?;
    let multiple = messages::optional_bool(params, method, "multiple")?.unwrap_or(false);
    Ok(Request::Ask(Ask::Files(FilesRequest {
        title: title.trim().to_owned(),
        extensions,
        multiple,
    })))
}

fn extensions(params: &Json, method: &'static str) -> Result<Vec<String>, Reason> {
    let bad = Reason::BadParams {
        method,
        field: "extensions",
    };
    match params.get("extensions") {
        None | Some(Json::Null) => Ok(Vec::new()),
        Some(Json::Array(items)) if items.len() <= MAX_EXTENSIONS => items
            .iter()
            .map(|item| {
                item.as_str()
                    .filter(|name| {
                        (1..=MAX_EXTENSION).contains(&name.len())
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
                    })
                    .map(str::to_ascii_lowercase)
                    .ok_or_else(|| bad.clone())
            })
            .collect(),
        Some(_) => Err(bad),
    }
}

pub(super) fn save_file(params: &Json) -> Result<Request, Reason> {
    let method = "winc/saveFile";
    let bad = |field| Reason::BadParams { method, field };
    let title = optional_text(params, "title", MAX_TITLE, method)?;
    let name = match params.get("defaultName") {
        None | Some(Json::Null) => String::new(),
        Some(Json::String(name))
            if name.len() <= 255
                && !matches!(name.as_str(), "." | "..")
                && !name.contains(['/', '\\', ':'])
                && !name.chars().any(char::is_control) =>
        {
            name.clone()
        }
        Some(_) => return Err(bad("defaultName")),
    };
    let dir = match params.get("defaultDir") {
        None | Some(Json::Null) => None,
        Some(value) => {
            let dir = value
                .as_str()
                .filter(|dir| super::place::valid_local_path(dir))
                .map(PathBuf::from)
                .filter(|path| path.is_absolute() && !winc_backend::is_remote(path))
                .ok_or_else(|| bad("defaultDir"))?;
            Some(dir)
        }
    };
    Ok(Request::Ask(Ask::SaveFile(SaveFileRequest {
        title: title.trim().to_owned(),
        name,
        dir,
        extensions: extensions(params, method)?,
    })))
}

/// 读取 `winc/showInput` 的参数。
pub(super) fn show_input(params: &Json) -> Result<Request, Reason> {
    let method = "winc/showInput";
    let title = title(params, method)?;
    let label = optional_text(params, "label", MAX_TITLE, method)?
        .trim()
        .to_owned();
    let value = match params.get("value") {
        None | Some(Json::Null) => String::new(),
        Some(Json::String(text)) => super::messages::editable_line(text, MAX_FIELD_TEXT),
        Some(_) => {
            return Err(Reason::BadParams {
                method,
                field: "value",
            });
        }
    };
    let placeholder = optional_text(params, "placeholder", MAX_LABEL, method)?;
    let password = messages::optional_bool(params, method, "password")?.unwrap_or(false);
    Ok(Request::Ask(Ask::Input(InputRequest {
        title,
        label,
        value,
        placeholder,
        password,
    })))
}

pub(super) fn show_confirm(params: &Json) -> Result<Request, Reason> {
    let title = title(params, SHOW_CONFIRM)?;
    if title.is_empty() {
        return Err(Reason::BadParams {
            method: SHOW_CONFIRM,
            field: "title",
        });
    }
    let detail = match params.get("detail") {
        None | Some(Json::Null) => String::new(),
        Some(Json::String(text)) => plain(text, MAX_CONFIRM_DETAIL, true),
        Some(_) => {
            return Err(Reason::BadParams {
                method: SHOW_CONFIRM,
                field: "detail",
            });
        }
    };
    let confirm = optional_text(params, "confirm", MAX_TITLE, SHOW_CONFIRM)?
        .trim()
        .to_owned();
    let destructive =
        messages::optional_bool(params, SHOW_CONFIRM, "destructive")?.unwrap_or(false);
    Ok(Request::Ask(Ask::Confirm(ConfirmRequest {
        title,
        detail,
        confirm,
        destructive,
    })))
}

fn confirm_result(confirmed: bool) -> Json {
    Json::object([("confirmed", Json::Bool(confirmed))])
}

impl App {
    /// 处理插件 `plugin` 的请求 `id`（方法 `method`）：显示面板或对话框，等用户选择或输入后应答。
    pub(super) fn code_ask(
        &mut self,
        plugin: &str,
        id: Json,
        method: &'static str,
        ask: Ask,
        received: Instant,
    ) {
        let Some(process) = (self.plugins.as_ref()).and_then(|p| p.code.running.get(plugin)) else {
            return;
        };
        let overlays = &self.overlays;
        #[cfg(target_os = "macos")]
        let confirm_blocked = matches!(ask, Ask::Confirm(_))
            && self
                .window
                .handle
                .as_deref()
                .is_some_and(crate::macos::has_sheet);
        #[cfg(not(target_os = "macos"))]
        let confirm_blocked = false;
        let failure = if process.asking.is_some() {
            Some(t!("plugin-log-code-ask-open"))
        } else if self.plugin_runtime.confirmation.is_some()
            || confirm_blocked
            || self.panels.name_input.is_some()
            || self.bars.goto_input.is_some()
            || (self.focus.is_field()
                && !matches!(ask, Ask::Files(_) | Ask::SaveFile(_))
                && !(self.focus == Focus::PageField
                    && self
                        .keyboard_page()
                        .and_then(|doc| self.plugin_page(doc))
                        .is_some_and(|p| p.plugin == plugin)))
            || overlays.alert.is_some()
            || overlays.project_icon_dialog.is_some()
            || overlays.picker.open
            || overlays.plugin_input.is_some()
            || overlays.form_dialog.is_some()
        {
            Some(t!("plugin-log-code-ask-busy"))
        } else {
            None
        };
        if let Some(text) = failure {
            return self.code_answer(plugin, id, method, Err((ASK_BUSY, text.to_owned())));
        }
        let Some(process) = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin))
        else {
            return;
        };
        if !process.take_interaction(received) {
            return self.code_answer(
                plugin,
                id,
                method,
                Err(super::editor::no_interaction(method)),
            );
        }
        process.tokens += 1;
        let token = process.tokens;
        let kind = match ask {
            Ask::Pick(_) => AskKind::Pick,
            Ask::Input(_) => AskKind::Input,
            Ask::Confirm(_) => AskKind::Confirm,
            Ask::Files(_) | Ask::SaveFile(_) => AskKind::Files,
        };
        let generation = process.generation;
        process.asking = Some(Asking { token, id, kind });
        match ask {
            Ask::Pick(request) => self.code_open_pick(plugin, token, request),
            Ask::Input(request) => self.code_open_input(plugin, token, request),
            Ask::Confirm(request) => self.code_open_confirm(plugin, generation, token, request),
            Ask::SaveFile(request) => {
                self.pick(crate::app::workspace::files::Pick::PluginSaveFile(
                    Box::new(SaveFileAsk {
                        plugin: plugin.into(),
                        generation,
                        token,
                        request,
                    }),
                ));
            }
            Ask::Files(request) => {
                let ask = FilesAsk {
                    plugin: plugin.to_owned(),
                    generation,
                    token,
                    title: request.title,
                    extensions: request.extensions,
                    multiple: request.multiple,
                };
                if !self.pick_files(ask) {
                    self.code_answer_ask(plugin, token, files_result(&[]));
                }
            }
        }
    }

    fn code_open_confirm(
        &mut self,
        plugin: &str,
        generation: u64,
        token: u64,
        request: ConfirmRequest,
    ) {
        let confirm = if request.confirm.is_empty() {
            t!("common-confirm")
        } else {
            &request.confirm
        };
        let confirm = if request.destructive {
            AlertButton::destructive(confirm)
        } else {
            AlertButton::new(confirm)
        };
        let name = plugin.to_owned();
        let alert = self.present_tracked_alert(
            &request.title,
            &request.detail,
            vec![confirm, AlertButton::cancel(t!("common-cancel"))],
            None,
            move |index, _| {
                Some(UserEvent::PluginConfirm(
                    name.clone(),
                    generation,
                    token,
                    index == Some(0),
                ))
            },
        );
        if let Some(alert) = alert {
            self.plugin_runtime.confirmation = Some(PendingConfirm {
                plugin: plugin.to_owned(),
                generation,
                token,
                alert,
            });
        } else {
            self.code_answer_ask(plugin, token, confirm_result(false));
        }
    }

    pub(in crate::app) fn code_confirm_finished(
        &mut self,
        plugin: &str,
        generation: u64,
        token: u64,
        confirmed: bool,
    ) {
        if self.plugin_runtime.confirmation.as_ref().is_none_or(|ask| {
            ask.plugin != plugin || ask.generation != generation || ask.token != token
        }) {
            return;
        }
        self.plugin_runtime.confirmation = None;
        if !self.code_native_ask_current(plugin, generation, token) {
            return;
        }
        if confirmed {
            self.code_interacted(plugin);
        }
        self.code_answer_ask(plugin, token, confirm_result(confirmed));
    }

    /// 在快速打开面板中列出插件 `plugin` 的选项，`token` 为请求的序号。
    fn code_open_pick(&mut self, plugin: &str, token: u64, request: PickRequest) {
        let name = self.plugin_display_name(plugin);
        let hint = match request.title.as_str() {
            "" => name,
            title => t!("plugin-pick-hint", title = title, name = name),
        };
        let placeholder = match request.placeholder.as_str() {
            "" => t!("plugin-pick-placeholder").to_owned(),
            placeholder => placeholder.to_owned(),
        };
        self.dismiss_lsp_completion();
        let doc = self.editor.active().map(|doc| doc.id);
        let picker = &mut self.overlays.picker;
        picker.compare_file = None;
        picker.log_choices = None;
        picker.tab_windows = None;
        picker.mode = crate::app::workspace::picker::PickerMode::Plugin(PluginPick {
            plugin: plugin.to_owned(),
            token,
            hint,
            placeholder,
            rows: request.items,
        });
        picker.open = true;
        picker.doc = doc;
        picker.input.set_text("");
        self.set_focus(Focus::Picker);
        self.picker_refresh();
        self.overlays.picker.selected = request.selected;
        self.picker_reveal();
        self.relayout();
        self.reset_blink();
        self.request_redraw();
    }

    /// 按筛选框中的文字列出插件选项中文字或说明相符的项。
    pub(in crate::app) fn code_pick_refresh(&mut self) {
        let query = needle(self.overlays.picker.input.text());
        let Some(pick) = self.overlays.picker.plugin() else {
            return;
        };
        let mut hits: Vec<(u32, usize)> = (pick.rows.iter().enumerate())
            .filter_map(|(index, (label, detail))| {
                let score = match query.is_empty() {
                    true => Some(0),
                    false => [label, detail]
                        .into_iter()
                        .filter_map(|text| rate(&query, text))
                        .min(),
                };
                score.map(|score| (score, index))
            })
            .collect();
        hits.sort_unstable();
        self.overlays.picker.hits = hits.into_iter().map(|(_, index)| index).collect();
    }

    /// 选中了插件选项中的一项：关闭面板，应答这一项在请求中的序号。
    pub(in crate::app) fn code_pick_accept(&mut self) {
        let picker = &mut self.overlays.picker;
        let Some(&index) = picker.hits.get(picker.selected) else {
            return;
        };
        let Some(pick) = picker.take_plugin() else {
            return;
        };
        self.close_picker();
        self.code_interacted(&pick.plugin);
        let result = Json::object([("index", Json::Number(index as f64))]);
        self.code_answer_ask(&pick.plugin, pick.token, result);
    }

    /// 用插件输入对话框显示插件 `plugin` 请求的输入框，`token` 为请求的序号。
    fn code_open_input(&mut self, plugin: &str, token: u64, request: InputRequest) {
        let (kind, default_label) = match request.password {
            true => (InputType::Secret, t!("plugin-input-password")),
            false => (InputType::Text, t!("plugin-input-value")),
        };
        let spec = Input {
            key: "value".to_owned(),
            title: if request.label.is_empty() {
                default_label.to_owned()
            } else {
                request.label
            },
            description: String::new(),
            kind,
            default: None,
            required: false,
            remember: false,
            placeholder: request.placeholder,
            constraints: Default::default(),
            options: Vec::new(),
            option_labels: Vec::new(),
            extensions: Vec::new(),
            flag: None,
            discover: None,
        };
        let value = Json::String(request.value);
        let field = PluginInputField::new(PluginFieldKind::Input, spec, Some(&value), None, false);
        let name = self.plugin_display_name(plugin);
        self.show_plugin_input_dialog(
            plugin.to_owned(),
            name,
            request.title,
            PluginInputMode::Ask(token),
            None,
            None,
            vec![field],
            false,
            false,
        );
    }

    /// 用户在插件 `plugin` 请求的输入框中提交了 `value`，`token` 为请求的序号。
    pub(in crate::app) fn code_input_submitted(&mut self, plugin: &str, token: u64, value: &str) {
        self.code_interacted(plugin);
        let result = Json::object([("value", Json::String(value.to_owned()))]);
        self.code_answer_ask(plugin, token, result);
    }

    /// 系统的打开面板返回了：授权插件读取选中的文件并应答 `{paths}`。取消、没能弹出面板或面板
    /// 不可用时 `paths` 为空，不可用时另有提示。进程已重新启动或请求已取消时不做什么。
    pub(in crate::app) fn code_files_picked(
        &mut self,
        ask: &FilesAsk,
        result: Result<Vec<PathBuf>, Option<String>>,
    ) {
        if !self.code_native_ask_current(&ask.plugin, ask.generation, ask.token) {
            return;
        }
        let paths = match result {
            Ok(paths) => super::user_files::usable(&paths),
            Err(error) => {
                self.notify(
                    NoticeKind::Error,
                    match error {
                        Some(error) => t!("workspace-picker-failed", error = error),
                        None => t!("workspace-picker-unavailable").to_owned(),
                    },
                );
                Vec::new()
            }
        };
        let paths = if paths.is_empty() {
            Vec::new()
        } else {
            self.code_interacted(&ask.plugin);
            self.code_grant_files(&ask.plugin, &paths)
        };
        self.code_answer_ask(&ask.plugin, ask.token, files_result(&paths));
    }

    pub(in crate::app) fn code_save_file_picked(
        &mut self,
        ask: &SaveFileAsk,
        path: Option<PathBuf>,
    ) {
        if !self.code_native_ask_current(&ask.plugin, ask.generation, ask.token) {
            return;
        }
        let result = path
            .filter(|path| path.is_absolute() && !winc_backend::is_remote(path))
            .and_then(|path| path.into_os_string().into_string().ok())
            .filter(|path| super::place::valid_local_path(path))
            .map_or(Json::Null, Json::String);
        if result != Json::Null {
            self.code_interacted(&ask.plugin);
        }
        self.code_answer_ask(&ask.plugin, ask.token, result);
    }

    fn code_native_ask_current(&self, plugin: &str, generation: u64, token: u64) -> bool {
        self.plugins
            .as_ref()
            .and_then(|p| p.code.running.get(plugin))
            .is_some_and(|process| {
                process.generation == generation
                    && process
                        .asking
                        .as_ref()
                        .is_some_and(|asking| asking.token == token)
            })
    }

    /// 以 `result` 应答插件 `plugin` 序号为 `token` 的请求。请求已应答过或进程已停止时不做什么。
    fn code_answer_ask(&mut self, plugin: &str, token: u64, result: Json) {
        let process = (self.plugins.as_mut()).and_then(|p| p.code.running.get_mut(plugin));
        let Some(process) = process else {
            return;
        };
        if process
            .asking
            .as_ref()
            .is_none_or(|asking| asking.token != token)
        {
            return;
        }
        if let Some(asking) = process.asking.take() {
            process.send(messages::response(asking.id, result), Instant::now());
        }
    }

    /// 插件 `plugin` 是否仍在等待序号为 `token` 的请求。
    fn code_asking(&self, plugin: &str, token: u64) -> bool {
        (self.plugins.as_ref())
            .and_then(|p| p.code.running.get(plugin))
            .and_then(|process| process.asking.as_ref())
            .is_some_and(|asking| asking.token == token)
    }

    /// 让面板、对话框与进程等待的请求一致：进程已不再等待时关闭面板或对话框，不应答。面板或
    /// 对话框已不在显示时应答 `null`。没有这样的面板、对话框和请求时立即返回。
    pub(super) fn code_asks_tick(&mut self) {
        if let Some(ask) = &self.plugin_runtime.confirmation {
            if !self.code_native_ask_current(&ask.plugin, ask.generation, ask.token) {
                let ask = self.plugin_runtime.confirmation.take().unwrap();
                self.dismiss_tracked_alert(ask.alert);
            } else if self.tracked_alert_replaced(&ask.alert) {
                let ask = self.plugin_runtime.confirmation.take().unwrap();
                self.code_answer_ask(&ask.plugin, ask.token, confirm_result(false));
            }
        }
        let pick = (self.overlays.picker.plugin()).map(|p| (p.plugin.clone(), p.token));
        if let Some((plugin, token)) = pick
            && !self.code_asking(&plugin, token)
        {
            self.close_picker();
        }
        let input = self
            .overlays
            .plugin_input
            .as_ref()
            .and_then(|dialog| match dialog.mode {
                PluginInputMode::Ask(token) => Some((dialog.plugin_id.clone(), token)),
                _ => None,
            });
        if let Some((plugin, token)) = input
            && !self.code_asking(&plugin, token)
        {
            self.close_plugin_input();
        }
        let Some(plugins) = self.plugins.as_ref() else {
            return;
        };
        let picker = &self.overlays.picker;
        let shown_pick = (picker.plugin()).filter(|_| picker.open);
        let shown_input = self.overlays.plugin_input.as_ref();
        let shown = |plugin: &str, asking: &Asking| match asking.kind {
            AskKind::Pick => {
                shown_pick.is_some_and(|p| p.plugin == plugin && p.token == asking.token)
            }
            AskKind::Input => shown_input.is_some_and(|dialog| {
                dialog.plugin_id == plugin
                    && matches!(dialog.mode, PluginInputMode::Ask(token) if token == asking.token)
            }),
            AskKind::Files | AskKind::Confirm => true,
        };
        let gone: Vec<(String, u64, bool)> = (plugins.code.running.iter())
            .filter_map(|(plugin, process)| {
                let asking = process.asking.as_ref()?;
                (!shown(plugin, asking))
                    .then(|| (plugin.clone(), asking.token, asking.kind == AskKind::Pick))
            })
            .collect();
        for (plugin, token, pick) in gone {
            let key = if pick { "index" } else { "value" };
            self.code_answer_ask(&plugin, token, Json::object([(key, Json::Null)]));
        }
    }
}

#[cfg(test)]
mod confirm_tests {
    use super::*;
    use winit::keyboard::{Key, NamedKey};

    const PLUGIN: &str = "fixture.confirm";
    const OTHER: &str = "fixture.other";
    const CONFIRM: &str = r#"{"id":1,"method":"winc/showConfirm","params":{"title":"Replace file?","detail":"Path\r\nEffect","confirm":"Replace","destructive":true}}"#;

    fn running() -> App {
        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        app.plugins = Some(Box::default());
        app.code_fake_start(PLUGIN, "test");
        app
    }

    fn last_reply(app: &mut App, plugin: &str) -> Json {
        let reply = app.code_fake_sent(plugin).pop().unwrap();
        Json::parse(&reply).unwrap()
    }

    #[test]
    fn confirm_parameters_are_bounded_and_preserve_detail_lines() {
        let params = Json::object([
            ("title", Json::String("x".repeat(MAX_TITLE + 5))),
            (
                "detail",
                Json::String(format!("a\r\n{}", "b".repeat(MAX_CONFIRM_DETAIL))),
            ),
            ("confirm", Json::String("   ".into())),
        ]);
        let Ok(Request::Ask(Ask::Confirm(request))) = show_confirm(&params) else {
            panic!("expected confirmation request");
        };
        assert_eq!(request.title.len(), MAX_TITLE);
        assert!(request.detail.starts_with("a\n"));
        assert_eq!(request.detail.len(), MAX_CONFIRM_DETAIL);
        assert!(request.confirm.is_empty());
        assert!(!request.destructive);
        for invalid in [
            r#"{}"#,
            r#"{"title":" "}"#,
            r#"{"title":"Valid","detail":[]}"#,
            r#"{"title":"Valid","confirm":true}"#,
            r#"{"title":"Valid","destructive":"true"}"#,
        ] {
            assert!(
                show_confirm(&Json::parse(invalid).unwrap()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn confirm_checks_interaction_and_refreshes_it_only_on_accept() {
        let mut app = running();
        app.code_message(PLUGIN, CONFIRM);
        assert_eq!(
            last_reply(&mut app, PLUGIN)
                .get("error")
                .unwrap()
                .get("code"),
            Some(&Json::Number(-32004.0))
        );
        assert!(app.overlays.alert.is_none());
        app.code_fake_start(OTHER, "test");

        for (key, confirmed) in [(NamedKey::Escape, false), (NamedKey::Enter, true)] {
            app.code_interacted(PLUGIN);
            app.code_message(PLUGIN, CONFIRM);
            let alert = app.overlays.alert.as_ref().unwrap();
            assert_eq!(alert.message, "Replace file?");
            assert_eq!(alert.detail, "Path\nEffect");
            assert_eq!(alert.buttons[0].title, "Replace");
            assert!(alert.buttons[0].destructive);
            assert!(app.code_fake_sent(PLUGIN).is_empty());

            app.code_interacted(OTHER);
            app.code_message(
                OTHER,
                r#"{"id":2,"method":"winc/showInput","params":{"title":"Another request"}}"#,
            );
            assert_eq!(
                last_reply(&mut app, OTHER)
                    .get("error")
                    .unwrap()
                    .get("code"),
                Some(&Json::Number(f64::from(ASK_BUSY)))
            );
            assert!(app.alert_key(&Key::Named(key), false));
            assert_eq!(
                last_reply(&mut app, PLUGIN).get("result"),
                Some(&confirm_result(confirmed))
            );
            assert!(app.overlays.alert.is_none());
            let process = app
                .plugins
                .as_mut()
                .unwrap()
                .code
                .running
                .get_mut(PLUGIN)
                .unwrap();
            assert_eq!(process.take_interaction(Instant::now()), confirmed);
        }

        app.code_interacted(PLUGIN);
        app.code_message(
            PLUGIN,
            r#"{"id":3,"method":"winc/showConfirm","params":{"title":"Proceed?","confirm":""}}"#,
        );
        let alert = app.overlays.alert.as_ref().unwrap();
        assert_eq!(alert.buttons[0].title, t!("common-confirm"));
        assert!(!alert.buttons[0].destructive);
    }

    #[test]
    fn cancelled_stopped_and_replaced_confirms_release_only_their_alert() {
        let mut app = running();
        app.code_interacted(PLUGIN);
        app.code_message(PLUGIN, CONFIRM);
        app.code_message(PLUGIN, r#"{"method":"$/cancelRequest","params":{"id":1}}"#);
        let (code, _) = host::cancelled();
        assert_eq!(
            last_reply(&mut app, PLUGIN)
                .get("error")
                .unwrap()
                .get("code"),
            Some(&Json::Number(f64::from(code)))
        );
        assert!(app.overlays.alert.is_none());
        assert!(app.plugin_runtime.confirmation.is_none());

        app.code_interacted(PLUGIN);
        app.code_message(PLUGIN, CONFIRM);
        app.overlays.alert = None;
        assert!(app.show_alert(
            "Another dialog",
            "",
            vec![AlertButton::cancel("Close")],
            None,
            |_, _| None
        ));
        app.code_asks_tick();
        assert_eq!(
            last_reply(&mut app, PLUGIN).get("result"),
            Some(&confirm_result(false))
        );
        assert_eq!(
            app.overlays.alert.as_ref().unwrap().message,
            "Another dialog"
        );
        assert!(app.alert_key(&Key::Named(NamedKey::Escape), false));

        app.code_interacted(PLUGIN);
        app.code_message(PLUGIN, CONFIRM);
        let ask = app.plugin_runtime.confirmation.as_ref().unwrap();
        let (generation, token) = (ask.generation, ask.token);
        app.code_fake_stop(PLUGIN);
        assert!(app.overlays.alert.is_none());
        assert!(app.plugin_runtime.confirmation.is_none());
        app.code_fake_start(PLUGIN, "test");
        app.code_interacted(PLUGIN);
        app.code_message(PLUGIN, CONFIRM);
        app.code_confirm_finished(PLUGIN, generation, token, true);
        assert!(app.overlays.alert.is_some());
        assert!(app.code_fake_sent(PLUGIN).is_empty());
    }
}

#[cfg(test)]
mod save_file_tests {
    use super::*;

    #[test]
    fn save_file_accepts_native_defaults_and_rejects_paths_as_names() {
        let dir = tempfile::tempdir().unwrap();
        let params = Json::object([
            ("title", Json::String("Export archive".into())),
            ("defaultName", Json::String("资料.zip".into())),
            (
                "defaultDir",
                Json::String(dir.path().to_str().unwrap().into()),
            ),
            ("extensions", Json::Array(vec![Json::String("ZIP".into())])),
        ]);
        assert_eq!(
            save_file(&params),
            Ok(Request::Ask(Ask::SaveFile(SaveFileRequest {
                title: "Export archive".into(),
                name: "资料.zip".into(),
                dir: Some(dir.path().to_path_buf()),
                extensions: vec!["zip".into()],
            })))
        );
        for invalid in [
            r#"{"defaultName":"../archive.zip"}"#,
            r#"{"defaultName":"sub\\archive.zip"}"#,
            r#"{"defaultDir":"relative"}"#,
            r#"{"extensions":[".zip"]}"#,
        ] {
            assert!(
                save_file(&Json::parse(invalid).unwrap()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn save_file_refreshes_interaction_only_for_a_valid_path_without_granting_file_access() {
        let plugin = "fixture.saver";
        let mut app = App::for_test(
            winc_editor::Editor::default(),
            winc_config::Config::default(),
        );
        app.plugins = Some(Box::default());
        app.code_fake_start(plugin, "test");
        let message = r#"{"id":1,"method":"winc/saveFile","params":{"defaultName":"archive.zip"}}"#;
        app.code_message(plugin, message);
        assert!(
            app.code_fake_sent(plugin)
                .iter()
                .any(|reply| reply.contains("-32004"))
        );

        // The offscreen app has no system panel. It should immediately behave as if cancelled.
        app.code_interacted(plugin);
        app.code_message(plugin, message);
        assert!(
            app.code_fake_sent(plugin)
                .iter()
                .any(|reply| reply.contains("\"result\":null"))
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.zip");
        std::fs::write(&path, "existing file").unwrap();
        let request = SaveFileRequest {
            title: "Export".into(),
            name: "new.zip".into(),
            dir: Some(dir.path().to_path_buf()),
            extensions: vec!["zip".into()],
        };
        for (token, selected, confirmed) in [
            (8, None, false),
            (9, Some(PathBuf::from("relative.zip")), false),
            (10, Some(path.clone()), true),
        ] {
            let process = app
                .plugins
                .as_mut()
                .unwrap()
                .code
                .running
                .get_mut(plugin)
                .unwrap();
            process.asking = Some(Asking::files_for_test(token, Json::Number(token as f64)));
            let ask = SaveFileAsk {
                plugin: plugin.into(),
                token,
                generation: process.generation,
                request: request.clone(),
            };
            let stale = SaveFileAsk {
                generation: ask.generation + 1,
                ..ask.clone()
            };
            app.code_save_file_picked(&stale, Some(path.clone()));
            assert!(app.code_fake_sent(plugin).is_empty());
            app.on_picked(
                crate::app::workspace::files::Pick::PluginSaveFile(Box::new(ask)),
                selected.clone(),
            );
            let reply = app.code_fake_sent(plugin).pop().unwrap();
            let reply = Json::parse(&reply).unwrap();
            let expected = if confirmed {
                Json::String(path.to_str().unwrap().into())
            } else {
                Json::Null
            };
            assert_eq!(reply.get("result"), Some(&expected));
            let process = app
                .plugins
                .as_mut()
                .unwrap()
                .code
                .running
                .get_mut(plugin)
                .unwrap();
            assert_eq!(process.take_interaction(Instant::now()), confirmed);
            assert!(!app.code_user_file(plugin, &path));
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), "existing file");
    }
}
