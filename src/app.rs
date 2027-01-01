//! Application state and event handlers for the standalone quote agent.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Bounds, ClipboardItem, Context, Entity, FocusHandle, MouseButton, MouseDownEvent, Pixels,
    Point, ScrollHandle, Subscription, Task, TextLayout, Window, point, prelude::*, px,
};
use quote_agent::agent::{AgentTurn, ModelRoute, built_in_models, fetch_models, run_turn};
use quote_agent::quote::{AddItemInput, QuoteBook, QuoteResult, validate_price};
use quote_agent::service::{
    AppConfig, AppPaths, Backend, ChatMessage, DEFAULT_MODEL, DEFAULT_REASONING_EFFORT,
    LayoutPrefs, Session, default_session, derive_title, effort_label, is_deepseek_endpoint,
    new_id, normalize_reasoning_effort, now_string,
};

use crate::actions::{Copy, Dismiss};
use crate::input::{InputEvent, TextInput};
use crate::textarea::{Textarea, TextareaEvent};

mod views;

pub(crate) const SIDEBAR_WIDTH: f32 = 220.0;
pub(crate) const SIDEBAR_MIN_WIDTH: f32 = 168.0;
pub(crate) const SIDEBAR_MAX_WIDTH: f32 = 320.0;
pub(crate) const CHAT_MIN_WIDTH: f32 = 380.0;
pub(crate) const CHAT_MAX_WIDTH: f32 = 560.0;
pub(crate) const CHAT_WIDTH_RATIO: f32 = 0.43;
/// The quote pane never gets squeezed below this while dragging a divider.
pub(crate) const RIGHT_MIN_WIDTH: f32 = 400.0;
pub(crate) const SHELL_GUTTER: f32 = 12.0;
pub(crate) const PANE_GAP: f32 = 12.0;

/// Which pane a draggable divider widens: the gap between sidebar and chat
/// resizes the sidebar, the gap between chat and the quote pane resizes chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizePane {
    Sidebar,
    Chat,
}

/// The three pane widths actually rendered for a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PaneWidths {
    pub sidebar: f32,
    pub chat: f32,
    pub right: f32,
}

/// An in-flight divider drag: where the pointer went down and the widths at
/// that moment, so every move is computed from the drag origin (no drift).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaneResizeDrag {
    pane: ResizePane,
    start_x: f32,
    start: PaneWidths,
}

/// Resolve the three pane widths for `viewport_width`.
///
/// Without manual widths (fresh install or after double-clicking a divider) the
/// chat takes 43% of the space next to the sidebar, clamped to 380–560px, and
/// the quote pane gets the rest — the original responsive ratio. With manual
/// widths the dragged value wins and is clamped so every pane stays usable:
/// sidebar 168–320px (less if the window is narrow), chat at least 380px, quote
/// pane at least 400px. The quote pane always absorbs the leftover width, so
/// shrinking the window never pushes anything off-screen.
pub(crate) fn resolve_panes(viewport_width: f32, prefs: &LayoutPrefs) -> PaneWidths {
    let viewport = if viewport_width.is_finite() {
        viewport_width.max(0.0)
    } else {
        0.0
    };
    let sidebar_room =
        viewport - SHELL_GUTTER * 2.0 - PANE_GAP - CHAT_MIN_WIDTH - RIGHT_MIN_WIDTH;
    let sidebar_max = SIDEBAR_MAX_WIDTH.min(sidebar_room).max(SIDEBAR_MIN_WIDTH);
    let sidebar = prefs
        .sidebar_width
        .filter(|width| width.is_finite())
        .unwrap_or(SIDEBAR_WIDTH)
        .clamp(SIDEBAR_MIN_WIDTH, sidebar_max);
    let outer = (viewport - sidebar - SHELL_GUTTER * 2.0).max(0.0);
    let chat_max = (outer - PANE_GAP - RIGHT_MIN_WIDTH).max(CHAT_MIN_WIDTH);
    let chat = match prefs.chat_width.filter(|width| width.is_finite()) {
        Some(width) => width.clamp(CHAT_MIN_WIDTH, chat_max),
        None => (outer * CHAT_WIDTH_RATIO)
            .clamp(CHAT_MIN_WIDTH, CHAT_MAX_WIDTH)
            .min(chat_max),
    };
    let right = (outer - chat - PANE_GAP).max(0.0);
    PaneWidths {
        sidebar,
        chat,
        right,
    }
}

/// Default (automatic) chat and quote widths for a viewport — kept as a small
/// helper for tests and callers that only care about the two work panes.
#[cfg(test)]
pub(crate) fn workspace_columns(viewport_width: f32) -> (f32, f32) {
    let panes = resolve_panes(viewport_width, &LayoutPrefs::default());
    (panes.chat, panes.right)
}

/// Thinking levels offered for a model. DeepSeek endpoints (or models in the
/// `deepseek-*` family) support reasoning_effort; generic OpenAI-compatible
/// models use the server default and hide the selector.
pub(crate) fn supported_efforts(
    routes: &[ModelRoute],
    base_url: &str,
    model: &str,
) -> Option<Vec<String>> {
    let model = model.trim();
    let deepseek_family =
        is_deepseek_endpoint(base_url) || model.to_ascii_lowercase().starts_with("deepseek-");
    if !deepseek_family {
        return None;
    }
    if let Some(route) = routes.iter().find(|route| route.id == model) {
        if !route.effort_levels.is_empty() {
            return Some(route.effort_levels.clone());
        }
    }
    Some(vec![
        "low".to_string(),
        "high".to_string(),
        "max".to_string(),
    ])
}

/// Keep the selected effort if the model supports it; otherwise fall back to
/// the route's default or its first supported level. `none` (thinking off) is
/// always valid.
pub(crate) fn normalize_effort_for_model(
    routes: &[ModelRoute],
    base_url: &str,
    model: &str,
    requested: &str,
) -> String {
    let current = normalize_reasoning_effort(requested);
    let Some(levels) = supported_efforts(routes, base_url, model) else {
        return current;
    };
    if current == "none" || levels.contains(&current) {
        return current;
    }
    routes
        .iter()
        .find(|route| route.id == model)
        .and_then(|route| route.default_effort.clone())
        .filter(|level| levels.contains(level))
        .or_else(|| levels.first().cloned())
        .unwrap_or(current)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RightTab {
    Catalog,
    Quote,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Modal {
    AddItem,
    EditItem(String),
    DeleteItem(String),
    RenameModel(String),
    DeleteModel(String),
    WorkList,
    ModelPicker,
    Settings,
    Usage(String),
}

/// One measurable reply block and its byte range in the message's plain text.
pub(crate) struct ReplyBlockHit {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) layout: Rc<RefCell<Option<TextLayout>>>,
}

/// The single active mouse selection inside a message: an assistant reply
/// (offered as "引用文本") or a sent user message (offered as "复制选中").
pub(crate) struct InlineQuoteState {
    pub(crate) message_id: String,
    pub(crate) full_text: String,
    pub(crate) blocks: Rc<RefCell<Vec<ReplyBlockHit>>>,
    pub(crate) selection: Option<Range<usize>>,
    pub(crate) anchor: Option<usize>,
    pub(crate) dragging: bool,
    /// Window position of the mouse-up that finished the drag; the floating
    /// "复制选中" pill anchors next to it.
    pub(crate) popup: Option<Point<Pixels>>,
}

/// A selected assistant excerpt waiting to be sent with the user's next message.
#[derive(Clone)]
pub(crate) struct PendingQuote {
    pub(crate) text: String,
    pub(crate) time: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    Success,
    Error,
}

#[derive(Clone)]
pub(crate) struct Notice {
    pub text: String,
    pub kind: NoticeKind,
}

pub struct MainView {
    pub(crate) backend: Backend,
    pub(crate) sessions: Vec<Session>,
    pub(crate) active_id: String,
    pub(crate) book: QuoteBook,
    pub(crate) work_list: String,
    pub(crate) quote_result: QuoteResult,
    pub(crate) saved_at: Option<String>,
    pub(crate) right_tab: RightTab,
    /// User-dragged pane widths from `layout.json`; `None` fields auto-fit.
    pub(crate) layout_prefs: LayoutPrefs,
    /// Active divider drag (sidebar or chat), if any.
    pub(crate) resize_drag: Option<PaneResizeDrag>,
    /// `None` shows the model index; `Some(model.id)` shows that model's items.
    pub(crate) selected_model: Option<String>,
    pub(crate) editing_item: Option<String>,
    pub(crate) modal: Option<Modal>,
    pub(crate) form_error: Option<String>,
    pub(crate) settings_error: Option<String>,
    pub(crate) model_routes: Vec<ModelRoute>,
    pub(crate) routes_loading: bool,
    pub(crate) routes_live: bool,
    pub(crate) routes_error: Option<String>,
    pub(crate) routes_base_url: String,
    pub(crate) routes_request_id: u64,
    pub(crate) settings_effort: String,
    pub(crate) settings_custom_model: bool,
    pub(crate) sending: bool,
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<Notice>,
    pub(crate) flash_item: Option<String>,
    pub(crate) inline_quote: Option<InlineQuoteState>,
    pub(crate) pending_quotes: Vec<PendingQuote>,
    /// Focus target used while a message selection is active so that Ctrl+C
    /// copies the selected text instead of going to the composer.
    pub(crate) selection_focus: FocusHandle,
    /// Last pointer position while drag-selecting in a message; drives the
    /// edge auto-scroll loop.
    drag_scroll_pointer: Option<Point<Pixels>>,
    drag_scroll_running: bool,
    drag_scroll_task: Task<()>,

    pub(crate) chat_input: Entity<Textarea>,
    pub(crate) search_input: Entity<TextInput>,
    pub(crate) price_input: Entity<TextInput>,
    pub(crate) add_model: Entity<TextInput>,
    pub(crate) add_category: Entity<TextInput>,
    pub(crate) add_item: Entity<TextInput>,
    pub(crate) add_color: Entity<TextInput>,
    pub(crate) add_price: Entity<TextInput>,
    pub(crate) add_remark: Entity<TextInput>,
    pub(crate) edit_item: Entity<TextInput>,
    pub(crate) edit_color: Entity<TextInput>,
    pub(crate) edit_price: Entity<TextInput>,
    pub(crate) edit_remark: Entity<TextInput>,
    pub(crate) model_name_input: Entity<TextInput>,
    pub(crate) worklist_input: Entity<Textarea>,
    pub(crate) settings_key: Entity<TextInput>,
    pub(crate) settings_base: Entity<TextInput>,
    pub(crate) settings_model: Entity<TextInput>,

    pub(crate) messages_scroll: ScrollHandle,
    pub(crate) catalog_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl MainView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let paths = AppPaths::discover();
        let backend = Backend::open(paths).unwrap_or_else(|error| {
            panic!("无法读取本地报价数据：{error}\n请检查 data/quote-data.json 是否是有效的报价库。")
        });

        let mut sessions = backend.load_sessions();
        if sessions.is_empty() {
            sessions.push(default_session());
            let _ = backend.save_sessions(&sessions);
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let active_id = sessions[0].id.clone();

        let book = backend.book_snapshot();
        let work_list = backend.work_list();
        let quote_result = backend.quote_current();
        let layout_prefs = backend.layout_prefs();

        let selection_focus = cx.focus_handle();

        let chat_input = cx.new(|cx| {
            Textarea::new(
                "给 Pima 发消息，或直接粘贴一份维修清单…",
                1,
                5,
                true,
                "ChatInput",
                window,
                cx,
            )
        });
        let search_input = cx.new(|cx| TextInput::new("搜索型号、项目或颜色", cx));
        let price_input = cx.new(|cx| TextInput::new("新的价格", cx));

        let add_model = cx.new(|cx| TextInput::new("如 GT6/46 或 GT7/42", cx));
        let add_category = cx.new(|cx| TextInput::new("新型号必填，如 GT系列", cx));
        let add_item = cx.new(|cx| TextInput::new("如 更换外屏 / 更换中框组件", cx));
        let add_color = cx.new(|cx| TextInput::new("选填，如 黑色", cx));
        let add_price = cx.new(|cx| TextInput::new("大于 0，如 80", cx));
        let add_remark = cx.new(|cx| TextInput::new("选填，如 全新原装", cx));

        let edit_item = cx.new(|cx| TextInput::new("维修项目", cx));
        let edit_color = cx.new(|cx| TextInput::new("选填，如 黑色", cx));
        let edit_price = cx.new(|cx| TextInput::new("价格", cx));
        let edit_remark = cx.new(|cx| TextInput::new("选填备注", cx));
        let model_name_input = cx.new(|cx| TextInput::new("型号名称，如 GT6/46", cx));

        let worklist_input = cx.new(|cx| {
            Textarea::new(
                "每行一条：型号 颜色 序列号 项目 [金额]",
                6,
                12,
                false,
                "WorklistInput",
                window,
                cx,
            )
        });

        let settings_key = cx.new(|cx| TextInput::new("sk-…", cx));
        let settings_base = cx.new(|cx| TextInput::new("https://api.deepseek.com", cx));
        let settings_model = cx.new(|cx| TextInput::new("deepseek-flash", cx));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &chat_input,
            window,
            |this, _, event: &TextareaEvent, window, cx| {
                if matches!(event, TextareaEvent::Submitted) {
                    this.send_message(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &price_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Submitted) {
                    this.save_inline_price(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &add_model,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Submitted) {
                    this.save_add_form(window, cx);
                }
            },
        ));
        for input in [
            &add_category,
            &add_item,
            &add_color,
            &add_price,
            &add_remark,
            &edit_item,
            &edit_color,
            &edit_price,
            &edit_remark,
            &model_name_input,
            &settings_key,
            &settings_base,
            &settings_model,
        ] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if !matches!(event, InputEvent::Submitted) {
                        return;
                    }
                    match &this.modal {
                        Some(Modal::AddItem) => this.save_add_form(window, cx),
                        Some(Modal::EditItem(_)) => this.save_edit_form(window, cx),
                        Some(Modal::RenameModel(_)) => this.save_rename_model_form(window, cx),
                        Some(Modal::ModelPicker) => this.save_model_selection(window, cx),
                        Some(Modal::Settings) => this.save_settings(window, cx),
                        _ => {}
                    }
                },
            ));
        }
        subscriptions.push(cx.observe_in(&chat_input, window, |this, _, _, cx| {
            this.on_composer_changed(cx);
        }));
        subscriptions.push(cx.observe_in(&search_input, window, |_, _, _, cx| {
            cx.notify();
        }));
        subscriptions.push(cx.observe_in(&settings_model, window, |this, _, _, cx| {
            if matches!(this.modal, Some(Modal::ModelPicker)) {
                cx.notify();
            }
        }));

        Self {
            backend,
            sessions,
            active_id,
            book,
            work_list,
            quote_result,
            saved_at: None,
            right_tab: RightTab::Catalog,
            layout_prefs,
            resize_drag: None,
            selected_model: None,
            editing_item: None,
            modal: None,
            form_error: None,
            settings_error: None,
            model_routes: built_in_models(),
            routes_loading: false,
            routes_live: false,
            routes_error: None,
            routes_base_url: String::new(),
            routes_request_id: 0,
            settings_effort: DEFAULT_REASONING_EFFORT.to_string(),
            settings_custom_model: false,
            sending: false,
            error: None,
            notice: None,
            flash_item: None,
            inline_quote: None,
            pending_quotes: Vec::new(),
            selection_focus,
            drag_scroll_pointer: None,
            drag_scroll_running: false,
            drag_scroll_task: Task::ready(()),
            chat_input,
            search_input,
            price_input,
            add_model,
            add_category,
            add_item,
            add_color,
            add_price,
            add_remark,
            edit_item,
            edit_color,
            edit_price,
            edit_remark,
            model_name_input,
            worklist_input,
            settings_key,
            settings_base,
            settings_model,
            messages_scroll: ScrollHandle::new(),
            catalog_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn active_session(&self) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == self.active_id)
    }

    pub(crate) fn active_index(&self) -> Option<usize> {
        self.sessions.iter().position(|s| s.id == self.active_id)
    }

    fn move_session_to_front(&mut self, id: &str) {
        if let Some(index) = self.sessions.iter().position(|s| s.id == id) {
            let session = self.sessions.remove(index);
            self.sessions.insert(0, session);
        }
    }

    fn on_composer_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    fn persist_sessions(&mut self, _cx: &mut Context<Self>) {
        if let Err(error) = self.backend.save_sessions(&self.sessions) {
            self.error = Some(format!("保存会话失败：{error}"));
        }
    }

    fn refresh_from_backend(&mut self) {
        self.book = self.backend.book_snapshot();
        self.work_list = self.backend.work_list();
        self.quote_result = self.backend.quote_current();
    }

    fn stamp_saved(&mut self) {
        let now = chrono::Local::now();
        self.saved_at = Some(now.format("%H:%M:%S").to_string());
    }

    fn set_notice(&mut self, text: impl Into<String>, kind: NoticeKind) {
        self.notice = Some(Notice {
            text: text.into(),
            kind,
        });
    }

    pub(crate) fn config(&self) -> AppConfig {
        self.backend.config().effective()
    }

    // ---------------------------------------------------------------- sessions

    pub(crate) fn select_session(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.sending || self.active_id == id {
            return;
        }
        self.active_id = id.to_string();
        self.editing_item = None;
        self.error = None;
        self.notice = None;
        self.flash_item = None;
        self.inline_quote = None;
        self.pending_quotes.clear();
        self.messages_scroll.scroll_to_bottom();
        cx.notify();
    }

    pub(crate) fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let session = default_session();
        self.active_id = session.id.clone();
        self.sessions.insert(0, session);
        self.persist_sessions(cx);
        self.editing_item = None;
        self.error = None;
        self.notice = None;
        self.flash_item = None;
        self.modal = None;
        self.inline_quote = None;
        self.pending_quotes.clear();
        let handle = self.chat_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn delete_session(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sending {
            return;
        }
        self.sessions.retain(|s| s.id != id);
        if self.sessions.is_empty() {
            self.sessions.push(default_session());
        }
        if self.active_id == id {
            self.active_id = self.sessions[0].id.clone();
            self.messages_scroll.scroll_to_bottom();
        }
        self.editing_item = None;
        self.notice = None;
        self.pending_quotes.clear();
        self.persist_sessions(cx);
        let handle = self.chat_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    // ------------------------------------------------------------------- chat

    pub(crate) fn send_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let draft = self.chat_input.read(cx).text(cx).trim().to_string();
        if draft.is_empty() {
            return;
        }
        let text = compose_user_message(&draft, &self.pending_quotes);

        let config = self.backend.config().effective();
        if config.api_key.trim().is_empty() {
            self.open_settings(window, cx);
            self.settings_error =
                Some("请先填写 DeepSeek API Key，保存后再发送这条消息。".to_string());
            cx.notify();
            return;
        }

        let now = now_string();
        let session_id = self.active_id.clone();
        let Some(index) = self.sessions.iter().position(|s| s.id == session_id) else {
            return;
        };
        let was_empty = self.sessions[index].messages.is_empty();
        self.sessions[index].messages.push(ChatMessage {
            id: new_id(),
            role: "user".to_string(),
            content: text.clone(),
            created_at: now.clone(),
            activities: Vec::new(),
            reasoning_content: String::new(),
            usage: None,
            model: String::new(),
        });
        if was_empty || self.sessions[index].title == "新会话" {
            self.sessions[index].title = derive_title(&draft);
        }
        self.sessions[index].updated_at = now;
        self.move_session_to_front(&session_id);
        self.persist_sessions(cx);

        self.chat_input.update(cx, |input, cx| input.clear(window, cx));
        self.pending_quotes.clear();
        self.sending = true;
        self.error = None;
        self.editing_item = None;
        self.notice = None;
        self.flash_item = None;
        self.inline_quote = None;
        self.messages_scroll.scroll_to_bottom();
        cx.notify();

        let backend = self.backend.clone();
        let history = self
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .map(|s| s.messages.clone())
            .unwrap_or_default();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { run_turn(&backend, &config, &history) })
                .await;
            let _ = this.update(cx, |view, cx| view.finish_turn(&session_id, result, cx));
        });
        task.detach();
    }

    fn finish_turn(
        &mut self,
        session_id: &str,
        result: Result<AgentTurn, String>,
        cx: &mut Context<Self>,
    ) {
        self.sending = false;
        match result {
            Ok(turn) => {
                let now = now_string();
                let changed = turn.book_changed || turn.work_list_changed;
                if let Some(session) = self.sessions.iter_mut().find(|s| s.id == session_id) {
                    session.messages.push(ChatMessage {
                        id: new_id(),
                        role: "assistant".to_string(),
                        content: turn.content,
                        created_at: now.clone(),
                        activities: turn.activities,
                        reasoning_content: turn.reasoning_content,
                        usage: turn.usage,
                        model: turn.model,
                    });
                    session.updated_at = now;
                }
                self.move_session_to_front(session_id);
                self.persist_sessions(cx);
                self.error = None;
                if changed {
                    self.refresh_from_backend();
                    self.stamp_saved();
                    self.flash_item = None;
                    self.set_notice("DeepSeek 已更新价目库 / 报价单", NoticeKind::Success);
                }
                self.messages_scroll.scroll_to_bottom();
            }
            Err(error) => {
                self.error = Some(error);
            }
        }
        cx.notify();
    }

    pub(crate) fn retry_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let Some(index) = self.active_index() else {
            return;
        };
        let Some(last) = self.sessions[index].messages.last() else {
            return;
        };
        if last.role != "user" {
            return;
        }
        let text = last.content.clone();
        self.sessions[index].messages.pop();
        if self.sessions[index].messages.is_empty() {
            self.sessions[index].title = "新会话".to_string();
        }
        self.chat_input
            .update(cx, |input, cx| input.set_text(text, window, cx));
        self.persist_sessions(cx);
        self.send_message(window, cx);
    }

    pub(crate) fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
    }

    pub(crate) fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
    }

    pub(crate) fn copy_reply(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_notice("已复制到剪贴板", NoticeKind::Success);
        cx.notify();
    }

    /// Copy the text currently drag-selected in a message (user bubble or
    /// assistant reply). Returns false when there is no usable selection.
    fn copy_selection_to_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        let selected = self
            .inline_quote
            .as_ref()
            .and_then(|state| {
                let selection = state.selection.clone()?;
                state.full_text.get(selection)
            })
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if selected.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(selected));
        self.set_notice("选中内容已复制到剪贴板", NoticeKind::Success);
        true
    }

    /// "复制选中" pill in a sent user message: copy the selection, drop the
    /// highlight and hand focus back to the composer so Ctrl+V pastes at once.
    pub(crate) fn copy_inline_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.copy_selection_to_clipboard(cx) {
            return;
        }
        self.stop_drag_scroll();
        self.inline_quote = None;
        self.form_error = None;
        let handle = self.chat_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Ctrl+C while a message selection is active: copy the selection and hand
    /// focus back to the composer so Ctrl+V pastes immediately.
    fn copy_selected_text(&mut self, _: &Copy, window: &mut Window, cx: &mut Context<Self>) {
        if self.copy_selection_to_clipboard(cx) {
            let handle = self.chat_input.read(cx).handle();
            window.focus(&handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn reply_select_start(
        &mut self,
        message_id: &str,
        full_text: &str,
        blocks: Rc<RefCell<Vec<ReplyBlockHit>>>,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let index = reply_index_at(&blocks.borrow(), position)
            .map(|index| clamp_char_boundary(full_text, index));
        let Some(index) = index else {
            return;
        };
        self.stop_drag_scroll();
        self.inline_quote = Some(InlineQuoteState {
            message_id: message_id.to_string(),
            full_text: full_text.to_string(),
            blocks,
            selection: Some(index..index),
            anchor: Some(index),
            dragging: true,
            popup: None,
        });
        cx.notify();
    }

    pub(crate) fn reply_select_update(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let (update, scrollable) = {
            let Some(state) = self.inline_quote.as_ref() else {
                return;
            };
            if !state.dragging {
                return;
            }
            let update = state.anchor.and_then(|anchor| {
                reply_index_at(&state.blocks.borrow(), position)
                    .map(|index| (anchor, clamp_char_boundary(&state.full_text, index)))
            });
            let bounds = self.messages_scroll.bounds();
            (update, edge_scroll_step(bounds, position).is_some())
        };
        self.drag_scroll_pointer = Some(position);
        if let Some((anchor, index)) = update {
            if let Some(state) = self.inline_quote.as_mut() {
                state.selection = Some(anchor.min(index)..anchor.max(index));
            }
        }
        if scrollable {
            self.ensure_drag_scroll_task(cx);
        }
        cx.notify();
    }

    pub(crate) fn reply_select_end(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_drag_scroll();
        let Some(state) = self.inline_quote.as_mut() else {
            return;
        };
        state.dragging = false;
        let has_text = state
            .selection
            .as_ref()
            .and_then(|selection| state.full_text.get(selection.clone()))
            .is_some_and(|text| !text.trim().is_empty());
        if has_text {
            state.popup = Some(position);
        } else {
            self.inline_quote = None;
            let handle = self.chat_input.read(cx).handle();
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    /// Cancel the drag auto-scroll loop and forget the pointer position.
    fn stop_drag_scroll(&mut self) {
        self.drag_scroll_running = false;
        self.drag_scroll_task = Task::ready(());
        self.drag_scroll_pointer = None;
    }

    fn ensure_drag_scroll_task(&mut self, cx: &mut Context<Self>) {
        if self.drag_scroll_running {
            return;
        }
        self.drag_scroll_running = true;
        self.drag_scroll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(28))
                    .await;
                let keep_going = this.update(cx, |view, cx| view.drag_scroll_tick(cx));
                match keep_going {
                    Ok(true) => {}
                    _ => break,
                }
            }
        });
    }

    /// One tick of drag auto-scroll: extend the selection against the layout
    /// produced after the previous scroll step, then nudge the message list
    /// while the pointer sits near its top or bottom edge.
    fn drag_scroll_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(position) = self.drag_scroll_pointer else {
            self.drag_scroll_running = false;
            return false;
        };
        let dragging = self
            .inline_quote
            .as_ref()
            .is_some_and(|state| state.dragging);
        if !dragging {
            self.drag_scroll_running = false;
            return false;
        }
        let update = self.inline_quote.as_ref().and_then(|state| {
            let anchor = state.anchor?;
            reply_index_at(&state.blocks.borrow(), position)
                .map(|index| (anchor, clamp_char_boundary(&state.full_text, index)))
        });
        if let Some((anchor, index)) = update {
            if let Some(state) = self.inline_quote.as_mut() {
                state.selection = Some(anchor.min(index)..anchor.max(index));
            }
        }
        let bounds = self.messages_scroll.bounds();
        let Some(step) = edge_scroll_step(bounds, position) else {
            self.drag_scroll_running = false;
            cx.notify();
            return false;
        };
        let offset = self.messages_scroll.offset();
        let max = self.messages_scroll.max_offset();
        let next_y = (offset.y + step).clamp(-max.y, px(0.));
        if next_y == offset.y {
            self.drag_scroll_running = false;
            cx.notify();
            return false;
        }
        self.messages_scroll.set_offset(point(offset.x, next_y));
        cx.notify();
        true
    }

    pub(crate) fn quote_inline_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quote = {
            let Some(state) = self.inline_quote.as_ref() else {
                return;
            };
            let Some(selection) = state.selection.clone() else {
                return;
            };
            let selected = state
                .full_text
                .get(selection)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if selected.is_empty() {
                return;
            }
            let time = self
                .active_session()
                .and_then(|session| {
                    session
                        .messages
                        .iter()
                        .find(|message| message.id == state.message_id)
                })
                .and_then(|message| message.created_at.get(11..16))
                .unwrap_or("")
                .to_string();
            (selected, time)
        };
        self.insert_reply_quote(&quote.0, &quote.1, window, cx);
    }

    fn insert_reply_quote(
        &mut self,
        selected: &str,
        time: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = selected.trim().to_string();
        if text.is_empty() {
            return;
        }
        let time = time.trim().to_string();
        if !self
            .pending_quotes
            .iter()
            .any(|quote| quote.text == text && quote.time == time)
        {
            self.pending_quotes.push(PendingQuote { text, time });
        }
        self.stop_drag_scroll();
        self.inline_quote = None;
        self.form_error = None;
        let handle = self.chat_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn remove_pending_quote(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index < self.pending_quotes.len() {
            self.pending_quotes.remove(index);
        }
        let handle = self.chat_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    // ------------------------------------------------------------------ quote

    pub(crate) fn switch_tab(&mut self, tab: RightTab, cx: &mut Context<Self>) {
        self.right_tab = tab;
        self.editing_item = None;
        cx.notify();
    }

    pub(crate) fn open_model(
        &mut self,
        model_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.book.models.iter().any(|model| model.id == model_id) {
            return;
        }
        self.selected_model = Some(model_id.to_string());
        self.search_input.update(cx, |input, cx| input.clear(window, cx));
        self.editing_item = None;
        self.catalog_scroll = ScrollHandle::new();
        cx.notify();
    }

    pub(crate) fn back_to_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_model = None;
        self.search_input.update(cx, |input, cx| input.clear(window, cx));
        self.editing_item = None;
        self.catalog_scroll = ScrollHandle::new();
        cx.notify();
    }

    pub(crate) fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| input.clear(window, cx));
        self.selected_model = None;
        self.editing_item = None;
        self.catalog_scroll = ScrollHandle::new();
        cx.notify();
    }

    pub(crate) fn start_inline_price(
        &mut self,
        item_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.book.row(item_id) else {
            return;
        };
        let value = price_text(row.price);
        self.price_input
            .update(cx, |input, cx| input.set_text(value, window, cx));
        self.editing_item = Some(item_id.to_string());
        self.notice = None;
        let handle = self.price_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn cancel_inline_price(&mut self, cx: &mut Context<Self>) {
        self.editing_item = None;
        cx.notify();
    }

    pub(crate) fn save_inline_price(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item_id) = self.editing_item.clone() else {
            return;
        };
        let raw = self.price_input.read(cx).text(cx);
        let price = match parse_price(&raw) {
            Ok(price) => price,
            Err(error) => {
                self.set_notice(error, NoticeKind::Error);
                let handle = self.price_input.read(cx).handle();
                window.focus(&handle, cx);
                cx.notify();
                return;
            }
        };
        match self.backend.set_price(&item_id, price) {
            Ok(change) => {
                self.editing_item = None;
                self.refresh_from_backend();
                self.stamp_saved();
                self.flash_item = Some(item_id);
                self.set_notice(change.message, NoticeKind::Success);
            }
            Err(error) => {
                self.set_notice(format!("未修改：{error}"), NoticeKind::Error);
            }
        }
        cx.notify();
    }

    pub(crate) fn open_add_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [
            &self.add_model,
            &self.add_category,
            &self.add_item,
            &self.add_color,
            &self.add_price,
            &self.add_remark,
        ] {
            input.update(cx, |input, cx| input.clear(window, cx));
        }
        // When a model is open, prefill it so adding an item is one step shorter.
        let searching = !self.search_input.read(cx).text(cx).trim().is_empty();
        if !searching {
            if let Some(model) = self
                .selected_model
                .as_ref()
                .and_then(|id| self.book.models.iter().find(|model| &model.id == id))
            {
                let name = model.name.clone();
                self.add_model
                    .update(cx, |input, cx| input.set_text(name, window, cx));
            }
        }
        self.modal = Some(Modal::AddItem);
        self.form_error = None;
        self.notice = None;
        let handle = self.add_model.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn open_edit_modal(
        &mut self,
        item_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.book.row(item_id) else {
            return;
        };
        self.edit_item.update(cx, |input, cx| {
            input.set_text(row.repair_item.clone(), window, cx)
        });
        self.edit_color.update(cx, |input, cx| {
            input.set_text(row.color.clone(), window, cx)
        });
        self.edit_price
            .update(cx, |input, cx| input.set_text(price_text(row.price), window, cx));
        self.edit_remark.update(cx, |input, cx| {
            input.set_text(row.remark.clone(), window, cx)
        });
        self.modal = Some(Modal::EditItem(item_id.to_string()));
        self.form_error = None;
        self.notice = None;
        let handle = self.edit_item.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn save_add_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.modal, Some(Modal::AddItem)) {
            return;
        }
        let price = match parse_price(&self.add_price.read(cx).text(cx)) {
            Ok(price) => price,
            Err(error) => {
                self.form_error = Some(error);
                cx.notify();
                return;
            }
        };
        let input = AddItemInput {
            model: self.add_model.read(cx).text(cx).trim().to_string(),
            item: self.add_item.read(cx).text(cx).trim().to_string(),
            color: self.add_color.read(cx).text(cx).trim().to_string(),
            remark: self.add_remark.read(cx).text(cx).trim().to_string(),
            category: self.add_category.read(cx).text(cx).trim().to_string(),
            price,
        };
        match self.backend.add_item(input) {
            Ok(outcome) => {
                self.modal = None;
                self.form_error = None;
                self.refresh_from_backend();
                self.stamp_saved();
                // Open the affected model and bring the new row into view.
                self.selected_model = Some(outcome.model_id.clone());
                self.search_input.update(cx, |input, cx| input.clear(window, cx));
                self.flash_item = Some(outcome.item.id.clone());
                self.right_tab = RightTab::Catalog;
                self.catalog_scroll.scroll_to_bottom();
                let color = if outcome.item.color.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", outcome.item.color)
                };
                self.set_notice(
                    format!(
                        "已新增：{} {}{} ¥{}{}",
                        outcome.model_name,
                        outcome.item.repair_item,
                        color,
                        price_text(outcome.item.price),
                        if outcome.created_model { "（含新建型号）" } else { "" }
                    ),
                    NoticeKind::Success,
                );
            }
            Err(error) => {
                self.form_error = Some(error);
            }
        }
        cx.notify();
    }

    pub(crate) fn save_edit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::EditItem(item_id)) = self.modal.clone() else {
            return;
        };
        let price = match parse_price(&self.edit_price.read(cx).text(cx)) {
            Ok(price) => price,
            Err(error) => {
                self.form_error = Some(error);
                cx.notify();
                return;
            }
        };
        let repair_item = self.edit_item.read(cx).text(cx).trim().to_string();
        let color = self.edit_color.read(cx).text(cx).trim().to_string();
        let remark = self.edit_remark.read(cx).text(cx).trim().to_string();
        match self
            .backend
            .update_item(&item_id, &repair_item, &color, &remark, price)
        {
            Ok(row) => {
                self.modal = None;
                self.form_error = None;
                self.refresh_from_backend();
                self.stamp_saved();
                self.flash_item = Some(row.item_id.clone());
                let color_text = if row.color.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", row.color)
                };
                self.set_notice(
                    format!(
                        "已保存：{} {}{} ¥{}",
                        row.model_name,
                        row.repair_item,
                        color_text,
                        price_text(row.price)
                    ),
                    NoticeKind::Success,
                );
            }
            Err(error) => {
                self.form_error = Some(error);
            }
        }
        let _ = window;
        cx.notify();
    }

    pub(crate) fn open_delete_modal(&mut self, item_id: &str, cx: &mut Context<Self>) {
        if self.book.row(item_id).is_none() {
            return;
        }
        self.modal = Some(Modal::DeleteItem(item_id.to_string()));
        self.form_error = None;
        self.notice = None;
        cx.notify();
    }

    pub(crate) fn confirm_delete_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::DeleteItem(item_id)) = self.modal.clone() else {
            return;
        };
        match self.backend.delete_item(&item_id) {
            Ok(outcome) => {
                self.modal = None;
                self.form_error = None;
                self.editing_item = None;
                self.flash_item = None;
                self.refresh_from_backend();
                self.stamp_saved();
                if outcome.removed_model
                    && self.selected_model.as_deref() == Some(outcome.row.model_id.as_str())
                {
                    self.selected_model = None;
                }
                let color = if outcome.row.color.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", outcome.row.color)
                };
                let suffix = if outcome.removed_model {
                    "（型号已空，已从价目表移除）"
                } else {
                    ""
                };
                self.set_notice(
                    format!(
                        "已删除：{} {}{} ¥{}{}",
                        outcome.row.model_name,
                        outcome.row.repair_item,
                        color,
                        price_text(outcome.row.price),
                        suffix
                    ),
                    NoticeKind::Success,
                );
                let handle = self.chat_input.read(cx).handle();
                window.focus(&handle, cx);
            }
            Err(error) => {
                self.form_error = Some(error);
            }
        }
        cx.notify();
    }

    pub(crate) fn open_rename_model_modal(
        &mut self,
        model_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.book.models.iter().find(|model| model.id == model_id) else {
            return;
        };
        let name = model.name.clone();
        self.model_name_input
            .update(cx, |input, cx| input.set_text(name, window, cx));
        self.modal = Some(Modal::RenameModel(model_id.to_string()));
        self.form_error = None;
        self.notice = None;
        self.editing_item = None;
        let handle = self.model_name_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn save_rename_model_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Modal::RenameModel(model_id)) = self.modal.clone() else {
            return;
        };
        let new_name = self.model_name_input.read(cx).text(cx).trim().to_string();
        match self.backend.rename_model(&model_id, &new_name) {
            Ok(outcome) => {
                self.modal = None;
                self.form_error = None;
                self.refresh_from_backend();
                self.stamp_saved();
                if outcome.old_name == outcome.new_name {
                    self.set_notice(
                        format!("未修改：型号名本来就是「{}」", outcome.new_name),
                        NoticeKind::Success,
                    );
                } else {
                    self.set_notice(
                        format!(
                            "已改型号名：{} → {}（{} 条报价保持不变）",
                            outcome.old_name, outcome.new_name, outcome.item_count
                        ),
                        NoticeKind::Success,
                    );
                }
                let handle = self.chat_input.read(cx).handle();
                window.focus(&handle, cx);
            }
            Err(error) => {
                self.form_error = Some(error);
            }
        }
        cx.notify();
    }

    pub(crate) fn open_delete_model_modal(&mut self, model_id: &str, cx: &mut Context<Self>) {
        if !self.book.models.iter().any(|model| model.id == model_id) {
            return;
        }
        self.modal = Some(Modal::DeleteModel(model_id.to_string()));
        self.form_error = None;
        self.notice = None;
        self.editing_item = None;
        cx.notify();
    }

    pub(crate) fn confirm_delete_model(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Modal::DeleteModel(model_id)) = self.modal.clone() else {
            return;
        };
        match self.backend.delete_model(&model_id) {
            Ok(outcome) => {
                self.modal = None;
                self.form_error = None;
                self.editing_item = None;
                self.flash_item = None;
                self.refresh_from_backend();
                self.stamp_saved();
                if self.selected_model.as_deref() == Some(outcome.model.id.as_str()) {
                    self.selected_model = None;
                    self.catalog_scroll = ScrollHandle::new();
                }
                self.set_notice(
                    format!(
                        "已删除型号：{}（{} 条报价全部移除）",
                        outcome.model.name, outcome.removed_items
                    ),
                    NoticeKind::Success,
                );
                let handle = self.chat_input.read(cx).handle();
                window.focus(&handle, cx);
            }
            Err(error) => {
                self.form_error = Some(error);
            }
        }
        cx.notify();
    }

    pub(crate) fn open_worklist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.work_list.clone();
        self.worklist_input
            .update(cx, |input, cx| input.set_text(text, window, cx));
        self.modal = Some(Modal::WorkList);
        self.form_error = None;
        self.notice = None;
        let handle = self.worklist_input.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn save_worklist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.modal, Some(Modal::WorkList)) {
            return;
        }
        let text = self.worklist_input.read(cx).text(cx);
        match self.backend.save_work_list_and_quote(&text) {
            Ok(result) => {
                self.work_list = text;
                self.quote_result = result;
                self.modal = None;
                self.form_error = None;
                self.right_tab = RightTab::Quote;
                self.stamp_saved();
                self.set_notice("报价单已按当前清单更新", NoticeKind::Success);
            }
            Err(error) => {
                self.form_error = Some(format!("保存清单失败：{error}"));
            }
        }
        let _ = window;
        cx.notify();
    }

    /// 把左侧「核价结果」直接复制成纯文本（见 [`quote_agent::quote::quote_copy_text`]）。
    pub(crate) fn copy_quote(&mut self, cx: &mut Context<Self>) {
        let text = quote_agent::quote::quote_copy_text(&self.quote_result);
        if text.trim().is_empty() {
            self.set_notice("当前没有可复制的报价", NoticeKind::Error);
        } else {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.set_notice("报价已复制到剪贴板", NoticeKind::Success);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Three-pane resizable layout
    // -----------------------------------------------------------------------

    /// Pointer went down on a divider: start dragging, or reset that pane to
    /// its automatic width on a double-click.
    pub(crate) fn begin_pane_resize(
        &mut self,
        pane: ResizePane,
        event: &MouseDownEvent,
        widths: PaneWidths,
        cx: &mut Context<Self>,
    ) {
        if event.click_count >= 2 {
            match pane {
                ResizePane::Sidebar => self.layout_prefs.sidebar_width = None,
                ResizePane::Chat => self.layout_prefs.chat_width = None,
            }
            self.resize_drag = None;
            self.persist_layout_prefs();
            cx.notify();
            return;
        }
        self.resize_drag = Some(PaneResizeDrag {
            pane,
            start_x: f32::from(event.position.x),
            start: widths,
        });
        cx.notify();
    }

    /// Pointer moved while a divider drag overlay is active. A missing left
    /// button (e.g. the release happened outside the window) ends the drag.
    pub(crate) fn update_pane_resize(
        &mut self,
        position: Point<Pixels>,
        pressed: Option<MouseButton>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.resize_drag else {
            return;
        };
        if pressed != Some(MouseButton::Left) {
            self.finish_pane_resize(position, window, cx);
            return;
        }
        self.apply_pane_resize(
            drag,
            f32::from(position.x),
            f32::from(window.viewport_size().width),
        );
        cx.notify();
    }

    /// Left button released: apply the final pointer position and persist the
    /// clamped widths to `layout.json`.
    pub(crate) fn finish_pane_resize(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.resize_drag.take() else {
            return;
        };
        self.apply_pane_resize(
            drag,
            f32::from(position.x),
            f32::from(window.viewport_size().width),
        );
        self.persist_layout_prefs();
        cx.notify();
    }

    fn apply_pane_resize(&mut self, drag: PaneResizeDrag, pointer_x: f32, viewport_width: f32) {
        let delta = pointer_x - drag.start_x;
        match drag.pane {
            ResizePane::Sidebar => {
                self.layout_prefs.sidebar_width = Some(drag.start.sidebar + delta)
            }
            ResizePane::Chat => self.layout_prefs.chat_width = Some(drag.start.chat + delta),
        }
        // Persist the clamped width that actually took effect rather than the
        // raw pointer offset, which may be far past the pane's limits.
        let resolved = resolve_panes(viewport_width, &self.layout_prefs);
        match drag.pane {
            ResizePane::Sidebar => self.layout_prefs.sidebar_width = Some(resolved.sidebar),
            ResizePane::Chat => self.layout_prefs.chat_width = Some(resolved.chat),
        }
    }

    fn persist_layout_prefs(&self) {
        let _ = self.backend.save_layout_prefs(&self.layout_prefs);
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.backend.config();
        let effective = raw.clone().effective();
        self.settings_key
            .update(cx, |input, cx| input.set_text(raw.api_key.clone(), window, cx));
        let shown_base = if effective.base_url.trim().is_empty() {
            "https://api.deepseek.com".to_string()
        } else {
            effective.base_url.clone()
        };
        self.settings_base
            .update(cx, |input, cx| input.set_text(shown_base, window, cx));
        self.modal = Some(Modal::Settings);
        self.settings_error = None;
        let handle = self.settings_key.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn open_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let effective = self.backend.config().effective();
        let active_model = if effective.model.trim().is_empty() {
            DEFAULT_MODEL.to_string()
        } else {
            effective.model.clone()
        };
        self.settings_model.update(cx, |input, cx| {
            input.set_text(active_model.clone(), window, cx)
        });
        self.settings_effort = normalize_reasoning_effort(&effective.reasoning_effort);
        self.settings_custom_model = !self
            .model_routes
            .iter()
            .any(|route| route.id == active_model);
        let base = if effective.base_url.trim().is_empty() {
            "https://api.deepseek.com".to_string()
        } else {
            effective.base_url.trim().trim_end_matches('/').to_string()
        };
        if !is_deepseek_endpoint(&base) && self.routes_base_url != base {
            self.model_routes.clear();
            self.routes_live = false;
            self.routes_base_url.clear();
        }
        if self.model_routes.is_empty() && is_deepseek_endpoint(&base) {
            self.model_routes = built_in_models();
        }
        self.settings_effort = normalize_effort_for_model(
            &self.model_routes,
            &base,
            &active_model,
            &self.settings_effort,
        );
        self.modal = Some(Modal::ModelPicker);
        self.settings_error = None;
        self.routes_error = None;
        cx.notify();

        if !effective.api_key.trim().is_empty() {
            if !self.routes_loading {
                self.spawn_model_routes(base, effective.api_key.trim().to_string(), cx);
            }
        } else {
            self.routes_loading = false;
            self.routes_live = false;
        }
    }

    pub(crate) fn select_model_route(
        &mut self,
        model_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_model.update(cx, |input, cx| {
            input.set_text(model_id.to_string(), window, cx)
        });
        self.settings_custom_model = false;
        self.settings_error = None;
        let base_url = self.config().base_url;
        self.settings_effort = normalize_effort_for_model(
            &self.model_routes,
            &base_url,
            model_id,
            &self.settings_effort,
        );
        cx.notify();
    }

    pub(crate) fn enable_custom_model(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_custom_model = true;
        let handle = self.settings_model.read(cx).handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    pub(crate) fn refresh_model_routes(&mut self, cx: &mut Context<Self>) {
        if self.routes_loading {
            return;
        }
        let effective = self.backend.config().effective();
        let base_url = if effective.base_url.trim().is_empty() {
            "https://api.deepseek.com".to_string()
        } else {
            effective.base_url.trim().to_string()
        };
        let api_key = effective.api_key.trim().to_string();
        self.spawn_model_routes(base_url, api_key, cx);
    }

    fn spawn_model_routes(&mut self, base_url: String, api_key: String, cx: &mut Context<Self>) {
        let normalized_base = base_url.trim().trim_end_matches('/').to_string();
        let normalized_base = if normalized_base.is_empty() {
            "https://api.deepseek.com".to_string()
        } else {
            normalized_base
        };
        let official = is_deepseek_endpoint(&normalized_base);
        let api_key = api_key.trim().to_string();
        let current_model = self.settings_model.read(cx).text(cx).trim().to_string();

        if api_key.is_empty() {
            self.routes_loading = false;
            self.routes_live = false;
            self.routes_base_url = normalized_base.clone();
            if official {
                self.model_routes = built_in_models();
                self.routes_error =
                    Some("先填写 API Key 再获取账号可用型号；当前显示内置型号目录。".to_string());
            } else {
                self.model_routes.clear();
                self.routes_error =
                    Some("先填写 API Key 再获取账号可用型号；可在下方手动填写模型 ID。".to_string());
                self.settings_custom_model = true;
            }
            self.settings_effort = normalize_effort_for_model(
                &self.model_routes,
                &normalized_base,
                &current_model,
                &self.settings_effort,
            );
            cx.notify();
            return;
        }

        self.routes_request_id = self.routes_request_id.wrapping_add(1);
        let request_id = self.routes_request_id;
        self.routes_loading = true;
        self.routes_error = None;
        if !official && self.routes_base_url != normalized_base {
            self.model_routes.clear();
            self.routes_live = false;
        }
        cx.notify();

        let base_for_fetch = normalized_base.clone();
        let key_for_fetch = api_key;
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { fetch_models(&base_for_fetch, &key_for_fetch) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.routes_request_id != request_id {
                    return;
                }
                view.routes_loading = false;
                let same_base_has_routes =
                    view.routes_base_url == normalized_base && !view.model_routes.is_empty();
                view.routes_base_url = normalized_base.clone();
                let current = view.settings_model.read(cx).text(cx).trim().to_string();
                match result {
                    Ok(routes) => {
                        view.model_routes = routes;
                        view.routes_live = true;
                        view.routes_error = None;
                        view.settings_custom_model = !view
                            .model_routes
                            .iter()
                            .any(|route| route.id == current);
                    }
                    Err(error) => {
                        view.routes_live = false;
                        if official {
                            view.model_routes = built_in_models();
                            view.routes_error = Some(format!(
                                "{error} 已显示内置型号目录，仍可直接切换使用。"
                            ));
                        } else if same_base_has_routes {
                            view.routes_error = Some(format!(
                                "{error} 暂时无法刷新，已保留上次获取的型号目录。"
                            ));
                        } else {
                            view.model_routes.clear();
                            view.routes_error =
                                Some(format!("{error} 可在下方手动填写模型 ID。"));
                            view.settings_custom_model = true;
                        }
                    }
                }
                view.settings_effort = normalize_effort_for_model(
                    &view.model_routes,
                    &normalized_base,
                    &current,
                    &view.settings_effort,
                );
                cx.notify();
            });
        });
        task.detach();
    }

    /// Save only the connection fields (API key / base URL). Model and effort
    /// stay unchanged and are edited from the composer's model picker.
    pub(crate) fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.modal, Some(Modal::Settings)) {
            return;
        }
        let api_key = self.settings_key.read(cx).text(cx).trim().to_string();
        let mut base_url = self.settings_base.read(cx).text(cx).trim().to_string();
        if base_url.is_empty() {
            base_url = "https://api.deepseek.com".to_string();
        }
        if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            self.settings_error = Some("API 地址需要以 https:// 或 http:// 开头。".to_string());
            cx.notify();
            return;
        }
        let base_url = base_url.trim_end_matches('/').to_string();
        let raw = self.backend.config();
        let model = if raw.model.trim().is_empty() {
            DEFAULT_MODEL.to_string()
        } else {
            raw.model.trim().to_string()
        };
        let effort = normalize_reasoning_effort(&raw.reasoning_effort);
        let config = AppConfig {
            api_key,
            base_url: base_url.clone(),
            model,
            reasoning_effort: effort,
        };
        match self.backend.save_config(&config) {
            Ok(()) => {
                self.modal = None;
                self.settings_error = None;
                self.error = None;
                self.settings_key.update(cx, |input, cx| input.clear(window, cx));
                if self.routes_base_url != base_url {
                    self.routes_live = false;
                    self.routes_base_url.clear();
                }
                let effective = config.effective();
                if !effective.api_key.trim().is_empty() {
                    self.set_notice("连接设置已保存", NoticeKind::Success);
                } else {
                    self.set_notice(
                        "设置已保存，但还没有可用的 API Key",
                        NoticeKind::Error,
                    );
                }
            }
            Err(error) => {
                self.settings_error = Some(format!("保存设置失败：{error}"));
            }
        }
        cx.notify();
    }

    /// Persist the active model and thinking effort chosen in the model picker,
    /// keeping the saved connection fields untouched.
    pub(crate) fn save_model_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.modal, Some(Modal::ModelPicker)) {
            return;
        }
        let mut model = self.settings_model.read(cx).text(cx).trim().to_string();
        if model.is_empty() {
            model = DEFAULT_MODEL.to_string();
        }
        let raw = self.backend.config();
        let effective = raw.clone().effective();
        let base_url = if raw.base_url.trim().is_empty() {
            if effective.base_url.trim().is_empty() {
                "https://api.deepseek.com".to_string()
            } else {
                effective.base_url.trim().trim_end_matches('/').to_string()
            }
        } else {
            raw.base_url.trim().trim_end_matches('/').to_string()
        };
        let effort = normalize_effort_for_model(
            &self.model_routes,
            &base_url,
            &model,
            &self.settings_effort,
        );
        let config = AppConfig {
            api_key: raw.api_key.clone(),
            base_url,
            model: model.clone(),
            reasoning_effort: effort.clone(),
        };
        match self.backend.save_config(&config) {
            Ok(()) => {
                self.modal = None;
                self.settings_error = None;
                self.error = None;
                self.settings_effort = effort;
                let effective = config.effective();
                let connected = !effective.api_key.trim().is_empty();
                let label = self
                    .model_routes
                    .iter()
                    .find(|route| route.id == effective.model)
                    .map(|route| route.name.clone())
                    .unwrap_or_else(|| effective.model.clone());
                let effort_note = if supported_efforts(
                    &self.model_routes,
                    &effective.base_url,
                    &effective.model,
                )
                .is_some()
                {
                    format!(" · 思考{}", effort_label(&effective.reasoning_effort))
                } else {
                    String::new()
                };
                if connected {
                    self.set_notice(
                        format!("已切换到 {label}{effort_note}"),
                        NoticeKind::Success,
                    );
                } else {
                    self.set_notice(
                        "模型已保存；还没有可用的 API Key，请在左下角设置中填写",
                        NoticeKind::Error,
                    );
                }
            }
            Err(error) => {
                self.settings_error = Some(format!("保存模型失败：{error}"));
            }
        }
        let _ = window;
        cx.notify();
    }

    pub(crate) fn open_usage(&mut self, message_id: &str, cx: &mut Context<Self>) {
        self.modal = Some(Modal::Usage(message_id.to_string()));
        cx.notify();
    }

    pub(crate) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_settings = matches!(self.modal, Some(Modal::Settings));
        self.modal = None;
        self.form_error = None;
        self.settings_error = None;
        self.editing_item = None;
        if was_settings {
            self.settings_key.update(cx, |input, cx| input.clear(window, cx));
        }
        cx.notify();
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() {
            self.close_modal(window, cx);
        } else if self.editing_item.is_some() {
            self.cancel_inline_price(cx);
        } else if self.inline_quote.is_some() {
            self.stop_drag_scroll();
            self.inline_quote = None;
            let handle = self.chat_input.read(cx).handle();
            window.focus(&handle, cx);
            cx.notify();
        }
    }

    fn backdrop_click(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.close_modal(window, cx);
    }
}

pub(crate) fn price_text(price: f64) -> String {
    let rounded = (price * 100.0).round() / 100.0;
    if (rounded - rounded.round()).abs() < 1e-9 {
        format!("{}", rounded.round() as i64)
    } else {
        let mut text = format!("{rounded:.2}");
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
        text
    }
}

pub(crate) fn parse_price(raw: &str) -> Result<f64, String> {
    let cleaned = raw
        .trim()
        .trim_start_matches(['¥', '￥'])
        .trim_end_matches("元")
        .trim()
        .replace(',', "");
    let value: f64 = cleaned
        .parse()
        .map_err(|_| "价格请输入大于 0 的数字，例如 80 或 80.5。".to_string())?;
    if !value.is_finite() || value <= 0.0 {
        return Err("价格请输入大于 0 的数字，例如 80 或 80.5。".to_string());
    }
    validate_price(value)
        .map_err(|_| "价格请输入大于 0 的数字，例如 80 或 80.5。".to_string())
}

/// Format selected assistant text as a Markdown quote block for the composer.
pub(crate) fn format_quote_block(selected: &str, time: &str) -> String {
    let selected = selected.trim();
    if selected.is_empty() {
        return String::new();
    }
    let time = time.trim();
    let mut out = if time.is_empty() {
        "> 引用 Pima 的回复：".to_string()
    } else {
        format!("> 引用 Pima 的回复（{time}）：")
    };
    for line in selected.replace("\r\n", "\n").replace('\r', "\n").lines() {
        out.push('\n');
        out.push('>');
        let line = line.trim_end();
        if !line.is_empty() {
            out.push(' ');
            out.push_str(line);
        }
    }
    out
}

/// Build the message that actually goes to DeepSeek and into the transcript:
/// pending quote chips first, then the user's typed question.
pub(crate) fn compose_user_message(draft: &str, quotes: &[PendingQuote]) -> String {
    let mut parts: Vec<String> = quotes
        .iter()
        .filter_map(|quote| {
            let block = format_quote_block(&quote.text, &quote.time);
            (!block.is_empty()).then_some(block)
        })
        .collect();
    let draft = draft.trim();
    if !draft.is_empty() {
        parts.push(draft.to_string());
    }
    parts.join("\n\n")
}

/// How far to nudge the message list while a drag-selection pointer sits in
/// the top or bottom edge band of the viewport. Positive scrolls up (towards
/// older content), negative scrolls down; `None` means the pointer is in the
/// calm middle where no auto-scroll should happen.
fn edge_scroll_step(bounds: Bounds<Pixels>, position: Point<Pixels>) -> Option<Pixels> {
    if bounds.size.height <= px(0.) {
        return None;
    }
    let edge = px(44.);
    if position.y > bounds.bottom() - edge {
        let overshoot = (position.y - (bounds.bottom() - edge)).clamp(px(0.), edge);
        let ratio = f32::from(overshoot) / f32::from(edge);
        Some(px(-(8. + 18. * ratio)))
    } else if position.y < bounds.top() + edge {
        let overshoot = ((bounds.top() + edge) - position.y).clamp(px(0.), edge);
        let ratio = f32::from(overshoot) / f32::from(edge);
        Some(px(8. + 18. * ratio))
    } else {
        None
    }
}

/// Map a window position to an offset in a reply's combined plain text. When
/// the pointer sits between blocks (padding or a blank line), snap to the
/// vertically nearest block so drags across paragraphs stay continuous.
fn reply_index_at(blocks: &[ReplyBlockHit], position: Point<Pixels>) -> Option<usize> {
    let mut nearest: Option<(Pixels, usize)> = None;
    for block in blocks {
        let layout = block.layout.borrow();
        let Some(layout) = layout.as_ref() else {
            continue;
        };
        let bounds = layout.bounds();
        let local = match layout.index_for_position(position) {
            Ok(index) | Err(index) => index,
        };
        let local = local.min(block.end.saturating_sub(block.start));
        let index = (block.start + local).min(block.end);
        if position.y >= bounds.top() && position.y <= bounds.bottom() {
            return Some(index);
        }
        let distance = if position.y < bounds.top() {
            bounds.top() - position.y
        } else {
            position.y - bounds.bottom()
        };
        if nearest.map_or(true, |(best, _)| distance < best) {
            nearest = Some((distance, index));
        }
    }
    nearest.map(|(_, index)| index)
}

/// `TextLayout` hit-testing can report an index inside a multi-byte character
/// at a line edge; snap it back to a valid UTF-8 boundary before slicing.
fn clamp_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        views::render_root(self, window, cx)
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn drag_selection_auto_scrolls_only_near_viewport_edges() {
        let bounds = Bounds::new(point(px(100.), px(100.)), size(px(400.), px(500.)));
        // Calm middle: no auto-scroll.
        assert_eq!(edge_scroll_step(bounds, point(px(200.), px(350.))), None);
        // Bottom band scrolls down (negative offset delta), faster further out.
        let near = edge_scroll_step(bounds, point(px(200.), px(590.))).unwrap();
        let far = edge_scroll_step(bounds, point(px(200.), px(650.))).unwrap();
        assert!(near < px(0.));
        assert!(far < near);
        assert_eq!(far, px(-26.));
        // Beyond the viewport clamps to the maximum speed.
        assert_eq!(
            edge_scroll_step(bounds, point(px(200.), px(900.))),
            Some(px(-26.))
        );
        // Top band scrolls up (positive offset delta).
        let top = edge_scroll_step(bounds, point(px(200.), px(110.))).unwrap();
        assert!(top > px(0.));
        assert_eq!(
            edge_scroll_step(bounds, point(px(200.), px(0.))),
            Some(px(26.))
        );
        // Degenerate bounds never scroll.
        let empty = Bounds::new(point(px(0.), px(0.)), size(px(0.), px(0.)));
        assert_eq!(
            edge_scroll_step(empty, point(px(0.), px(0.))),
            None
        );
    }

    #[test]
    fn three_pane_widths_keep_chat_narrow_and_right_dominant() {
        let (chat, right) = workspace_columns(1400.0);
        assert!((chat - 497.08).abs() < 0.05);
        assert!((right - 646.92).abs() < 0.05);
        assert!(right > chat);

        let (chat_min, right_min) = workspace_columns(1060.0);
        assert_eq!(chat_min, CHAT_MIN_WIDTH);
        assert_eq!(right_min, 424.0);

        let (chat_max, right_max) = workspace_columns(1600.0);
        assert_eq!(chat_max, CHAT_MAX_WIDTH);
        assert_eq!(right_max, 784.0);
        assert!(right_max > chat_max);
    }

    #[test]
    fn manual_pane_widths_are_clamped_and_right_absorbs_the_rest() {
        let default = resolve_panes(1400.0, &LayoutPrefs::default());
        assert_eq!(default.sidebar, SIDEBAR_WIDTH);
        assert!((default.chat - 497.08).abs() < 0.05);
        assert!((default.right - 646.92).abs() < 0.05);

        // Dragging chat wider grows it and shrinks the quote pane.
        let wider = resolve_panes(
            1400.0,
            &LayoutPrefs {
                sidebar_width: None,
                chat_width: Some(700.0),
            },
        );
        assert_eq!(wider.sidebar, SIDEBAR_WIDTH);
        assert_eq!(wider.chat, 700.0);
        assert_eq!(wider.right, 444.0);

        // Chat cannot squeeze the quote pane below RIGHT_MIN_WIDTH…
        let too_wide = resolve_panes(
            1400.0,
            &LayoutPrefs {
                sidebar_width: None,
                chat_width: Some(2000.0),
            },
        );
        assert_eq!(too_wide.chat, 744.0);
        assert_eq!(too_wide.right, RIGHT_MIN_WIDTH);
        // …nor shrink below CHAT_MIN_WIDTH.
        let too_narrow = resolve_panes(
            1400.0,
            &LayoutPrefs {
                sidebar_width: None,
                chat_width: Some(120.0),
            },
        );
        assert_eq!(too_narrow.chat, CHAT_MIN_WIDTH);
        assert_eq!(too_narrow.right, 1400.0 - 220.0 - 24.0 - 12.0 - 380.0);

        // Sidebar drag is clamped to 168–320px; custom chat is kept.
        let wide_sidebar = resolve_panes(
            1400.0,
            &LayoutPrefs {
                sidebar_width: Some(600.0),
                chat_width: Some(500.0),
            },
        );
        assert_eq!(wide_sidebar.sidebar, SIDEBAR_MAX_WIDTH);
        assert_eq!(wide_sidebar.chat, 500.0);
        assert_eq!(wide_sidebar.right, 1400.0 - 320.0 - 24.0 - 12.0 - 500.0);
        let tiny_sidebar = resolve_panes(
            1400.0,
            &LayoutPrefs {
                sidebar_width: Some(10.0),
                chat_width: None,
            },
        );
        assert_eq!(tiny_sidebar.sidebar, SIDEBAR_MIN_WIDTH);

        // At the 1060px minimum window the saved widths are clamped so the
        // quote pane keeps RIGHT_MIN_WIDTH and the three panes still add up.
        let squeezed = resolve_panes(
            1060.0,
            &LayoutPrefs {
                sidebar_width: Some(320.0),
                chat_width: Some(900.0),
            },
        );
        assert_eq!(squeezed.sidebar, 244.0);
        assert_eq!(squeezed.chat, CHAT_MIN_WIDTH);
        assert_eq!(squeezed.right, RIGHT_MIN_WIDTH);
        assert!(
            (squeezed.sidebar
                + squeezed.chat
                + squeezed.right
                + SHELL_GUTTER * 2.0
                + PANE_GAP
                - 1060.0)
                .abs()
                < 0.05
        );

        // Garbage values from a hand-edited layout.json fall back to auto.
        let garbage = resolve_panes(
            1400.0,
            &LayoutPrefs {
                sidebar_width: Some(f32::NAN),
                chat_width: Some(f32::INFINITY),
            },
        );
        assert_eq!(garbage, default);
    }

    #[test]
    fn effort_choices_follow_model_and_provider_capabilities() {
        let routes = built_in_models();
        assert_eq!(
            supported_efforts(&routes, "https://api.deepseek.com", "deepseek-flash"),
            Some(vec![
                "low".to_string(),
                "high".to_string(),
                "max".to_string()
            ])
        );
        assert_eq!(
            supported_efforts(&routes, "https://gateway.example/v1", "gpt-4o-mini"),
            None
        );
        assert_eq!(
            supported_efforts(&routes, "https://gateway.example/v1", "deepseek-v4-pro"),
            Some(vec![
                "low".to_string(),
                "high".to_string(),
                "max".to_string()
            ])
        );
        assert_eq!(
            normalize_effort_for_model(&routes, "https://api.deepseek.com", "deepseek-flash", "max"),
            "max"
        );
        assert_eq!(
            normalize_effort_for_model(&routes, "https://api.deepseek.com", "deepseek-flash", "none"),
            "none"
        );

        // A model that only supports low/high falls back to its default when
        // the previously selected level was max.
        let limited = vec![ModelRoute {
            id: "custom-deepseek".to_string(),
            name: "Custom".to_string(),
            context_window: None,
            max_output_tokens: None,
            input_modalities: vec![],
            effort_levels: vec!["low".to_string(), "high".to_string()],
            default_effort: Some("low".to_string()),
        }];
        assert_eq!(
            normalize_effort_for_model(&limited, "https://api.deepseek.com", "custom-deepseek", "max"),
            "low"
        );
    }

    #[test]
    fn pending_quotes_are_prepended_to_the_user_message() {
        let block = format_quote_block("  gt6/42 换外屏\n需要确认型号  ", "01:13");
        assert_eq!(
            block,
            "> 引用 Pima 的回复（01:13）：\n> gt6/42 换外屏\n> 需要确认型号"
        );
        assert!(format_quote_block("   \n", "01:13").is_empty());
        let quotes = vec![PendingQuote {
            text: "gt6/42 换外屏\n需要确认型号".to_string(),
            time: "01:13".to_string(),
        }];
        assert_eq!(
            compose_user_message("  我想换成 GT6/46  ", &quotes),
            format!("{block}\n\n我想换成 GT6/46")
        );
        assert_eq!(compose_user_message("   ", &quotes), block);
        assert_eq!(compose_user_message("普通问题", &[]), "普通问题");
        let two = vec![
            quotes[0].clone(),
            PendingQuote {
                text: "再引用一段".to_string(),
                time: "01:14".to_string(),
            },
        ];
        assert_eq!(
            compose_user_message("继续", &two),
            format!(
                "{block}\n\n> 引用 Pima 的回复（01:14）：\n> 再引用一段\n\n继续"
            )
        );
    }

    #[test]
    fn quote_range_indices_snap_to_char_boundaries() {
        let text = "报价 ¥65";
        assert_eq!(clamp_char_boundary(text, 0), 0);
        assert_eq!(clamp_char_boundary(text, 1), 0);
        assert_eq!(clamp_char_boundary(text, text.len() + 9), text.len());
        assert!(text.is_char_boundary(clamp_char_boundary(text, text.len() - 1)));
    }
}
