//! Pima's three-pane workbench.
//!
//! Visual language follows the Codex desktop baseline: a light gray shell, a
//! quiet navigation rail, a compact conversation card and a dominant quote
//! workspace, grayscale hierarchy, inverse-neutral primary actions, and blue
//! reserved for focus/selection. The right panel is a responsive master–detail
//! quote tool: model index → model detail / search → inline price edit, plus a
//! clean quote sheet; model routing lives behind the model badge and sidebar
//! connection card.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, BoxShadow, Context, CursorStyle, Div, Element, ElementId, Entity,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, MouseButton, Pixels, SharedString,
    StyledText, TextLayout, Window, div, fill, hsla, point, prelude::*, px, relative, rgb, rgba,
    size,
};
use quote_agent::agent::ModelRoute;
use quote_agent::quote::{BookRow, confirmed_detail, confirmed_title};
use quote_agent::service::{
    DEFAULT_MODEL, effort_label, is_deepseek_endpoint, normalize_reasoning_effort,
};
use quote_agent::usage::estimate_cost;

use super::{
    MainView, Modal, NoticeKind, PANE_GAP, PaneWidths, ReplyBlockHit, ResizePane, SHELL_GUTTER,
    RightTab, normalize_effort_for_model, price_text, resolve_panes, supported_efforts,
};
use crate::input::TextInput;
use crate::theme::*;

// ---------------------------------------------------------------------------
// Shared little pieces
// ---------------------------------------------------------------------------

fn shadow_surface() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(3.), hsla(0., 0., 0., 0.07)).blur_radius(px(18.))]
}

fn shadow_sidebar_active() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(1.), hsla(0., 0., 0., 0.05)).blur_radius(px(4.))]
}

fn shadow_tab() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(1.), hsla(0., 0., 0., 0.06)).blur_radius(px(3.))]
}

fn shadow_composer() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(4.), hsla(0., 0., 0., 0.07)).blur_radius(px(20.))]
}

fn shadow_modal() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), px(24.), hsla(0., 0., 0., 0.18)).blur_radius(px(72.))]
}

fn dot(color: u32, size: f32) -> Div {
    div().size(px(size)).rounded_full().bg(rgb(color)).flex_shrink_0()
}

fn short_time(value: &str) -> String {
    if value.len() >= 16 {
        value[11..16].to_string()
    } else {
        value.to_string()
    }
}

fn session_time_label(value: &str) -> String {
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if value.starts_with(&today) && value.len() >= 16 {
        value[11..16].to_string()
    } else if value.len() >= 10 {
        value[5..10].to_string()
    } else {
        String::new()
    }
}

fn active_model_id(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        DEFAULT_MODEL.to_string()
    } else {
        trimmed.to_string()
    }
}

fn model_short_label(routes: &[ModelRoute], model_id: &str) -> String {
    let display = routes
        .iter()
        .find(|route| route.id == model_id)
        .map(|route| route.name.as_str())
        .unwrap_or(model_id);
    let short = display.strip_prefix("DeepSeek-").unwrap_or(display);
    let short = if short.trim().is_empty() {
        model_id
    } else {
        short.trim()
    };
    let mut chars = short.chars();
    let mut label: String = chars.by_ref().take(16).collect();
    if chars.next().is_some() {
        label.push('…');
    }
    label
}

fn format_token_limit(tokens: u64) -> String {
    if tokens >= 1_048_576 {
        let millions = tokens as f64 / 1_048_576.0;
        if (millions - millions.round()).abs() < 0.05 {
            format!("{}M", millions.round() as u64)
        } else {
            format!("{millions:.1}M")
        }
    } else if tokens >= 1024 {
        let thousands = tokens as f64 / 1024.0;
        if (thousands - thousands.round()).abs() < 0.05 {
            format!("{}K", thousands.round() as u64)
        } else {
            format!("{thousands:.0}K")
        }
    } else {
        tokens.to_string()
    }
}

fn modalities_label(route: &ModelRoute) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for modality in &route.input_modalities {
        let label = match modality.as_str() {
            "text" => "文本",
            "image" => "图像",
            other => other,
        };
        if !parts.contains(&label) {
            parts.push(label);
        }
    }
    if parts.is_empty() {
        "文本".to_string()
    } else {
        parts.join(" / ")
    }
}

fn provider_label(base_url: &str) -> &'static str {
    if is_deepseek_endpoint(base_url) {
        "DeepSeek"
    } else {
        "自定义 API"
    }
}

fn format_integer(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let value = tokens as f64 / 1_000_000.0;
        if (value - value.round()).abs() < 0.005 {
            format!("{}M", value.round() as u64)
        } else {
            format!("{value:.1}M")
        }
    } else if tokens >= 1_000 {
        let value = tokens as f64 / 1_000.0;
        if (value - value.round()).abs() < 0.05 {
            format!("{}K", value.round() as u64)
        } else {
            format!("{value:.1}K")
        }
    } else {
        tokens.to_string()
    }
}

fn format_cost_cny(cny: f64) -> String {
    if cny <= 0.0 {
        "¥0.00".to_string()
    } else if cny >= 1.0 {
        format!("¥{cny:.2}")
    } else if cny >= 0.0001 {
        format!("¥{cny:.4}")
    } else {
        "<¥0.0001".to_string()
    }
}

fn usage_chip_label(usage: &quote_agent::usage::TokenUsage, model: &str, at: &str) -> String {
    let tokens = format!("本轮 {} tok", format_compact_tokens(usage.total_tokens));
    match estimate_cost(usage, model, at) {
        Some(cost) => format!("{tokens} · 约 {}", format_cost_cny(cost.total_cny)),
        None => tokens,
    }
}

fn color_swatch(name: &str) -> u32 {
    if name.contains('黑') {
        0x2D302E
    } else if name.contains('银') {
        0x9DA8AA
    } else if name.contains('金') {
        0xC6A24B
    } else if name.contains('绿') {
        0x4E8468
    } else if name.contains('蓝') {
        0x4E78A8
    } else if name.contains('棕') {
        0x826246
    } else if name.contains('白') {
        0xE8E3D9
    } else if name.contains('灰') {
        0x8E8E8E
    } else if name.contains('粉') {
        0xD39CA8
    } else if name.contains('紫') {
        0x8A73AC
    } else if name.contains('橙') {
        0xD58B4A
    } else if name.contains('红') {
        0xB9584A
    } else {
        MUTED
    }
}

fn text_field(
    input: &Entity<TextInput>,
    window: &Window,
    cx: &Context<MainView>,
    height: f32,
) -> Div {
    let focused = input.read(cx).is_focused(window);
    div()
        .flex()
        .items_center()
        .w_full()
        .h(px(height))
        .px(px(10.))
        .rounded(px(8.))
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(if focused { BLUE_FOCUS } else { BORDER_STRONG }))
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(rgb(INK))
        .child(input.clone())
}

fn field_group(
    label: &'static str,
    input: &Entity<TextInput>,
    window: &Window,
    cx: &Context<MainView>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .w_full()
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(16.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(INK_SOFT))
                .child(label),
        )
        .child(text_field(input, window, cx, 38.))
}

fn hint(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    div()
        .text_size(px(11.))
        .line_height(px(17.))
        .text_color(rgb(MUTED))
        .child(text)
}

fn primary_button(label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(36.))
        .px(px(14.))
        .rounded(px(8.))
        .bg(rgb(PRIMARY))
        .text_color(rgb(SURFACE))
        .text_size(px(12.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.bg(rgb(PRIMARY_HOVER)))
        .child(label)
}

fn ghost_button(label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(36.))
        .px(px(14.))
        .rounded(px(8.))
        .bg(rgba(0x00000000))
        .border_1()
        .border_color(rgb(BORDER_STRONG))
        .text_color(rgb(INK_SOFT))
        .text_size(px(12.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.bg(rgb(SURFACE_SOFT)))
        .child(label)
}

fn danger_button(label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(36.))
        .px(px(14.))
        .rounded(px(8.))
        .bg(rgb(DANGER))
        .text_color(rgb(SURFACE))
        .text_size(px(12.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.bg(rgb(0x9E3E34)))
        .child(label)
}

fn form_error_box(message: &str) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(8.))
        .w_full()
        .px(px(10.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(rgb(DANGER_SOFT))
        .border_1()
        .border_color(rgb(DANGER_BORDER))
        .text_size(px(11.5))
        .line_height(px(18.))
        .text_color(rgb(DANGER))
        .child(message.to_string())
}

// ---------------------------------------------------------------------------
// Root + workspace surface
// ---------------------------------------------------------------------------

pub(crate) fn render_root(
    this: &mut MainView,
    window: &mut Window,
    cx: &mut Context<MainView>,
) -> Div {
    let viewport_width = f32::from(window.viewport_size().width);
    let panes = resolve_panes(viewport_width, &this.layout_prefs);
    let sidebar = render_sidebar(this, window, cx, panes.sidebar);
    let sidebar_divider = pane_divider(
        this,
        "pane-divider-sidebar",
        ResizePane::Sidebar,
        SHELL_GUTTER,
        panes,
        cx,
    );
    let workspace = render_workspace(this, window, cx, panes);
    let modal = if this.modal.is_some() {
        Some(render_modal(this, window, cx).into_any_element())
    } else {
        None
    };
    // While a divider is dragged this transparent layer sits above every pane:
    // the whole window keeps the resize cursor and the drag keeps tracking even
    // when the pointer leaves the 12px gap.
    let resize_overlay = this.resize_drag.map(|_| {
        div()
            .id("pane-resize-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .cursor(CursorStyle::ResizeColumn)
            .on_mouse_move(cx.listener(
                |this, event: &gpui::MouseMoveEvent, window, cx| {
                    this.update_pane_resize(event.position, event.pressed_button, window, cx)
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    // A click with no movement can finish before the overlay
                    // paints; landing on it any other way simply ends the drag.
                    this.finish_pane_resize(event.position, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    this.finish_pane_resize(event.position, window, cx)
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                    this.finish_pane_resize(event.position, window, cx)
                }),
            )
    });
    div()
        .relative()
        .flex()
        .size_full()
        .bg(rgb(SHELL))
        .font_family("Microsoft YaHei UI")
        .text_size(px(14.))
        .line_height(px(22.))
        .text_color(rgb(INK))
        .on_action(cx.listener(MainView::copy_selected_text))
        .on_action(cx.listener(MainView::dismiss))
        .child(sidebar)
        .child(sidebar_divider)
        .child(workspace)
        .children(modal)
        .children(resize_overlay)
}

/// The 12px gap between two panes, draggable to resize the left pane of the
/// pair. Hovering (or dragging) reveals a thin centered indicator; double-click
/// restores that pane's automatic width.
fn pane_divider(
    this: &MainView,
    id: &'static str,
    pane: ResizePane,
    width: f32,
    widths: PaneWidths,
    cx: &mut Context<MainView>,
) -> AnyElement {
    let dragging = this
        .resize_drag
        .is_some_and(|drag| drag.pane == pane);
    let group_name = SharedString::from(format!("{id}-group"));
    let indicator = if dragging {
        rgb(BLUE_FOCUS)
    } else {
        rgb(0xC2C2BB)
    };
    let mut bar = div()
        .w(px(3.))
        .h(px(44.))
        .rounded(px(2.))
        .group_hover(group_name.clone(), move |style| style.bg(indicator));
    if dragging {
        bar = bar.bg(rgb(BLUE_FOCUS));
    }
    div()
        .id(id)
        .group(group_name)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .w(px(width))
        .h_full()
        .cursor(CursorStyle::ResizeColumn)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                this.begin_pane_resize(pane, event, widths, cx)
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                // A quick click can release before the drag overlay has painted.
                this.finish_pane_resize(event.position, window, cx)
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                this.finish_pane_resize(event.position, window, cx)
            }),
        )
        .child(bar)
        .into_any_element()
}

fn render_workspace(
    this: &mut MainView,
    window: &mut Window,
    cx: &mut Context<MainView>,
    panes: PaneWidths,
) -> Div {
    let chat = render_chat(this, window, cx, panes.chat);
    let chat_divider = pane_divider(
        this,
        "pane-divider-chat",
        ResizePane::Chat,
        PANE_GAP,
        panes,
        cx,
    );
    let right = render_right(this, window, cx, panes.right);
    div()
        .flex()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .pt(px(SHELL_GUTTER))
        .pr(px(SHELL_GUTTER))
        .pb(px(SHELL_GUTTER))
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .w(px(panes.chat))
                .h_full()
                .bg(rgb(CHAT_BG))
                .rounded(px(16.))
                .border_1()
                .border_color(rgb(BORDER))
                .shadow(shadow_surface())
                .overflow_hidden()
                .child(chat),
        )
        .child(chat_divider)
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .bg(rgb(SURFACE))
                .rounded(px(16.))
                .border_1()
                .border_color(rgb(BORDER))
                .shadow(shadow_surface())
                .overflow_hidden()
                .child(right),
        )
}

// ---------------------------------------------------------------------------
// Left: sessions sidebar (sits on the gray shell)
// ---------------------------------------------------------------------------

fn render_sidebar(
    this: &mut MainView,
    _window: &mut Window,
    cx: &mut Context<MainView>,
    sidebar_width: f32,
) -> Div {
    let sessions = this.sessions.clone();
    let active_id = this.active_id.clone();
    let configured = !this.config().api_key.trim().is_empty();

    let mut session_rows: Vec<AnyElement> = Vec::new();
    for session in &sessions {
        let active = session.id == active_id;
        let select_id = session.id.clone();
        let delete_id = session.id.clone();
        let time_label = session_time_label(&session.updated_at);

        let mut main = div()
            .id(SharedString::from(format!("session-select-{}", session.id)))
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .px(px(9.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_session(&select_id, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .font_weight(if active {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .text_color(rgb(SIDEBAR_TEXT))
                    .child(session.title.clone()),
            );
        if !active {
            main = main.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(10.))
                    .text_color(rgb(SIDEBAR_FAINT))
                    .child(time_label),
            );
        }

        let row = div()
            .id(SharedString::from(format!("session-row-{}", session.id)))
            .flex()
            .items_center()
            .h(px(38.))
            .rounded(px(10.))
            .bg(if active {
                rgb(SIDEBAR_ACTIVE)
            } else {
                rgba(0x00000000)
            })
            .border_1()
            .border_color(if active {
                rgb(0xE5E5DF)
            } else {
                rgba(0x00000000)
            })
            .when(active, |el| el.shadow(shadow_sidebar_active()))
            .hover(|style| {
                if active {
                    style
                } else {
                    style.bg(rgb(SIDEBAR_HOVER))
                }
            })
            .child(main)
            .when(active, |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("session-delete-{}", session.id)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .mr(px(6.))
                        .rounded(px(6.))
                        .text_size(px(14.))
                        .text_color(rgb(SIDEBAR_FAINT))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(0x00000010)).text_color(rgb(INK)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.delete_session(&delete_id, window, cx);
                        }))
                        .child("×"),
                )
            });
        session_rows.push(row.into_any_element());
    }

    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(sidebar_width))
        .h_full()
        .bg(rgb(SIDEBAR_BG))
        .text_color(rgb(SIDEBAR_TEXT))
        .px(px(14.))
        .pt(px(12.))
        .pb(px(12.))
        // brand
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .h(px(42.))
                .px(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(26.))
                                .rounded(px(7.))
                                .bg(rgb(PRIMARY))
                                .text_color(rgb(SURFACE))
                                .font_family("Segoe UI")
                                .text_size(px(15.))
                                .font_weight(gpui::FontWeight::BOLD)
                                .child("P"),
                        )
                        .child(
                            div()
                                .font_family("Segoe UI")
                                .text_size(px(18.))
                                .line_height(px(22.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(INK))
                                .child("Pima"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(16.))
                        .text_color(rgb(SIDEBAR_MUTED))
                        .child("报价工作台"),
                ),
        )
        // new chat
        .child(
            div()
                .id("new-session")
                .flex()
                .items_center()
                .gap(px(8.))
                .h(px(38.))
                .px(px(10.))
                .mt(px(10.))
                .rounded(px(10.))
                .bg(rgb(0xFAFAF8))
                .border_1()
                .border_color(rgb(SIDEBAR_BORDER))
                .shadow(shadow_sidebar_active())
                .cursor_pointer()
                .hover(|style| {
                    style
                        .bg(rgb(SURFACE))
                        .border_color(rgb(BORDER_STRONG))
                })
                .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(18.))
                        .rounded(px(5.))
                        .bg(rgb(SURFACE_SOFT2))
                        .text_size(px(17.))
                        .line_height(px(18.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(INK_SOFT))
                        .child("+"),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(INK))
                        .child("新建会话"),
                ),
        )
        // section label
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .mt(px(18.))
                .mb(px(6.))
                .px(px(8.))
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(16.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(SIDEBAR_MUTED))
                        .child("会话"),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgb(SIDEBAR_FAINT))
                        .child(format!("{}", sessions.len())),
                ),
        )
        // session list
        .child(
            div()
                .id("sessions-scroll")
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .overflow_y_scroll()
                .children(session_rows),
        )
        // footer: one quiet settings entry; provider/model info lives in the composer.
        .child(
            div()
                .flex_shrink_0()
                .mt(px(8.))
                .pt(px(8.))
                .border_t_1()
                .border_color(rgb(SIDEBAR_BORDER))
                .child(
                    div()
                        .id("open-settings")
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .h(px(36.))
                        .px(px(10.))
                        .rounded(px(9.))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(SIDEBAR_HOVER)))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_settings(window, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .when(!configured, |el| el.child(dot(0xC28C4A, 5.)))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(rgb(INK_SOFT))
                                        .child("设置"),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(16.))
                                .text_color(rgb(SIDEBAR_FAINT))
                                .child("›"),
                        ),
                ),
        )
}

// ---------------------------------------------------------------------------
// Center: conversation
// ---------------------------------------------------------------------------

fn render_chat(
    this: &mut MainView,
    window: &mut Window,
    cx: &mut Context<MainView>,
    chat_width: f32,
) -> Div {
    let active_title = this
        .active_session()
        .map(|session| session.title.clone())
        .unwrap_or_else(|| "新会话".to_string());
    let messages = this
        .active_session()
        .map(|session| session.messages.clone())
        .unwrap_or_default();
    let config = this.config();
    let configured = !config.api_key.trim().is_empty();
    let active_model = active_model_id(&config.model);
    let model_short = model_short_label(&this.model_routes, &active_model);
    let effort = normalize_reasoning_effort(&config.reasoning_effort);
    let sending = this.sending;
    let draft = this.chat_input.read(cx).text(cx);
    let can_send = !sending && !draft.trim().is_empty();

    // 54px thread header, aligned with the inspector header. The model picker
    // lives in the composer, so the header stays a quiet conversation title.
    let header = div()
        .flex()
        .items_center()
        .h(px(54.))
        .flex_shrink_0()
        .px(px(16.))
        .border_b_1()
        .border_color(rgb(HAIRLINE))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(13.5))
                .line_height(px(20.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(INK))
                .child(active_title),
        );

    let body: AnyElement = if messages.is_empty() {
        render_empty_state().into_any_element()
    } else {
        let mut message_elements: Vec<AnyElement> = Vec::new();
        for message in &messages {
            if message.role == "user" {
                message_elements.push(render_user_message(this, message, cx).into_any_element());
            } else {
                message_elements
                    .push(render_assistant_message(this, message, cx).into_any_element());
            }
        }
        if sending {
            message_elements.push(render_thinking().into_any_element());
        }
        let copy_pill = render_selection_copy_pill(this, cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .child(
                div()
                    .id("messages-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&this.messages_scroll)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(22.))
                            .w_full()
                            .px(px(16.))
                            .pt(px(22.))
                            .pb(px(12.))
                            .children(message_elements),
                    ),
            )
            .children(copy_pill)
            .into_any_element()
    };

    // Floating "复制选中" pill anchored beside the drag-selection endpoint so
    // it stays visible even when the message bubble is taller than the chat.
    fn render_selection_copy_pill(
        this: &MainView,
        cx: &mut Context<MainView>,
    ) -> Option<AnyElement> {
        let state = this.inline_quote.as_ref()?;
        if state.dragging {
            return None;
        }
        let selected = state
            .selection
            .as_ref()
            .and_then(|selection| state.full_text.get(selection.clone()))?;
        if selected.trim().is_empty() {
            return None;
        }
        let anchor = state.popup?;
        let bounds = this.messages_scroll.bounds();
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return None;
        }
        let pill_width = px(92.);
        let pill_height = px(32.);
        let margin = px(8.);
        let max_x = (bounds.size.width - pill_width - margin).max(margin);
        let max_y = (bounds.size.height - pill_height - margin).max(margin);
        let x = (anchor.x + px(6.) - bounds.left()).clamp(margin, max_x);
        let y = (anchor.y + px(14.) - bounds.top()).clamp(margin, max_y);
        Some(
            div()
                .id("copy-inline-selected")
                .absolute()
                .left(x)
                .top(y)
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .h(px(30.))
                .px(px(12.))
                .rounded_full()
                .bg(rgb(PRIMARY))
                .shadow(shadow_tab())
                .text_size(px(11.5))
                .line_height(px(16.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(SURFACE))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(PRIMARY_HOVER)))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.copy_inline_selection(window, cx)
                }))
                .child("复制选中")
                .into_any_element(),
        )
    }

    // Error banner, compact and in context.
    let error_banner = if let Some(error) = this.error.clone() {
        let has_retry = this
            .active_session()
            .and_then(|session| session.messages.last())
            .map(|message| message.role == "user")
            .unwrap_or(false);
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .w_full()
            .px(px(11.))
            .py(px(9.))
            .rounded(px(10.))
            .bg(rgb(DANGER_SOFT))
            .border_1()
            .border_color(rgb(DANGER_BORDER))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(11.5))
                    .line_height(px(18.))
                    .text_color(rgb(DANGER))
                    .child(format!("发送失败：{error}")),
            );
        if has_retry {
            row = row.child(
                div()
                    .id("retry-last")
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(26.))
                    .px(px(9.))
                    .rounded(px(7.))
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(DANGER_BORDER))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0xFFF9F8)))
                    .on_click(cx.listener(|this, _, window, cx| this.retry_last(window, cx)))
                    .child("重试"),
            );
        }
        row = row.child(
            div()
                .id("dismiss-error")
                .flex_shrink_0()
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_size(px(14.))
                .text_color(rgb(DANGER))
                .cursor_pointer()
                .hover(|style| style.bg(rgba(0xFFFFFFAA)))
                .on_click(cx.listener(|this, _, _, cx| this.dismiss_error(cx)))
                .child("×"),
        );
        Some(
            div()
                .flex()
                .flex_col()
                .items_center()
                .flex_shrink_0()
                .px(px(16.))
                .pb(px(8.))
                .child(row),
        )
    } else {
        None
    };

    // Floating, Codex-style composer.
    let chat_focused = this.chat_input.read(cx).handle().is_focused(window);
    let effort_text = format!("思考{}", effort_label(&effort));
    let has_pending_quote = !this.pending_quotes.is_empty();
    let composer_hint = if sending {
        "正在等待回复…".to_string()
    } else if has_pending_quote && draft.trim().is_empty() {
        "输入你的问题后按 Enter 发送".to_string()
    } else if chat_width >= 450.0 {
        "Enter 发送 · Shift + Enter 换行".to_string()
    } else {
        "Enter 发送".to_string()
    };
    let quote_chips: Vec<AnyElement> = this
        .pending_quotes
        .iter()
        .enumerate()
        .map(|(index, quote)| {
            let preview = quote
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            div()
                .id(SharedString::from(format!("pending-quote-{index}")))
                .flex()
                .items_center()
                .gap(px(6.))
                .w_full()
                .px(px(8.))
                .py(px(5.))
                .rounded(px(8.))
                .bg(rgb(BLUE_PALE))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(18.))
                        .line_height(px(20.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(0x3B6FD8))
                        .child("“"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(12.))
                        .line_height(px(19.))
                        .text_color(rgb(0x3B6FD8))
                        .child(preview),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("remove-quote-{index}")))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(px(5.))
                        .text_size(px(13.))
                        .line_height(px(16.))
                        .text_color(rgb(0x6B83B5))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0xE4ECFC)).text_color(rgb(INK)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_pending_quote(index, window, cx)
                        }))
                        .child("×"),
                )
                .into_any_element()
        })
        .collect();
    let quote_preview = (!quote_chips.is_empty()).then(|| {
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .w_full()
            .children(quote_chips)
    });
    let model_picker = div()
        .id("composer-model")
        .flex()
        .items_center()
        .gap(px(7.))
        .flex_shrink_0()
        .h(px(40.))
        .pl(px(9.))
        .pr(px(7.))
        .rounded(px(10.))
        .bg(rgb(SURFACE_SOFT))
        .border_1()
        .border_color(rgb(HAIRLINE))
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(rgb(SURFACE_SOFT2))
                .border_color(rgb(BORDER_STRONG))
        })
        .on_click(cx.listener(|this, _, window, cx| this.open_model_picker(window, cx)))
        .child(dot(if configured { SUCCESS } else { 0xC28C4A }, 6.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .min_w(px(0.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(INK))
                        .child(provider_label(&config.base_url)),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(9.5))
                        .line_height(px(13.))
                        .text_color(rgb(MUTED))
                        .child(format!("{model_short} · {effort_text}")),
                ),
        )
        .child(
            div()
                .text_size(px(10.))
                .text_color(rgb(FAINT))
                .child("▾"),
        );
    let composer = div()
        .flex()
        .flex_col()
        .items_center()
        .flex_shrink_0()
        .w_full()
        .px(px(16.))
        .pt(px(6.))
        .pb(px(16.))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(13.))
                .pt(px(12.))
                .pb(px(10.))
                .rounded(px(18.))
                .bg(rgb(SURFACE))
                .border_1()
                .border_color(rgb(if chat_focused { 0xB6C7EC } else { BORDER_STRONG }))
                .shadow(shadow_composer())
                // Clicking anywhere on the composer card — not just the text
                // row itself — puts the caret into the input.
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                    let handle = this.chat_input.read(cx).handle();
                    window.focus(&handle, cx);
                }))
                .children(quote_preview)
                .child(
                    div()
                        .w_full()
                        .min_h(px(24.))
                        .text_size(px(14.))
                        .line_height(px(22.))
                        .text_color(rgb(INK))
                        .child(this.chat_input.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(rgb(FAINT))
                                .child(composer_hint),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .flex_shrink_0()
                                .child(model_picker)
                                .child(
                                    div()
                                        .id("send-message")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .flex_shrink_0()
                                        .size(px(30.))
                                        .rounded_full()
                                        .bg(rgb(if can_send {
                                            PRIMARY
                                        } else {
                                            PRIMARY_DISABLED
                                        }))
                                        .text_size(px(15.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(rgb(if can_send { SURFACE } else { FAINT }))
                                        .cursor_pointer()
                                        .when(can_send, |el| {
                                            el.hover(|style| style.bg(rgb(PRIMARY_HOVER)))
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send_message(window, cx);
                                        }))
                                        .child(if sending { "…" } else { "↑" }),
                                ),
                        ),
                ),
        );

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .child(header)
        .child(body)
        .children(error_banner)
        .child(composer)
}

fn render_empty_state() -> impl IntoElement {
    // The empty thread stays deliberately quiet: one centered Pima lockup
    // (mark + wordmark). Model routing and DeepSeek setup remain available
    // from the composer's model selector and the bottom-left connection card.
    div()
        .id("messages-empty")
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(38.))
                        .rounded(px(10.))
                        .bg(rgb(PRIMARY))
                        .font_family("Segoe UI")
                        .text_size(px(21.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(SURFACE))
                        .child("P"),
                )
                .child(
                    div()
                        .font_family("Segoe UI")
                        .text_size(px(24.))
                        .line_height(px(30.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(INK))
                        .child("Pima"),
                ),
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UserQuote {
    time: String,
    text: String,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUserMessage {
    quotes: Vec<UserQuote>,
    body: String,
}

/// Recognise a Pima quote header such as `> 引用 Pima 的回复（01:13）：`.
fn parse_quote_header(line: &str) -> Option<String> {
    let rest = line
        .trim()
        .strip_prefix("> 引用 Pima 的回复")?
        .strip_suffix('：')?;
    if rest.is_empty() {
        return Some(String::new());
    }
    let time = rest.strip_prefix('（')?.strip_suffix('）')?;
    Some(time.to_string())
}

/// Split a stored user message into leading Pima quote blocks and the typed
/// question. Messages without a Pima quote header stay untouched as plain body.
fn parse_user_message(content: &str) -> ParsedUserMessage {
    let mut lines = content.lines().peekable();
    let mut quotes = Vec::new();
    loop {
        while lines.peek().is_some_and(|line| line.trim().is_empty()) {
            lines.next();
        }
        let Some(first) = lines.peek().copied() else {
            break;
        };
        let Some(time) = parse_quote_header(first) else {
            break;
        };
        lines.next();
        let mut quote_lines: Vec<String> = Vec::new();
        while let Some(line) = lines.peek().copied() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("> ") {
                quote_lines.push(rest.to_string());
                lines.next();
            } else if trimmed == ">" {
                quote_lines.push(String::new());
                lines.next();
            } else {
                break;
            }
        }
        quotes.push(UserQuote {
            time,
            text: quote_lines.join("\n").trim().to_string(),
        });
    }
    let mut body_lines: Vec<&str> = lines.collect();
    while body_lines.first().is_some_and(|line| line.trim().is_empty()) {
        body_lines.remove(0);
    }
    while body_lines.last().is_some_and(|line| line.trim().is_empty()) {
        body_lines.pop();
    }
    ParsedUserMessage {
        quotes,
        body: body_lines.join("\n"),
    }
}

fn user_text_line(text: SelectableReplyText) -> Div {
    div()
        .min_h(px(22.))
        .text_size(px(13.5))
        .line_height(px(22.))
        .text_color(rgb(USER_TEXT))
        .child(text)
}

/// Lines of a sent user message that can be dragged over: the typed body, or
/// the whole message when it carries no Pima quote blocks.
fn user_selectable_lines(content: &str) -> Vec<String> {
    let parsed = parse_user_message(content);
    if parsed.quotes.is_empty() {
        content.split('\n').map(str::to_string).collect()
    } else if parsed.body.is_empty() {
        Vec::new()
    } else {
        parsed.body.split('\n').map(str::to_string).collect()
    }
}

/// Byte ranges of each line inside the newline-joined selectable text.
fn line_byte_ranges(lines: &[String]) -> Vec<(usize, usize)> {
    let mut offset = 0usize;
    let mut ranges = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            offset += 1;
        }
        let start = offset;
        offset += line.len();
        ranges.push((start, offset));
    }
    ranges
}

fn user_quote_strip(text: &str) -> Div {
    let preview = text.split_whitespace().collect::<Vec<_>>().join(" ");
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .w_full()
        .px(px(8.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(rgb(BLUE_PALE))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(18.))
                .line_height(px(20.))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(rgb(0x3B6FD8))
                .child("“"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(12.))
                .line_height(px(19.))
                .text_color(rgb(0x3B6FD8))
                .child(preview),
        )
}

fn render_user_message(
    this: &MainView,
    message: &quote_agent::service::ChatMessage,
    cx: &mut Context<MainView>,
) -> Div {
    let parsed = parse_user_message(&message.content);
    let lines = user_selectable_lines(&message.content);
    let full_text = lines.join("\n");
    let ranges = line_byte_ranges(&lines);
    let active_selection = this
        .inline_quote
        .as_ref()
        .filter(|state| state.message_id == message.id)
        .and_then(|state| state.selection.clone())
        .filter(|range| !range.is_empty());
    // While a message is selected, keep using the same block registry the
    // selection state points at, so every re-render (including auto-scroll
    // frames) refreshes the `TextLayout` handles the drag hit-testing reads.
    let blocks: Rc<RefCell<Vec<ReplyBlockHit>>> = this
        .inline_quote
        .as_ref()
        .filter(|state| state.message_id == message.id)
        .map(|state| state.blocks.clone())
        .unwrap_or_else(|| Rc::new(RefCell::new(Vec::new())));
    blocks.borrow_mut().clear();
    let mut body_elements: Vec<AnyElement> = Vec::new();
    for (line, (start, end)) in lines.iter().zip(ranges) {
        let display = if line.trim().is_empty() {
            " ".to_string()
        } else {
            line.clone()
        };
        let layout = Rc::new(RefCell::new(None));
        blocks.borrow_mut().push(ReplyBlockHit {
            start,
            end,
            layout: layout.clone(),
        });
        let local_selection = active_selection.as_ref().and_then(|range| {
            let from = range.start.max(start);
            let to = range.end.min(end);
            (from < to).then_some((from - start)..(to - start))
        });
        body_elements.push(
            user_text_line(SelectableReplyText {
                text: StyledText::new(display),
                selection: local_selection,
                layout,
            })
            .into_any_element(),
        );
    }

    let message_id = message.id.clone();
    let full_text_for_down = full_text.clone();
    let blocks_for_down = blocks.clone();
    let selectable_body = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .cursor(CursorStyle::IBeam)
        .track_focus(&this.selection_focus)
        .on_action(cx.listener(MainView::copy_selected_text))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                window.focus(&this.selection_focus, cx);
                this.reply_select_start(
                    &message_id,
                    &full_text_for_down,
                    blocks_for_down.clone(),
                    event.position,
                    cx,
                );
            }),
        )
        .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
            this.reply_select_update(event.position, cx)
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                this.reply_select_end(event.position, window, cx)
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                this.reply_select_end(event.position, window, cx)
            }),
        )
        .children(body_elements);

    let mut bubble = div()
        .max_w(relative(0.88))
        .px(px(12.))
        .py(px(9.))
        .rounded(px(14.))
        .bg(rgb(USER_BUBBLE))
        .flex()
        .flex_col()
        .gap(px(6.));
    if parsed.quotes.is_empty() {
        bubble = bubble.child(selectable_body);
    } else {
        for quote in &parsed.quotes {
            bubble = bubble.child(user_quote_strip(&quote.text));
        }
        if !parsed.body.is_empty() {
            bubble = bubble.child(selectable_body);
        }
    }

    let copied = if parsed.quotes.is_empty() {
        message.content.clone()
    } else {
        parsed.body.clone()
    };
    let column = div()
        .flex()
        .flex_col()
        .items_end()
        .gap(px(6.))
        .w_full()
        .child(bubble);
    column.child(
        div()
            .flex()
            .items_center()
            .gap(px(7.))
            .min_h(px(22.))
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgb(FAINT))
                    .child(short_time(&message.created_at)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("copy-user-{}", message.id)))
                    .px(px(5.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .text_size(px(10.5))
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(SURFACE_SOFT)).text_color(rgb(INK)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_reply(copied.clone(), cx)
                    }))
                    .child("复制"),
            ),
    )
}

fn render_assistant_message(
    this: &MainView,
    message: &quote_agent::service::ChatMessage,
    cx: &mut Context<MainView>,
) -> Div {
    let content = render_markdown_selectable(this, message, cx);
    let mut column = div().flex().flex_col().gap(px(9.)).w_full();

    if !message.activities.is_empty() {
        let mut chips: Vec<AnyElement> = Vec::new();
        for activity in &message.activities {
            chips.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .bg(rgb(SURFACE_SOFT))
                    .text_size(px(10.5))
                    .line_height(px(16.))
                    .text_color(rgb(INK_SOFT))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(if activity.changed { SUCCESS } else { MUTED }))
                            .child("✓"),
                    )
                    .child(activity.label.clone())
                    .into_any_element(),
            );
        }
        column = column.child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(chips),
        );
    }

    column = column.child(content);

    let has_inline_selection = this.inline_quote.as_ref().is_some_and(|state| {
        state.message_id == message.id
            && !state.dragging
            && state
                .selection
                .as_ref()
                .is_some_and(|selection| !selection.is_empty())
    });
    if has_inline_selection {
        column = column.child(
            div().flex().items_center().w_full().child(
                div()
                    .id("quote-inline-selected")
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(28.))
                    .px(px(11.))
                    .rounded_full()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER_STRONG))
                    .shadow(shadow_tab())
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(INK_SOFT))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgb(SURFACE_SOFT))
                            .text_color(rgb(INK))
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.quote_inline_selection(window, cx)
                    }))
                    .child("引用文本"),
            ),
        );
    }

    let copied = message.content.clone();
    let usage_id = message.id.clone();
    column = column.child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(7.))
                .min_h(px(22.))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(FAINT))
                        .child(short_time(&message.created_at)),
                )
                .when(message.usage.is_some(), |el| {
                    let usage = message.usage.clone().unwrap_or_default();
                    let label = usage_chip_label(&usage, &message.model, &message.created_at);
                    el.child(
                        div()
                            .id(SharedString::from(format!("usage-{}", message.id)))
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .h(px(22.))
                            .px(px(7.))
                            .rounded(px(6.))
                            .bg(rgb(SURFACE_SOFT))
                            .text_size(px(10.))
                            .line_height(px(16.))
                            .text_color(rgb(INK_SOFT))
                            .cursor_pointer()
                            .hover(|style| {
                                style.bg(rgb(SURFACE_SOFT2)).text_color(rgb(INK))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_usage(&usage_id, cx)
                            }))
                            .child(label)
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(FAINT))
                                    .child("›"),
                            ),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("copy-{}", message.id)))
                        .px(px(5.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .text_size(px(10.5))
                        .text_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(SURFACE_SOFT)).text_color(rgb(INK)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.copy_reply(copied.clone(), cx)
                        }))
                        .child("复制"),
                ),
        );

    div()
        .flex()
        .flex_col()
        .w_full()
        .child(column)
}

fn render_thinking() -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(9.))
        .h(px(28.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(3.))
                .child(dot(0xB8B8BE, 4.))
                .child(dot(0xD0D0D5, 4.))
                .child(dot(0xE2E2E5, 4.)),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(rgb(MUTED))
                .child("正在思考…"),
        )
}

// ---------------------------------------------------------------------------
// Lightweight Markdown (headings, bold, bullets), selectable per line
// ---------------------------------------------------------------------------

fn clean_inline(text: &str) -> String {
    text.replace("**", "").replace('`', "")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplyLineKind {
    Blank,
    H1,
    H2,
    H3,
    Bullet,
    Numbered,
    Paragraph,
}

struct ReplyLine {
    kind: ReplyLineKind,
    text: String,
}

fn parse_reply_lines(content: &str) -> Vec<ReplyLine> {
    let mut lines = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            lines.push(ReplyLine {
                kind: ReplyLineKind::Blank,
                text: String::new(),
            });
            continue;
        }
        let (kind, text) = if let Some(rest) = trimmed.strip_prefix("### ") {
            (ReplyLineKind::H3, clean_inline(rest))
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            (ReplyLineKind::H2, clean_inline(rest))
        } else if let Some(rest) = trimmed.strip_prefix("# ") {
            (ReplyLineKind::H1, clean_inline(rest))
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            (ReplyLineKind::Bullet, clean_inline(rest))
        } else {
            let is_numbered = trimmed
                .split_once(". ")
                .map(|(prefix, _)| !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(false);
            (
                if is_numbered {
                    ReplyLineKind::Numbered
                } else {
                    ReplyLineKind::Paragraph
                },
                clean_inline(trimmed),
            )
        };
        lines.push(ReplyLine { kind, text });
    }
    lines
}

fn render_reply_line(kind: ReplyLineKind, text: SelectableReplyText) -> AnyElement {
    match kind {
        ReplyLineKind::Blank => div().h(px(4.)).into_any_element(),
        ReplyLineKind::H3 => div()
            .mt(px(4.))
            .text_size(px(12.5))
            .line_height(px(19.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(INK))
            .child(text)
            .into_any_element(),
        ReplyLineKind::H2 => div()
            .mt(px(8.))
            .text_size(px(14.))
            .line_height(px(22.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(INK))
            .child(text)
            .into_any_element(),
        ReplyLineKind::H1 => div()
            .mt(px(6.))
            .text_size(px(17.))
            .line_height(px(25.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(INK))
            .child(text)
            .into_any_element(),
        ReplyLineKind::Bullet => div()
            .flex()
            .items_start()
            .gap(px(8.))
            .w_full()
            .child(
                div()
                    .mt(px(9.))
                    .size(px(3.))
                    .rounded_full()
                    .bg(rgb(FAINT))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(13.5))
                    .line_height(px(23.))
                    .text_color(rgb(INK_SOFT))
                    .child(text),
            )
            .into_any_element(),
        ReplyLineKind::Numbered => div()
            .pl(px(2.))
            .text_size(px(13.5))
            .line_height(px(23.))
            .text_color(rgb(INK_SOFT))
            .child(text)
            .into_any_element(),
        ReplyLineKind::Paragraph => div()
            .w_full()
            .text_size(px(13.5))
            .line_height(px(23.))
            .text_color(rgb(INK_SOFT))
            .child(text)
            .into_any_element(),
    }
}

fn render_markdown_selectable(
    this: &MainView,
    message: &quote_agent::service::ChatMessage,
    cx: &mut Context<MainView>,
) -> AnyElement {
    let lines = parse_reply_lines(&message.content);
    let full_text = lines
        .iter()
        .filter(|line| line.kind != ReplyLineKind::Blank)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let active_selection = this
        .inline_quote
        .as_ref()
        .filter(|state| state.message_id == message.id)
        .and_then(|state| state.selection.clone())
        .filter(|range| !range.is_empty());
    // Share the selection's block registry across frames (see
    // render_user_message) so auto-scroll frames refresh the layout handles.
    let blocks: Rc<RefCell<Vec<ReplyBlockHit>>> = this
        .inline_quote
        .as_ref()
        .filter(|state| state.message_id == message.id)
        .map(|state| state.blocks.clone())
        .unwrap_or_else(|| Rc::new(RefCell::new(Vec::new())));
    blocks.borrow_mut().clear();
    let mut elements: Vec<AnyElement> = Vec::new();
    let mut offset = 0usize;
    let mut first_block = true;

    for line in lines {
        if line.kind == ReplyLineKind::Blank {
            elements.push(div().h(px(4.)).into_any_element());
            continue;
        }
        if !first_block {
            offset += 1;
        }
        first_block = false;
        let start = offset;
        let end = start + line.text.len();
        offset = end;
        let layout = Rc::new(RefCell::new(None));
        blocks.borrow_mut().push(ReplyBlockHit {
            start,
            end,
            layout: layout.clone(),
        });
        let local_selection = active_selection.as_ref().and_then(|range| {
            let from = range.start.max(start);
            let to = range.end.min(end);
            (from < to).then_some((from - start)..(to - start))
        });
        elements.push(render_reply_line(
            line.kind,
            SelectableReplyText {
                text: StyledText::new(line.text),
                selection: local_selection,
                layout,
            },
        ));
    }

    let message_id = message.id.clone();
    let full_text_for_down = full_text.clone();
    let blocks_for_down = blocks.clone();
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.))
        .cursor(CursorStyle::IBeam)
        .track_focus(&this.selection_focus)
        .on_action(cx.listener(MainView::copy_selected_text))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                window.focus(&this.selection_focus, cx);
                this.reply_select_start(
                    &message_id,
                    &full_text_for_down,
                    blocks_for_down.clone(),
                    event.position,
                    cx,
                )
            }),
        )
        .on_mouse_move(
            cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                this.reply_select_update(event.position, cx)
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                this.reply_select_end(event.position, window, cx)
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                this.reply_select_end(event.position, window, cx)
            }),
        )
        .children(elements)
        .into_any_element()
}


// ---------------------------------------------------------------------------
// Selectable reply text for the quote picker
// ---------------------------------------------------------------------------

/// A read-only StyledText element that paints the active mouse selection
/// behind its glyphs. The exposed `TextLayout` handle lets the picker map mouse
/// positions back to UTF-8 byte offsets for drag selection.
struct SelectableReplyText {
    text: StyledText,
    selection: Option<Range<usize>>,
    layout: Rc<RefCell<Option<TextLayout>>>,
}

impl Element for SelectableReplyText {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Self::PrepaintState {
        self.text
            .prepaint(id, inspector_id, bounds, request_layout, window, cx);
        *self.layout.borrow_mut() = Some(self.text.layout().clone());
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if let Some(selection) = self.selection.as_ref().filter(|range| !range.is_empty()) {
            for rect in selection_rects(self.text.layout(), selection) {
                window.paint_quad(fill(rect, rgba(0x3B6FE04D)));
            }
        }
        self.text
            .paint(id, inspector_id, bounds, request_layout, prepaint, window, cx);
    }
}

/// Convert a byte selection in a wrapped `TextLayout` into highlight quads.
fn selection_rects(layout: &TextLayout, selection: &Range<usize>) -> Vec<Bounds<Pixels>> {
    if selection.is_empty() {
        return Vec::new();
    }
    let bounds = layout.bounds();
    let line_height = layout.line_height();
    let mut rects = Vec::new();
    let mut line_top = bounds.top();
    let mut line_start = 0usize;

    for line in layout.line_layouts() {
        let line_len = line.len();
        let row_count = line.wrap_boundaries().len() + 1;
        let line_bottom = line_top + line_height * row_count as f32;
        if selection.start < line_start + line_len + 1 && selection.end > line_start {
            let mut edges: Vec<(usize, Pixels)> = Vec::with_capacity(row_count + 1);
            edges.push((0, px(0.)));
            for boundary in line.wrap_boundaries() {
                if let Some(glyph) = line
                    .runs()
                    .get(boundary.run_ix)
                    .and_then(|run| run.glyphs.get(boundary.glyph_ix))
                {
                    edges.push((glyph.index, glyph.position.x));
                }
            }
            // `LineLayout::width()` is the clipped wrapped width (only the first
            // visual row). Glyphs are laid out on one continuous unwrapped x
            // axis, so the final row ends at the unwrapped width.
            edges.push((line_len, line.unwrapped_layout.width));

            for (row, pair) in edges.windows(2).enumerate() {
                let (row_start, row_x) = pair[0];
                let (row_end, row_end_x) = pair[1];
                let start = selection.start.max(line_start + row_start);
                let end = selection.end.min(line_start + row_end);
                if start >= end {
                    continue;
                }
                let local_start = start - line_start;
                let local_end = end - line_start;
                let row_width = (row_end_x - row_x).max(px(0.));
                let x0 = (line.unwrapped_layout.x_for_index(local_start) - row_x)
                    .max(px(0.))
                    .min(row_width);
                let x1 = (line.unwrapped_layout.x_for_index(local_end) - row_x)
                    .max(px(0.))
                    .min(row_width);
                if x1 <= x0 {
                    continue;
                }
                let top = line_top + line_height * row as f32 + px(2.);
                let height = (line_height - px(4.)).max(px(1.));
                rects.push(Bounds::new(
                    point(bounds.left() + x0, top),
                    size(x1 - x0, height),
                ));
            }
        }
        line_top = line_bottom;
        line_start += line_len + 1;
    }
    rects
}

// ---------------------------------------------------------------------------
// Right: quote inspector (price book + quote sheet)
// ---------------------------------------------------------------------------

fn tab_button(
    label: &'static str,
    target: RightTab,
    active: bool,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("tab-{label}")))
        .flex()
        .items_center()
        .justify_center()
        .h(px(28.))
        .px(px(12.))
        .rounded(px(7.))
        .bg(if active {
            rgb(SURFACE)
        } else {
            rgba(0x00000000)
        })
        .border_1()
        .border_color(if active {
            rgb(BORDER)
        } else {
            rgba(0x00000000)
        })
        .when(active, |el| el.shadow(shadow_tab()))
        .text_size(px(11.5))
        .font_weight(if active {
            gpui::FontWeight::SEMIBOLD
        } else {
            gpui::FontWeight::MEDIUM
        })
        .text_color(rgb(if active { INK } else { MUTED }))
        .cursor_pointer()
        .when(!active, |el| {
            el.hover(|style| style.bg(rgb(0xECECE8)).text_color(rgb(INK)))
        })
        .on_click(cx.listener(move |this, _, _, cx| this.switch_tab(target, cx)))
        .child(label)
}

fn render_right(
    this: &mut MainView,
    window: &mut Window,
    cx: &mut Context<MainView>,
    right_width: f32,
) -> Div {
    let saved = this
        .saved_at
        .as_deref()
        .map(|time| format!("已保存 {}", time.chars().take(5).collect::<String>()))
        .unwrap_or_else(|| "已同步".to_string());

    let body: AnyElement = match this.right_tab {
        RightTab::Catalog => render_catalog(this, window, cx, right_width).into_any_element(),
        RightTab::Quote => render_quote_tab(this, window, cx, right_width).into_any_element(),
    };

    let notice_bar = this.notice.clone().map(|notice| {
        let (background, border, foreground, marker) = match notice.kind {
            NoticeKind::Success => (SURFACE_SOFT, HAIRLINE, INK_SOFT, SUCCESS),
            NoticeKind::Error => (DANGER_SOFT, DANGER_BORDER, DANGER, DANGER),
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .mx(px(20.))
            .mb(px(8.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(8.))
            .bg(rgb(background))
            .border_1()
            .border_color(rgb(border))
            .child(dot(marker, 5.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(11.))
                    .line_height(px(17.))
                    .text_color(rgb(foreground))
                    .child(notice.text),
            )
            .child(
                div()
                    .id("dismiss-notice")
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(20.))
                    .rounded(px(5.))
                    .text_size(px(13.))
                    .text_color(rgb(foreground))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(0x0000000A)))
                    .on_click(cx.listener(|this, _, _, cx| this.dismiss_notice(cx)))
                    .child("×"),
            )
    });

    let footer_hint = catalog_footer_hint(this, cx);

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        // header: title + tabs + saved state
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .h(px(54.))
                .flex_shrink_0()
                .pl(px(20.))
                .pr(px(20.))
                .border_b_1()
                .border_color(rgb(HAIRLINE))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .min_w(px(0.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(14.))
                                .line_height(px(20.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(INK))
                                .child("报价"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(2.))
                                .p(px(3.))
                                .rounded(px(10.))
                                .bg(rgb(SURFACE_SOFT2))
                                .border_1()
                                .border_color(rgb(HAIRLINE))
                                .child(tab_button(
                                    "价目表",
                                    RightTab::Catalog,
                                    this.right_tab == RightTab::Catalog,
                                    cx,
                                ))
                                .child(tab_button(
                                    "报价单",
                                    RightTab::Quote,
                                    this.right_tab == RightTab::Quote,
                                    cx,
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .flex_shrink_0()
                        .child(dot(
                            if this.saved_at.is_some() { SUCCESS } else { FAINT },
                            5.,
                        ))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(MUTED))
                                .child(saved),
                        ),
                ),
        )
        .child(body)
        .children(notice_bar)
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .h(px(36.))
                .px(px(20.))
                .border_t_1()
                .border_color(rgb(HAIRLINE))
                .text_size(px(10.5))
                .line_height(px(16.))
                .text_color(rgb(FAINT))
                .child(footer_hint),
        )
}

fn catalog_footer_hint(this: &MainView, cx: &mut Context<MainView>) -> String {
    match this.right_tab {
        RightTab::Quote => {
            let has_lines = this
                .work_list
                .lines()
                .map(str::trim)
                .any(|line| !line.is_empty() && !line.starts_with('#'));
            if has_lines {
                "修改清单或改价后，报价单会自动重新核价".to_string()
            } else {
                "在对话中粘贴清单，或点「填写清单」开始核价".to_string()
            }
        }
        RightTab::Catalog => {
            let search = this.search_input.read(cx).text(cx).trim().to_string();
            if !search.is_empty() {
                let tokens: Vec<String> = search
                    .split_whitespace()
                    .map(|part| part.to_lowercase())
                    .collect();
                let count = this
                    .book
                    .models
                    .iter()
                    .flat_map(|model| model.items.iter().map(move |item| (model, item)))
                    .filter(|(model, item)| {
                        let haystack = format!(
                            "{} {} {} {} {} {}",
                            model.name,
                            model.category,
                            item.id,
                            item.repair_item,
                            item.color,
                            item.remark
                        )
                        .to_lowercase();
                        tokens.iter().all(|token| haystack.contains(token))
                    })
                    .count();
                format!("找到 {count} 条报价 · 点价格改价，点名称编辑/改名/删除")
            } else if this.selected_model.is_some() {
                "点价格改价 · 点名称编辑/改名/删除 · 右上角可重命名/删除型号".to_string()
            } else {
                "选择型号查看报价".to_string()
            }
        }
    }
}

fn price_range(items: &[quote_agent::quote::Item]) -> String {
    let Some(first) = items.first() else {
        return "暂无报价".to_string();
    };
    let mut min = first.price;
    let mut max = first.price;
    for item in items.iter().skip(1) {
        min = min.min(item.price);
        max = max.max(item.price);
    }
    if (max - min).abs() < 0.005 {
        format!("¥{}", price_text(min))
    } else {
        format!("¥{}–{}", price_text(min), price_text(max))
    }
}

fn row_matches(row: &BookRow, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let haystack = format!(
        "{} {} {} {} {} {}",
        row.model_name, row.category, row.item_id, row.repair_item, row.color, row.remark
    )
    .to_lowercase();
    tokens.iter().all(|token| haystack.contains(token))
}

fn render_item_row(
    row: BookRow,
    show_model: bool,
    this: &MainView,
    cx: &mut Context<MainView>,
) -> AnyElement {
    let is_editing = this.editing_item.as_deref() == Some(row.item_id.as_str());
    let is_flash = this.flash_item.as_deref() == Some(row.item_id.as_str());
    let title = if show_model {
        format!("{} · {}", row.model_name, row.repair_item)
    } else {
        row.repair_item.clone()
    };

    if is_editing {
        let price_input = this.price_input.clone();
        return div()
            .id(SharedString::from(format!("row-{}", row.item_id)))
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(56.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(11.))
            .bg(rgb(SURFACE))
            .border_1()
            .border_color(rgb(0xCCD8F0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .w(px(78.))
                    .h(px(30.))
                    .px(px(7.))
                    .rounded(px(7.))
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BLUE_FOCUS))
                    .font_family("Consolas")
                    .text_size(px(12.5))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(FAINT))
                            .child("¥"),
                    )
                    .child(div().flex_1().min_w(px(0.)).child(price_input)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("inline-save-{}", row.item_id)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(30.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .bg(rgb(PRIMARY))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(SURFACE))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(PRIMARY_HOVER)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_inline_price(window, cx);
                    }))
                    .child("保存"),
            )
            .child(
                div()
                    .id(SharedString::from(format!("inline-cancel-{}", row.item_id)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(px(7.))
                    .text_size(px(15.))
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(SURFACE_SOFT2)).text_color(rgb(INK)))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_inline_price(cx)))
                    .child("×"),
            )
            .into_any_element();
    }

    let edit_id = row.item_id.clone();
    let price_id = row.item_id.clone();
    let mut left = div()
        .id(SharedString::from(format!("edit-{}", row.item_id)))
        .flex()
        .flex_col()
        .gap(px(2.))
        .flex_1()
        .min_w(px(0.))
        .py(px(3.))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_edit_modal(&edit_id, window, cx);
        }))
        .child(
            div()
                .truncate()
                .text_size(px(13.))
                .line_height(px(19.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(INK))
                .child(title),
        );

    if !row.color.is_empty() || !row.remark.is_empty() {
        let mut meta = div().flex().items_center().gap(px(5.)).w_full().min_w(px(0.));
        if !row.color.is_empty() {
            meta = meta.child(dot(color_swatch(&row.color), 5.)).child(
                div()
                    .flex_shrink_0()
                    .text_size(px(10.5))
                    .text_color(rgb(MUTED))
                    .child(row.color.clone()),
            );
        }
        if !row.remark.is_empty() {
            if !row.color.is_empty() {
                meta = meta.child(div().text_size(px(10.)).text_color(rgb(FAINT)).child("·"));
            }
            meta = meta.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(rgb(MUTED))
                    .child(row.remark.clone()),
            );
        }
        left = left.child(meta);
    }

    div()
        .id(SharedString::from(format!("row-{}", row.item_id)))
        .flex()
        .items_center()
        .gap(px(8.))
        .min_h(px(56.))
        .px(px(12.))
        .py(px(6.))
        .rounded(px(11.))
        .bg(if is_flash {
            rgb(BLUE_PALE)
        } else {
            rgb(SURFACE_SOFT)
        })
        .border_1()
        .border_color(if is_flash {
            rgb(0xCBD9F4)
        } else {
            rgb(HAIRLINE)
        })
        .hover(|style| style.bg(rgb(SURFACE)).border_color(rgb(BORDER_STRONG)))
        .child(left)
        .child(
            div()
                .id(SharedString::from(format!("price-{}", row.item_id)))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .h(px(28.))
                .px(px(8.))
                .rounded(px(7.))
                .bg(if is_flash {
                    rgb(SURFACE)
                } else {
                    rgba(0x00000000)
                })
                .border_1()
                .border_color(if is_flash {
                    rgb(BORDER)
                } else {
                    rgba(0x00000000)
                })
                .font_family("Consolas")
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(INK))
                .cursor_pointer()
                .hover(|style| {
                    style
                        .bg(rgb(SURFACE))
                        .border_color(rgb(BORDER_STRONG))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_inline_price(&price_id, window, cx);
                }))
                .child(format!("¥{}", price_text(row.price))),
        )
        .into_any_element()
}

fn render_catalog(
    this: &mut MainView,
    window: &mut Window,
    cx: &mut Context<MainView>,
    right_width: f32,
) -> Div {
    let search = this.search_input.read(cx).text(cx).trim().to_string();
    let search_focused = this.search_input.read(cx).is_focused(window);

    let search_box = div()
        .flex()
        .items_center()
        .flex_1()
        .min_w(px(0.))
        .max_w(px(460.))
        .h(px(38.))
        .px(px(12.))
        .rounded(px(10.))
        .bg(rgb(if search_focused { SURFACE } else { SURFACE_SOFT }))
        .border_1()
        .border_color(rgb(if search_focused { BLUE_FOCUS } else { HAIRLINE }))
        .text_size(px(12.5))
        .line_height(px(19.))
        .text_color(rgb(INK))
        .child(this.search_input.clone())
        .when(!search.is_empty(), |el| {
            el.child(
                div()
                    .id("clear-search")
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(20.))
                    .rounded(px(5.))
                    .text_size(px(13.))
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(SURFACE_SOFT2)).text_color(rgb(INK)))
                    .on_click(cx.listener(|this, _, window, cx| this.clear_filters(window, cx)))
                    .child("×"),
            )
        });

    let add_button = div()
        .id("open-add")
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .h(px(38.))
        .px(px(14.))
        .rounded(px(10.))
        .bg(rgb(PRIMARY))
        .text_color(rgb(SURFACE))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(|style| style.bg(rgb(PRIMARY_HOVER)))
        .on_click(cx.listener(|this, _, window, cx| this.open_add_modal(window, cx)))
        .child(
            div()
                .text_size(px(15.))
                .line_height(px(16.))
                .child("+"),
        )
        .child("新增");

    // The content below the toolbar is one of: search results, one model, or
    // the compact model index. All three share the same row renderer.
    let content: AnyElement = if !search.is_empty() {
        render_search_results(this, &search, cx, right_width).into_any_element()
    } else if let Some(model_id) = this.selected_model.clone() {
        if let Some(model) = this.book.models.iter().find(|model| model.id == model_id).cloned() {
            render_model_detail(this, &model, cx, right_width).into_any_element()
        } else {
            render_model_index(this, cx, right_width).into_any_element()
        }
    } else {
        render_model_index(this, cx, right_width).into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .flex_shrink_0()
                .px(px(20.))
                .pt(px(12.))
                .pb(px(10.))
                .child(search_box)
                .child(add_button),
        )
        .child(content)
}

fn section_heading(title: &'static str, trailing: String) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .w_full()
        .px(px(2.))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(18.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(INK))
                .child(title),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(16.))
                .text_color(rgb(MUTED))
                .child(trailing),
        )
}

fn render_model_index(
    this: &MainView,
    cx: &mut Context<MainView>,
    right_width: f32,
) -> AnyElement {
    // The model directory uses two columns whenever the pane has room and
    // folds back to one column at the minimum window size.
    let model_cols: u16 = if right_width >= 620.0 { 2 } else { 1 };

    // Keep the book's category order, with any unlisted category at the end.
    let mut categories: Vec<String> = this.book.categories.clone();
    for model in &this.book.models {
        if !categories.contains(&model.category) {
            categories.push(model.category.clone());
        }
    }
    let mut category_panels: Vec<AnyElement> = Vec::new();

    for category in categories {
        let models: Vec<_> = this
            .book
            .models
            .iter()
            .filter(|model| model.category == category)
            .collect();
        if models.is_empty() {
            continue;
        }
        let model_count = models.len();
        let category_items: usize = models.iter().map(|model| model.items.len()).sum();
        let mut children: Vec<AnyElement> = Vec::new();
        for model in models {
            let model_id = model.id.clone();
            let count = model.items.len();
            let range = price_range(&model.items);
            children.push(
                div()
                    .id(SharedString::from(format!("model-{}", model.id)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .h(px(40.))
                    .px(px(8.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgba(0x00000000))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(SURFACE)).border_color(rgb(BORDER)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_model(&model_id, window, cx);
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(INK))
                            .child(model.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(16.))
                                    .text_color(rgb(MUTED))
                                    .child(format!("{count} 项 · {range}")),
                            )
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .line_height(px(16.))
                                    .text_color(rgb(FAINT))
                                    .child("›"),
                            ),
                    )
                    .into_any_element(),
            );
        }
        category_panels.push(
            div()
                .flex()
                .flex_col()
                .w_full()
                .p(px(8.))
                .rounded(px(13.))
                .bg(rgb(SURFACE_SOFT))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(8.))
                        .pt(px(6.))
                        .pb(px(7.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .child(dot(0xB9B9B2, 5.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(rgb(INK_SOFT))
                                        .child(category),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(rgb(MUTED))
                                .child(format!(
                                    "{} 个型号 · {} 条",
                                    model_count, category_items
                                )),
                        ),
                )
                .child(
                    div()
                        .grid()
                        .grid_cols(model_cols)
                        .gap(px(6.))
                        .w_full()
                        .children(children),
                )
                .into_any_element(),
        );
    }

    div()
        .id("catalog-scroll")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(&this.catalog_scroll)
        .px(px(20.))
        .pt(px(8.))
        .pb(px(22.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(9.))
                .w_full()
                .child(section_heading(
                    "全部型号",
                    format!(
                        "{} 个型号 · {} 条报价",
                        this.book.models.len(),
                        this.book.total_items()
                    ),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .w_full()
                        .children(category_panels),
                ),
        )
        .into_any_element()
}

fn render_search_results(
    this: &mut MainView,
    search: &str,
    cx: &mut Context<MainView>,
    right_width: f32,
) -> AnyElement {
    let tokens: Vec<String> = search
        .split_whitespace()
        .map(|part| part.to_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    let mut groups: Vec<(String, String, Vec<BookRow>)> = Vec::new();
    let mut total = 0usize;
    for model in &this.book.models {
        let rows: Vec<BookRow> = model
            .items
            .iter()
            .filter_map(|item| {
                let row = BookRow {
                    model_id: model.id.clone(),
                    model_name: model.name.clone(),
                    category: model.category.clone(),
                    item_id: item.id.clone(),
                    repair_item: item.repair_item.clone(),
                    color: item.color.clone(),
                    price: item.price,
                    remark: item.remark.clone(),
                };
                row_matches(&row, &tokens).then_some(row)
            })
            .collect();
        if !rows.is_empty() {
            total += rows.len();
            groups.push((model.name.clone(), model.category.clone(), rows));
        }
    }

    if groups.is_empty() {
        return div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .px(px(24.))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .child("没有找到相关报价"),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(18.))
                    .text_color(rgb(MUTED))
                    .child("换个型号、项目或颜色试试。"),
            )
            .child(
                div()
                    .id("clear-filters")
                    .mt(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(30.))
                    .px(px(11.))
                    .rounded(px(7.))
                    .bg(rgb(SURFACE_SOFT))
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(INK))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(SURFACE_SOFT2)))
                    .on_click(cx.listener(|this, _, window, cx| this.clear_filters(window, cx)))
                    .child("清空搜索"),
            )
            .into_any_element();
    }

    let two_columns = right_width >= 620.0 && groups.len() > 1;
    let mut group_cards: Vec<(usize, AnyElement)> = Vec::new();
    for (model_name, category, rows) in groups {
        let row_count = rows.len();
        let mut row_elements: Vec<AnyElement> = Vec::new();
        for row in rows {
            row_elements.push(render_item_row(row, false, this, cx));
        }
        let card = div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w(px(0.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .line_height(px(18.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(INK))
                                    .child(model_name),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .line_height(px(16.))
                                    .text_color(rgb(MUTED))
                                    .child(category),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .line_height(px(16.))
                            .text_color(rgb(FAINT))
                            .child(format!("{row_count} 条")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .children(row_elements),
            )
            .into_any_element();
        group_cards.push((row_count + 1, card));
    }

    let results_body: AnyElement = if two_columns {
        let mut left: Vec<AnyElement> = Vec::new();
        let mut right: Vec<AnyElement> = Vec::new();
        let mut left_weight = 0usize;
        let mut right_weight = 0usize;
        for (weight, card) in group_cards {
            if left_weight <= right_weight {
                left.push(card);
                left_weight += weight;
            } else {
                right.push(card);
                right_weight += weight;
            }
        }
        div()
            .flex()
            .items_start()
            .gap(px(16.))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .flex_1()
                    .min_w(px(0.))
                    .children(left),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .flex_1()
                    .min_w(px(0.))
                    .children(right),
            )
            .into_any_element()
    } else {
        let mut cards: Vec<AnyElement> = Vec::new();
        for (_, card) in group_cards {
            cards.push(card);
        }
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .w_full()
            .children(cards)
            .into_any_element()
    };

    div()
        .id("catalog-scroll")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(&this.catalog_scroll)
        .px(px(20.))
        .pt(px(6.))
        .pb(px(22.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(7.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .line_height(px(18.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(INK))
                                        .child("搜索结果"),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .line_height(px(16.))
                                        .text_color(rgb(MUTED))
                                        .child(format!("“{search}” · 共 {total} 条")),
                                ),
                        )
                        .child(
                            div()
                                .id("clear-search-results")
                                .flex()
                                .items_center()
                                .justify_center()
                                .h(px(26.))
                                .px(px(8.))
                                .rounded(px(7.))
                                .text_size(px(11.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(MUTED))
                                .cursor_pointer()
                                .hover(|style| {
                                    style.bg(rgb(SURFACE_SOFT2)).text_color(rgb(INK))
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_filters(window, cx)
                                }))
                                .child("清空"),
                        ),
                )
                .child(results_body),
        )
        .into_any_element()
}

fn render_model_detail(
    this: &mut MainView,
    model: &quote_agent::quote::Model,
    cx: &mut Context<MainView>,
    right_width: f32,
) -> AnyElement {
    let model_name = model.name.clone();
    let category = model.category.clone();
    let item_count = model.items.len();
    let rename_id = model.id.clone();
    let delete_id = model.id.clone();
    let range = price_range(&model.items);
    let rows: Vec<BookRow> = model
        .items
        .iter()
        .map(|item| BookRow {
            model_id: model.id.clone(),
            model_name: model.name.clone(),
            category: model.category.clone(),
            item_id: item.id.clone(),
            repair_item: item.repair_item.clone(),
            color: item.color.clone(),
            price: item.price,
            remark: item.remark.clone(),
        })
        .collect();
    let cols: u16 = if right_width >= 620.0 && rows.len() > 1 {
        2
    } else {
        1
    };

    let mut row_elements: Vec<AnyElement> = Vec::new();
    for row in rows {
        row_elements.push(render_item_row(row, false, this, cx));
    }

    div()
        .id("catalog-scroll")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(&this.catalog_scroll)
        .px(px(20.))
        .pt(px(6.))
        .pb(px(22.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .id("back-models")
                                .flex()
                                .items_center()
                                .gap(px(3.))
                                .h(px(28.))
                                .px(px(6.))
                                .rounded(px(7.))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(rgb(MUTED))
                                .hover(|style| {
                                    style.bg(rgb(SURFACE_SOFT)).text_color(rgb(INK))
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.back_to_models(window, cx)
                                }))
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .line_height(px(16.))
                                        .child("‹"),
                                )
                                .child("全部型号"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .justify_between()
                                .gap(px(10.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .min_w(px(0.))
                                        .px(px(2.))
                                        .pt(px(3.))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(23.))
                                                .line_height(px(30.))
                                                .font_family("Segoe UI")
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(rgb(INK))
                                                .child(model_name),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(7.))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .line_height(px(18.))
                                                        .text_color(rgb(MUTED))
                                                        .child(category),
                                                )
                                                .child(dot(0xC9C9C2, 3.))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .line_height(px(18.))
                                                        .text_color(rgb(MUTED))
                                                        .child(format!("{item_count} 项")),
                                                )
                                                .child(dot(0xC9C9C2, 3.))
                                                .child(
                                                    div()
                                                        .font_family("Consolas")
                                                        .text_size(px(11.5))
                                                        .line_height(px(18.))
                                                        .text_color(rgb(MUTED))
                                                        .child(range),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .id("model-rename")
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .h(px(28.))
                                                .px(px(9.))
                                                .rounded(px(7.))
                                                .border_1()
                                                .border_color(rgb(BORDER_STRONG))
                                                .text_size(px(11.5))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(rgb(INK_SOFT))
                                                .cursor_pointer()
                                                .hover(|style| {
                                                    style
                                                        .bg(rgb(SURFACE_SOFT))
                                                        .border_color(rgb(BORDER))
                                                })
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.open_rename_model_modal(
                                                        &rename_id, window, cx,
                                                    )
                                                }))
                                                .child("重命名"),
                                        )
                                        .child(
                                            div()
                                                .id("model-delete")
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .h(px(28.))
                                                .px(px(9.))
                                                .rounded(px(7.))
                                                .text_size(px(11.5))
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(rgb(DANGER))
                                                .cursor_pointer()
                                                .hover(|style| style.bg(rgb(DANGER_SOFT)))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.open_delete_model_modal(&delete_id, cx)
                                                }))
                                                .child("删除型号"),
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .grid()
                        .grid_cols(cols)
                        .gap(px(8.))
                        .w_full()
                        .children(row_elements),
                ),
        )
        .into_any_element()
}

fn quote_worklist_header(total_lines: usize, cx: &mut Context<MainView>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(INK))
                        .child("当前清单"),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(16.))
                        .text_color(rgb(MUTED))
                        .child(format!("{total_lines} 行")),
                ),
        )
        .child(
            div()
                .id("edit-worklist")
                .h(px(28.))
                .px(px(9.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .bg(rgb(SURFACE))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(INK_SOFT))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(SURFACE_SOFT2)).text_color(rgb(INK)))
                .on_click(cx.listener(|this, _, window, cx| this.open_worklist(window, cx)))
                .child("编辑"),
        )
}

fn quote_worklist_preview(preview_lines: &[String], total_lines: usize) -> Div {
    let mut list_preview = div().flex().flex_col().gap(px(3.)).w_full();
    for line in preview_lines {
        list_preview = list_preview.child(
            div()
                .truncate()
                .text_size(px(11.5))
                .line_height(px(18.))
                .text_color(rgb(INK_SOFT))
                .child(line.clone()),
        );
    }
    if total_lines > preview_lines.len() {
        list_preview = list_preview.child(
            div()
                .text_size(px(11.))
                .line_height(px(17.))
                .text_color(rgb(FAINT))
                .child(format!("还有 {} 行", total_lines - preview_lines.len())),
        );
    }
    if total_lines == 0 {
        list_preview = list_preview.child(
            div()
                .text_size(px(11.5))
                .line_height(px(18.))
                .text_color(rgb(MUTED))
                .child("清单为空，点「编辑」粘贴要报价的内容"),
        );
    }
    list_preview
}

fn quote_entries(result: &quote_agent::quote::QuoteResult) -> Vec<AnyElement> {
    let mut entries: Vec<AnyElement> = Vec::new();
    let confirmed_count = result.confirmed.len();
    let pending_count = result.pending.len();

    if confirmed_count == 0 && pending_count == 0 {
        entries.push(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .mt(px(4.))
                .py(px(26.))
                .rounded(px(12.))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .bg(rgb(SURFACE_SOFT))
                .text_size(px(11.5))
                .line_height(px(18.))
                .text_color(rgb(MUTED))
                .child("清单为空，暂时没有可核对的报价。")
                .child("把客户清单粘贴到对话里，或点上方「编辑」。")
                .into_any_element(),
        );
        return entries;
    }

    for line in &result.confirmed {
        let title = confirmed_title(line);
        let detail = confirmed_detail(line);

        entries.push(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .py(px(11.))
                .border_b_1()
                .border_color(rgb(HAIRLINE))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(19.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(INK))
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family("Consolas")
                                .text_size(px(13.5))
                                .line_height(px(19.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(INK))
                                .child(format!("¥{}", price_text(line.amount))),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(rgb(MUTED))
                        .child(detail),
                )
                .into_any_element(),
        );
    }

    for line in &result.pending {
        let mut pending_lines = div().flex().flex_col().gap(px(4.)).w_full();
        pending_lines = pending_lines.child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(11.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(WARN))
                .child("待确认")
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(gpui::FontWeight::NORMAL)
                        .text_color(rgb(MUTED))
                        .child(
                            line.serial
                                .as_ref()
                                .map(|serial| format!("序列号 {serial}"))
                                .unwrap_or_else(|| "无序列号".to_string()),
                        ),
                ),
        );
        pending_lines = pending_lines.child(
            div()
                .text_size(px(11.5))
                .line_height(px(18.))
                .text_color(rgb(INK_SOFT))
                .child(line.raw.clone()),
        );
        pending_lines = pending_lines.child(
            div()
                .text_size(px(11.))
                .line_height(px(17.))
                .text_color(rgb(WARN))
                .child(line.reason.clone()),
        );
        entries.push(
            pending_lines
                .px(px(11.))
                .py(px(10.))
                .mt(px(8.))
                .rounded(px(10.))
                .bg(rgb(WARN_SOFT))
                .border_1()
                .border_color(rgb(WARN_BORDER))
                .into_any_element(),
        );
    }

    entries
}

/// 报价单「核价结果」标题栏里的小按钮：把左侧核价结果直接复制成纯文本。
fn quote_copy_button(cx: &mut Context<MainView>) -> impl IntoElement {
    div()
        .id("copy-quote")
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .h(px(26.))
        .px(px(9.))
        .rounded(px(8.))
        .bg(rgb(SURFACE_SOFT))
        .border_1()
        .border_color(rgb(HAIRLINE))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(rgb(INK_SOFT))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(SURFACE_SOFT2)).text_color(rgb(INK)))
        .on_click(cx.listener(|this, _, _, cx| this.copy_quote(cx)))
        .child("复制")
}

fn render_quote_tab(
    this: &mut MainView,
    _window: &mut Window,
    cx: &mut Context<MainView>,
    right_width: f32,
) -> AnyElement {
    let result = this.quote_result.clone();
    let work_list = this.work_list.clone();
    let visible_lines: Vec<&str> = work_list
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let total_lines = visible_lines.len();
    let preview_lines: Vec<String> = visible_lines
        .iter()
        .take(3)
        .map(|line| {
            let mut clipped: String = line.chars().take(34).collect();
            if line.chars().count() > 34 {
                clipped.push('…');
            }
            clipped
        })
        .collect();
    let confirmed_count = result.confirmed.len();
    let pending_count = result.pending.len();
    let wide = right_width >= 640.0;
    let summary_width = if right_width >= 720.0 { 220.0 } else { 196.0 };

    // An empty quote sheet should read as an intentional empty state, not as
    // a ¥0 invoice with zeroed summary rows and an empty "核价结果" box.
    if total_lines == 0 {
        return div()
            .id("quote-scroll")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px(px(24.))
            .pb(px(20.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .w_full()
                    .max_w(px(350.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .justify_center()
                            .gap(px(4.))
                            .size(px(46.))
                            .px(px(12.))
                            .rounded(px(13.))
                            .bg(rgb(SURFACE_SOFT))
                            .border_1()
                            .border_color(rgb(HAIRLINE))
                            .child(div().h(px(3.)).w(px(22.)).rounded(px(2.)).bg(rgb(0xC4C4BD)))
                            .child(div().h(px(3.)).w(px(16.)).rounded(px(2.)).bg(rgb(0xD4D4CE)))
                            .child(div().h(px(3.)).w(px(11.)).rounded(px(2.)).bg(rgb(0xDFDFD9))),
                    )
                    .child(
                        div()
                            .text_size(px(15.))
                            .line_height(px(22.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(INK))
                            .child("还没有报价清单"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(19.))
                                    .text_color(rgb(MUTED))
                                    .child("把客户清单粘贴到对话里，或手动填写清单；"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(19.))
                                    .text_color(rgb(MUTED))
                                    .child("核价结果会显示在这里。"),
                            ),
                    )
                    .child(
                        div()
                            .id("empty-edit-worklist")
                            .mt(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .h(px(34.))
                            .px(px(14.))
                            .rounded(px(9.))
                            .bg(rgb(PRIMARY))
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(SURFACE))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(PRIMARY_HOVER)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_worklist(window, cx)
                            }))
                            .child("填写清单"),
                    )
                    .child(
                        div()
                            .mt(px(6.))
                            .w_full()
                            .px(px(12.))
                            .py(px(9.))
                            .rounded(px(10.))
                            .bg(rgb(SURFACE_SOFT))
                            .border_1()
                            .border_color(rgb(HAIRLINE))
                            .text_size(px(10.5))
                            .line_height(px(17.))
                            .text_color(rgb(MUTED))
                            .child("示例：gt6/46 黑色 0859 换外屏"),
                    ),
            )
            .into_any_element();
    }

    let mut scroller = div()
        .id("quote-scroll")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(px(20.))
        .pb(px(22.));

    if wide {
        let overview = div()
            .flex()
            .w_full()
            .rounded(px(14.))
            .bg(rgb(SURFACE_SOFT))
            .border_1()
            .border_color(rgb(HAIRLINE))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .flex_1()
                    .min_w(px(0.))
                    .p(px(15.))
                    .child(quote_worklist_header(total_lines, cx))
                    .child(quote_worklist_preview(&preview_lines, total_lines)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_end()
                    .justify_center()
                    .gap(px(2.))
                    .w(px(summary_width))
                    .flex_shrink_0()
                    .px(px(20.))
                    .py(px(15.))
                    .border_l_1()
                    .border_color(rgb(HAIRLINE))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .line_height(px(16.))
                            .text_color(rgb(MUTED))
                            .child("合计"),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(px(30.))
                            .line_height(px(37.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(INK))
                            .child(format!("¥{}", price_text(result.total))),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(MUTED))
                            .child(format!(
                                "已确认 {confirmed_count} 条 · 待确认 {pending_count} 条"
                            )),
                    ),
            );

        let entries_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .w_full()
                    .pb(px(5.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(INK))
                            .child("核价结果"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(16.))
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "已确认 {confirmed_count} 条 · 待确认 {pending_count} 条"
                                    )),
                            )
                            .when(confirmed_count > 0, |el| el.child(quote_copy_button(cx))),
                    ),
            )
            .children(quote_entries(&result));

        scroller = scroller.pt(px(14.)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .w_full()
                .child(overview)
                .child(entries_column),
        );
    } else {
        let mut content: Vec<AnyElement> = Vec::new();
        content.push(
            div()
                .flex()
                .flex_col()
                .gap(px(7.))
                .p(px(13.))
                .rounded(px(13.))
                .bg(rgb(SURFACE_SOFT))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .child(quote_worklist_header(total_lines, cx))
                .child(quote_worklist_preview(&preview_lines, total_lines))
                .into_any_element(),
        );
        content.push(
            div()
                .flex()
                .items_end()
                .justify_between()
                .gap(px(12.))
                .pt(px(2.))
                .pb(px(2.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(18.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(INK))
                                .child("核价结果"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(format!(
                                    "已确认 {confirmed_count} 条 · 待确认 {pending_count} 条"
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .flex_shrink_0()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap(px(0.))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(MUTED))
                                        .child("合计"),
                                )
                                .child(
                                    div()
                                        .font_family("Consolas")
                                        .text_size(px(25.))
                                        .line_height(px(30.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(INK))
                                        .child(format!("¥{}", price_text(result.total))),
                                ),
                        )
                        .when(confirmed_count > 0, |el| el.child(quote_copy_button(cx))),
                )
                .into_any_element(),
        );
        content.extend(quote_entries(&result));
        scroller = scroller.pt(px(12.)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .w_full()
                .children(content),
        );
    }

    scroller.into_any_element()
}

// ---------------------------------------------------------------------------
// Dialogs
// ---------------------------------------------------------------------------

fn modal_header(
    title: &'static str,
    subtitle: String,
    cx: &mut Context<MainView>,
) -> Div {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(12.))
        .w_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_size(px(17.))
                        .line_height(px(24.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(INK))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(18.))
                        .text_color(rgb(MUTED))
                        .child(subtitle),
                ),
        )
        .child(
            div()
                .id("modal-close")
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(px(28.))
                .rounded(px(7.))
                .text_size(px(16.))
                .text_color(rgb(MUTED))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(SURFACE_SOFT)).text_color(rgb(INK)))
                .on_click(cx.listener(|this, _, window, cx| this.close_modal(window, cx)))
                .child("×"),
        )
}

fn model_route_card(
    route: &ModelRoute,
    selected: bool,
    cx: &mut Context<MainView>,
) -> AnyElement {
    let model_id = route.id.clone();
    let context_text = match route.context_window {
        Some(tokens) => format!("{} 上下文", format_token_limit(tokens)),
        None => "上下文未提供".to_string(),
    };
    let context_known = route.context_window.is_some();
    let output_text = route
        .max_output_tokens
        .map(|tokens| format!("{} 输出", format_token_limit(tokens)));
    let modalities = modalities_label(route);
    let effort_text = if route.effort_levels.is_empty() {
        String::new()
    } else {
        format!(
            "思考 {}",
            route
                .effort_levels
                .iter()
                .map(|level| effort_label(level))
                .collect::<Vec<_>>()
                .join(" / ")
        )
    };

    div()
        .id(SharedString::from(format!("route-{}", route.id)))
        .flex()
        .items_center()
        .gap(px(10.))
        .w_full()
        .px(px(11.))
        .py(px(9.))
        .rounded(px(12.))
        .bg(rgb(if selected { BLUE_PALE } else { SURFACE_SOFT }))
        .border_1()
        .border_color(rgb(if selected { BLUE_FOCUS } else { HAIRLINE }))
        .cursor_pointer()
        .hover(|style| {
            if selected {
                style
            } else {
                style
                    .bg(rgb(SURFACE_SOFT2))
                    .border_color(rgb(BORDER_STRONG))
            }
        })
        .on_click(
            cx.listener(move |this, _, window, cx| this.select_model_route(&model_id, window, cx)),
        )
        .child(
            div()
                .flex_shrink_0()
                .size(px(16.))
                .rounded_full()
                .border_1()
                .border_color(rgb(if selected { INK } else { BORDER_STRONG }))
                .bg(rgb(if selected { INK } else { SURFACE }))
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |el| {
                    el.child(div().size(px(6.)).rounded_full().bg(rgb(SURFACE)))
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w(px(0.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(13.))
                                .line_height(px(19.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(INK))
                                .child(route.name.clone()),
                        )
                        .when(selected, |el| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .h(px(17.))
                                    .px(px(5.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(4.))
                                    .bg(rgb(INK))
                                    .text_size(px(9.))
                                    .line_height(px(14.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(SURFACE))
                                    .child("当前"),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.))
                        .min_w(px(0.))
                        .child(
                            div()
                                .font_family("Consolas")
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(rgb(MUTED))
                                .child(route.id.clone()),
                        )
                        .child(dot(0xC5C5BE, 3.))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(rgb(MUTED))
                                .child(modalities),
                        )
                        .when(!effort_text.is_empty(), |el| {
                            el.child(dot(0xC5C5BE, 3.)).child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(16.))
                                    .text_color(rgb(MUTED))
                                    .child(effort_text.clone()),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(16.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(rgb(if context_known { INK_SOFT } else { FAINT }))
                        .child(context_text),
                )
                .when(output_text.is_some(), |el| {
                    el.child(
                        div()
                            .text_size(px(10.))
                            .line_height(px(15.))
                            .text_color(rgb(MUTED))
                            .child(output_text.unwrap_or_default()),
                    )
                }),
        )
        .into_any_element()
}

fn usage_stat_row(label: &'static str, value: String) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .py(px(5.))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.5))
                .line_height(px(18.))
                .text_color(rgb(INK_SOFT))
                .child(label),
        )
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .text_size(px(11.5))
                .line_height(px(18.))
                .text_color(rgb(INK))
                .child(value),
        )
}

fn render_modal(
    this: &mut MainView,
    window: &mut Window,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let modal = this.modal.clone().unwrap_or(Modal::Settings);
    let (title, subtitle, width): (&'static str, String, f32) = match &modal {
        Modal::AddItem => (
            "新增报价",
            "已有型号直接加入；新建型号时填写所属系列。".to_string(),
            500.,
        ),
        Modal::EditItem(item_id) => {
            let model_name = this
                .book
                .row(item_id)
                .map(|row| format!("{} · {}", row.model_name, row.item_id))
                .unwrap_or_else(|| item_id.clone());
            ("编辑报价", format!("{model_name}，保存后立即写入价目表。"), 500.)
        }
        Modal::DeleteItem(item_id) => {
            let target = this
                .book
                .row(item_id)
                .map(|row| format!("{} · {}", row.model_name, row.item_id))
                .unwrap_or_else(|| item_id.clone());
            (
                "删除报价条目",
                format!("{target}，删除后立即写入价目表。"),
                480.,
            )
        }
        Modal::RenameModel(model_id) => {
            let (name, count) = this
                .book
                .models
                .iter()
                .find(|model| &model.id == model_id)
                .map(|model| (model.name.clone(), model.items.len()))
                .unwrap_or_else(|| (model_id.clone(), 0));
            (
                "重命名型号",
                format!("「{name}」· {count} 条报价，改名后立即写入价目表。"),
                460.,
            )
        }
        Modal::DeleteModel(model_id) => {
            let (name, category, count) = this
                .book
                .models
                .iter()
                .find(|model| &model.id == model_id)
                .map(|model| (model.name.clone(), model.category.clone(), model.items.len()))
                .unwrap_or_else(|| (model_id.clone(), String::new(), 0));
            let meta = if category.is_empty() {
                String::new()
            } else {
                format!(" · {category}")
            };
            (
                "删除整个型号",
                format!("「{name}」{meta} · {count} 条报价，删除后立即写入价目表。"),
                480.,
            )
        }
        Modal::WorkList => (
            "编辑当前清单",
            "每行一条；四位数字是序列号，不是金额。保存后立即重新核价。".to_string(),
            580.,
        ),
        Modal::ModelPicker => (
            "选择模型",
            "切换对话使用的型号与思考强度；配置只保存在本机 data/config.json。".to_string(),
            600.,
        ),
        Modal::Settings => (
            "设置",
            "配置 DeepSeek 连接；模型与思考强度在输入框底部选择器中调整。".to_string(),
            500.,
        ),
        Modal::Usage(_) => (
            "本轮用量",
            "统计本次回复的全部模型调用；费用按 DeepSeek 官方价目估算。".to_string(),
            480.,
        ),
    };

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .w(px(width))
        .max_w(px(680.))
        .px(px(22.))
        .py(px(20.))
        .rounded(px(16.))
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
        .shadow(shadow_modal())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(modal_header(title, subtitle, cx));

    match &modal {
        Modal::AddItem => {
            if let Some(error) = this.form_error.clone() {
                card = card.child(form_error_box(&error));
            }
            card = card
                .child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .w_full()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(field_group("型号", &this.add_model, window, cx)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(field_group("所属系列", &this.add_category, window, cx)),
                        ),
                )
                .child(field_group("维修项目", &this.add_item, window, cx))
                .child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .w_full()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(field_group("颜色 / 规格", &this.add_color, window, cx)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(field_group("价格（元）", &this.add_price, window, cx)),
                        ),
                )
                .child(field_group("备注", &this.add_remark, window, cx))
                .child(hint("所属系列只在新建型号时生效；旧价目会自动备份。"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .w_full()
                        .pt(px(2.))
                        .child(
                            ghost_button("取消").id("modal-cancel").on_click(
                                cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
                            ),
                        )
                        .child(
                            primary_button("保存并新增").id("modal-submit").on_click(cx.listener(
                                |this, _, window, cx| this.save_add_form(window, cx),
                            )),
                        ),
                );
        }
        Modal::EditItem(item_id) => {
            let delete_id = item_id.clone();
            if let Some(error) = this.form_error.clone() {
                card = card.child(form_error_box(&error));
            }
            card = card
                .child(field_group("维修项目", &this.edit_item, window, cx))
                .child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .w_full()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(field_group("颜色 / 规格", &this.edit_color, window, cx)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(field_group("价格（元）", &this.edit_price, window, cx)),
                        ),
                )
                .child(field_group("备注", &this.edit_remark, window, cx))
                .child(hint(
                    "改「维修项目」即重命名该条；同一型号下项目与颜色不能重复；过期项目可点「删除此条」，旧价目会自动备份。",
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .w_full()
                        .pt(px(2.))
                        .child(
                            div()
                                .id("modal-delete-item")
                                .flex()
                                .items_center()
                                .justify_center()
                                .h(px(36.))
                                .px(px(10.))
                                .rounded(px(8.))
                                .text_size(px(12.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(DANGER))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(DANGER_SOFT)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_delete_modal(&delete_id, cx)
                                }))
                                .child("删除此条"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    ghost_button("取消").id("modal-cancel").on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.close_modal(window, cx)
                                        }),
                                    ),
                                )
                                .child(
                                    primary_button("保存修改").id("modal-submit").on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.save_edit_form(window, cx)
                                        }),
                                    ),
                                ),
                        ),
                );
        }
        Modal::DeleteItem(item_id) => {
            if let Some(error) = this.form_error.clone() {
                card = card.child(form_error_box(&error));
            }
            if let Some(row) = this.book.row(item_id) {
                let model_item_count = this
                    .book
                    .models
                    .iter()
                    .find(|model| model.id == row.model_id)
                    .map(|model| model.items.len())
                    .unwrap_or(0);
                let mut warning = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .px(px(14.))
                    .py(px(12.))
                    .rounded(px(11.))
                    .bg(rgb(DANGER_SOFT))
                    .border_1()
                    .border_color(rgb(DANGER_BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(13.5))
                                    .line_height(px(20.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(INK))
                                    .child(format!("{} · {}", row.model_name, row.repair_item)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family("Consolas")
                                    .text_size(px(13.5))
                                    .line_height(px(20.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(INK))
                                    .child(format!("¥{}", price_text(row.price))),
                            ),
                    );
                if !row.color.is_empty() || !row.remark.is_empty() {
                    let mut meta = Vec::new();
                    if !row.color.is_empty() {
                        meta.push(row.color.clone());
                    }
                    if !row.remark.is_empty() {
                        meta.push(row.remark.clone());
                    }
                    warning = warning.child(
                        div()
                            .truncate()
                            .text_size(px(10.5))
                            .line_height(px(16.))
                            .text_color(rgb(MUTED))
                            .child(meta.join(" · ")),
                    );
                }
                let consequence = if model_item_count <= 1 {
                    format!(
                        "这是「{}」的最后一条报价；删除后，该型号也会从价目表移除。",
                        row.model_name
                    )
                } else {
                    format!(
                        "删除后将从「{}」移除该报价；同型号其余 {} 条不受影响。",
                        row.model_name,
                        model_item_count.saturating_sub(1)
                    )
                };
                warning = warning.child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(18.))
                        .text_color(rgb(DANGER))
                        .child(consequence),
                );
                card = card
                    .child(warning)
                    .child(hint(
                        "操作会立即保存，并自动把旧价目备份到 data/backups；界面不提供撤销。",
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .w_full()
                            .pt(px(2.))
                            .child(
                                ghost_button("保留").id("modal-cancel").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.close_modal(window, cx)
                                    }),
                                ),
                            )
                            .child(
                                danger_button("确认删除").id("modal-confirm-delete").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.confirm_delete_item(window, cx)
                                    }),
                                ),
                            ),
                    );
            } else {
                card = card
                    .child(hint("这条报价已经不存在，可能刚刚已被删除。"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .w_full()
                            .pt(px(2.))
                            .child(
                                ghost_button("关闭").id("modal-cancel").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.close_modal(window, cx)
                                    }),
                                ),
                            ),
                    );
            }
        }
        Modal::RenameModel(model_id) => {
            if let Some(error) = this.form_error.clone() {
                card = card.child(form_error_box(&error));
            }
            if let Some(model) = this
                .book
                .models
                .iter()
                .find(|model| &model.id == model_id)
                .cloned()
            {
                let count = model.items.len();
                card = card
                    .child(field_group("型号名称", &this.model_name_input, window, cx))
                    .child(hint(format!(
                        "只修改型号名称；「{}」下的 {count} 条维修项目（含项目名、颜色、价格和备注）保持不变。改名后请在对话和新清单里使用新名称，旧名称不再自动识别。",
                        model.name
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .w_full()
                            .pt(px(2.))
                            .child(
                                ghost_button("取消").id("modal-cancel").on_click(
                                    cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
                                ),
                            )
                            .child(
                                primary_button("保存名称").id("modal-submit").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.save_rename_model_form(window, cx)
                                    }),
                                ),
                            ),
                    );
            } else {
                card = card
                    .child(hint("这个型号已经不存在，可能刚刚已被删除。"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .w_full()
                            .pt(px(2.))
                            .child(
                                ghost_button("关闭").id("modal-cancel").on_click(
                                    cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
                                ),
                            ),
                    );
            }
        }
        Modal::DeleteModel(model_id) => {
            if let Some(error) = this.form_error.clone() {
                card = card.child(form_error_box(&error));
            }
            if let Some(model) = this
                .book
                .models
                .iter()
                .find(|model| &model.id == model_id)
                .cloned()
            {
                let count = model.items.len();
                let preview: Vec<String> = model
                    .items
                    .iter()
                    .take(5)
                    .map(|item| {
                        let color = if item.color.is_empty() {
                            String::new()
                        } else {
                            format!("（{}）", item.color)
                        };
                        format!("{}{} ¥{}", item.repair_item, color, price_text(item.price))
                    })
                    .collect();
                let more = if count > preview.len() {
                    format!("… 等共 {count} 条")
                } else {
                    String::new()
                };
                let mut warning = div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .px(px(14.))
                    .py(px(12.))
                    .rounded(px(11.))
                    .bg(rgb(DANGER_SOFT))
                    .border_1()
                    .border_color(rgb(DANGER_BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_size(px(13.5))
                                    .line_height(px(20.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(INK))
                                    .child(model.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(12.))
                                    .line_height(px(20.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(DANGER))
                                    .child(format!("全部 {count} 项")),
                            ),
                    );
                if !model.category.is_empty() {
                    warning = warning.child(
                        div()
                            .text_size(px(10.5))
                            .line_height(px(16.))
                            .text_color(rgb(MUTED))
                            .child(format!("所属系列：{}", model.category)),
                    );
                }
                if !preview.is_empty() {
                    let mut text = preview.join("、");
                    if !more.is_empty() {
                        text.push('、');
                        text.push_str(&more);
                    }
                    warning = warning.child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(18.))
                            .text_color(rgb(INK_SOFT))
                            .child(text),
                    );
                }
                warning = warning.child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(18.))
                        .text_color(rgb(DANGER))
                        .child(format!(
                            "删除后「{}」的 {count} 条维修项目会全部移除，型号也会从价目表消失。",
                            model.name
                        )),
                );
                card = card
                    .child(warning)
                    .child(hint(
                        "操作会立即保存，并自动把旧价目备份到 data/backups；界面不提供撤销。工作清单不会改动，引用该型号的行会在下次核价时变为待确认。",
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .w_full()
                            .pt(px(2.))
                            .child(
                                ghost_button("保留").id("modal-cancel").on_click(
                                    cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
                                ),
                            )
                            .child(
                                danger_button("确认删除型号").id("modal-confirm-delete").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.confirm_delete_model(window, cx)
                                    }),
                                ),
                            ),
                    );
            } else {
                card = card
                    .child(hint("这个型号已经不存在，可能刚刚已被删除。"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .w_full()
                            .pt(px(2.))
                            .child(
                                ghost_button("关闭").id("modal-cancel").on_click(
                                    cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
                                ),
                            ),
                    );
            }
        }
        Modal::WorkList => {
            if let Some(error) = this.form_error.clone() {
                card = card.child(form_error_box(&error));
            }
            let focused = this.worklist_input.read(cx).handle().is_focused(window);
            card = card
                .child(
                    div()
                        .w_full()
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(rgb(SURFACE_SOFT))
                        .border_1()
                        .border_color(rgb(if focused { BLUE_FOCUS } else { BORDER }))
                        .text_size(px(13.))
                        .line_height(px(22.))
                        .text_color(rgb(INK))
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                            let handle = this.worklist_input.read(cx).handle();
                            window.focus(&handle, cx);
                        }))
                        .child(this.worklist_input.clone()),
                )
                .child(hint("支持一次粘贴多行清单；保存后会同步到「报价单」。"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .w_full()
                        .pt(px(2.))
                        .child(
                            ghost_button("取消").id("modal-cancel").on_click(
                                cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
                            ),
                        )
                        .child(
                            primary_button("保存并重新核价").id("modal-submit").on_click(cx.listener(
                                |this, _, window, cx| this.save_worklist(window, cx),
                            )),
                        ),
                );
        }
        Modal::ModelPicker => {
            if let Some(error) = this.settings_error.clone() {
                card = card.child(form_error_box(&error));
            }
            let routes = this.model_routes.clone();
            let current_model = this.settings_model.read(cx).text(cx).trim().to_string();
            let current_model = active_model_id(&current_model);
            let effective = this.config();
            let normalized_base = if effective.base_url.trim().is_empty() {
                "https://api.deepseek.com".to_string()
            } else {
                effective.base_url.trim().trim_end_matches('/').to_string()
            };
            let configured = !effective.api_key.trim().is_empty();
            let supported_levels =
                supported_efforts(&routes, &normalized_base, &current_model).unwrap_or_default();
            let selected_effort = normalize_effort_for_model(
                &routes,
                &normalized_base,
                &current_model,
                &this.settings_effort,
            );
            let default_effort = routes
                .iter()
                .find(|route| route.id == current_model)
                .and_then(|route| route.default_effort.clone())
                .unwrap_or_else(|| "high".to_string());
            let default_effort_label = format!("默认{}", effort_label(&default_effort));

            let route_summary = if this.routes_loading {
                "正在获取账号可用型号…".to_string()
            } else if this.routes_live {
                format!("在线目录 · {} 个型号", routes.len())
            } else if routes.is_empty() {
                "暂无可用型号".to_string()
            } else {
                format!("内置目录 · {} 个型号", routes.len())
            };

            let refresh_button = div()
                .id("refresh-models")
                .flex()
                .items_center()
                .justify_center()
                .h(px(28.))
                .px(px(9.))
                .rounded(px(8.))
                .bg(rgb(SURFACE_SOFT))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(rgb(if this.routes_loading { FAINT } else { INK_SOFT }))
                .cursor_pointer()
                .when(!this.routes_loading, |el| {
                    el.hover(|style| {
                        style
                            .bg(rgb(SURFACE_SOFT2))
                            .border_color(rgb(BORDER_STRONG))
                            .text_color(rgb(INK))
                    })
                })
                .on_click(cx.listener(|this, _, _, cx| this.refresh_model_routes(cx)))
                .child(if this.routes_loading {
                    "获取中…"
                } else {
                    "↻ 刷新型号"
                });

            let config_notice = if configured {
                None
            } else {
                Some(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .w_full()
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(9.))
                        .bg(rgb(WARN_SOFT))
                        .border_1()
                        .border_color(rgb(WARN_BORDER))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .flex_1()
                                .min_w(px(0.))
                                .child(dot(WARN, 5.))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .line_height(px(17.))
                                        .text_color(rgb(WARN))
                                        .child("尚未配置 API Key，请先在左下角「设置」中填写。"),
                                ),
                        )
                        .child(
                            div()
                                .id("picker-open-settings")
                                .flex_shrink_0()
                                .h(px(26.))
                                .px(px(8.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(7.))
                                .bg(rgb(SURFACE))
                                .border_1()
                                .border_color(rgb(WARN_BORDER))
                                .text_size(px(10.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(INK))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(SURFACE_SOFT2)))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_settings(window, cx)
                                }))
                                .child("去设置"),
                        ),
                )
            };

            let base_changed = !this.routes_loading
                && !this.routes_base_url.is_empty()
                && this.routes_base_url != normalized_base;
            let route_notice = if !configured {
                None
            } else if base_changed {
                Some("连接设置中的 API 地址已变更，点「刷新型号」更新账号可用型号。".to_string())
            } else {
                this.routes_error.clone()
            };
            let notice_box = route_notice.map(|message| {
                div()
                    .flex()
                    .items_start()
                    .gap(px(7.))
                    .w_full()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(9.))
                    .bg(rgb(WARN_SOFT))
                    .border_1()
                    .border_color(rgb(WARN_BORDER))
                    .child(dot(WARN, 5.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(10.5))
                            .line_height(px(17.))
                            .text_color(rgb(WARN))
                            .child(message),
                    )
            });

            let routes_area: AnyElement = if routes.is_empty() {
                if this.routes_loading {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .w_full()
                        .h(px(54.))
                        .px(px(12.))
                        .rounded(px(12.))
                        .bg(rgb(SURFACE_SOFT))
                        .border_1()
                        .border_color(rgb(HAIRLINE))
                        .text_size(px(11.5))
                        .text_color(rgb(MUTED))
                        .child(dot(0xB9B9B2, 5.))
                        .child("正在获取模型列表…")
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .w_full()
                        .px(px(12.))
                        .py(px(11.))
                        .rounded(px(12.))
                        .bg(rgb(SURFACE_SOFT))
                        .border_1()
                        .border_color(rgb(HAIRLINE))
                        .text_size(px(11.5))
                        .line_height(px(18.))
                        .text_color(rgb(MUTED))
                        .child("没有可选型号，请在下方手动填写模型 ID。")
                        .into_any_element()
                }
            } else {
                let mut cards: Vec<AnyElement> = Vec::new();
                for route in &routes {
                    cards.push(model_route_card(
                        route,
                        current_model == route.id,
                        cx,
                    ));
                }
                div()
                    .id("model-routes-scroll")
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .w_full()
                    .max_h(px(190.))
                    .overflow_y_scroll()
                    .children(cards)
                    .into_any_element()
            };

            let custom_area: AnyElement = if this.settings_custom_model {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .w_full()
                    .child(field_group("模型 ID（自定义）", &this.settings_model, window, cx))
                    .child(hint(
                        "自定义模型不会自动匹配上方路由；DeepSeek 官方型号请直接点选卡片。",
                    ))
                    .into_any_element()
            } else {
                div()
                    .id("toggle-custom-model")
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(24.))
                    .px(px(4.))
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(SURFACE_SOFT)).text_color(rgb(INK)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.enable_custom_model(window, cx);
                    }))
                    .child("＋ 使用自定义模型 ID")
                    .into_any_element()
            };

            let effort_area: AnyElement = if supported_levels.is_empty() {
                div()
                    .w_full()
                    .px(px(11.))
                    .py(px(9.))
                    .rounded(px(10.))
                    .bg(rgb(SURFACE_SOFT))
                    .border_1()
                    .border_color(rgb(HAIRLINE))
                    .text_size(px(10.5))
                    .line_height(px(17.))
                    .text_color(rgb(MUTED))
                    .child(
                        "该模型未声明思考强度档位；请求不会附带 reasoning_effort，将使用服务端默认。",
                    )
                    .into_any_element()
            } else {
                let mut options: Vec<(String, String)> =
                    vec![("none".to_string(), "关闭".to_string())];
                for level in &supported_levels {
                    options.push((level.clone(), effort_label(level).to_string()));
                }
                let mut buttons: Vec<AnyElement> = Vec::new();
                for (level, label) in options {
                    let active = selected_effort == level;
                    let level_for_click = level.clone();
                    buttons.push(
                        div()
                            .id(SharedString::from(format!("effort-{level}")))
                            .flex_1()
                            .h(px(34.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(if active {
                                rgb(INK)
                            } else {
                                rgba(0x00000000)
                            })
                            .text_size(px(11.5))
                            .font_weight(if active {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::MEDIUM
                            })
                            .text_color(rgb(if active { SURFACE } else { INK_SOFT }))
                            .cursor_pointer()
                            .when(!active, |el| {
                                el.hover(|style| style.bg(rgb(SURFACE)).text_color(rgb(INK)))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings_effort = level_for_click.clone();
                                cx.notify();
                            }))
                            .child(label)
                            .into_any_element(),
                    );
                }
                let effort_hint = if selected_effort == "none" {
                    "关闭思考后响应更快，适合简单查价、改价。"
                } else if selected_effort == "low" {
                    "低强度适合日常查价与改价，思考 tokens 更少。"
                } else if selected_effort == "high" {
                    "强度越高，思考越深、耗时与 token 越多；日常查价可用「低」或「关闭」。"
                } else if selected_effort == "max" {
                    "最高强度耗时与 token 最多，适合复杂清单和多步核价。"
                } else {
                    "强度越高，思考越深、耗时与 token 也越多。"
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .gap(px(3.))
                            .p(px(3.))
                            .rounded(px(11.))
                            .bg(rgb(SURFACE_SOFT2))
                            .border_1()
                            .border_color(rgb(HAIRLINE))
                            .w_full()
                            .children(buttons),
                    )
                    .child(hint(effort_hint))
                    .into_any_element()
            };

            let footer_note = if this.routes_live {
                "型号、上下文与思考档位来自账号的模型目录。"
            } else if !is_deepseek_endpoint(&normalized_base) {
                if routes.is_empty() {
                    "当前无法读取账号目录；可在上方手动填写模型 ID。"
                } else {
                    "当前保留上次获取的型号目录；可稍后刷新或手动填写模型 ID。"
                }
            } else if routes.is_empty() {
                "当前无法读取账号目录；可在上方手动填写模型 ID。"
            } else {
                "当前为内置目录；凭据有效时会自动获取账号可用型号。"
            };

            let route_section = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(7.))
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(12.5))
                                        .line_height(px(18.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(INK))
                                        .child("模型路由"),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(10.5))
                                        .line_height(px(16.))
                                        .text_color(rgb(MUTED))
                                        .child(route_summary),
                                ),
                        )
                        .child(refresh_button),
                )
                .children(config_notice)
                .children(notice_box)
                .child(routes_area)
                .child(custom_area);

            card = card
                .child(route_section)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .line_height(px(18.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(INK))
                                        .child("思考强度"),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .line_height(px(16.))
                                        .text_color(rgb(MUTED))
                                        .child(if supported_levels.is_empty() {
                                            "服务默认".to_string()
                                        } else {
                                            default_effort_label.clone()
                                        }),
                                ),
                        )
                        .child(effort_area),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .w_full()
                        .pt(px(2.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(rgb(FAINT))
                                .child(footer_note),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(px(8.))
                                .flex_shrink_0()
                                .child(
                                    ghost_button("取消").id("modal-cancel").on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.close_modal(window, cx)
                                        }),
                                    ),
                                )
                                .child(
                                    primary_button("保存并应用").id("modal-submit").on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.save_model_selection(window, cx)
                                        }),
                                    ),
                                ),
                        ),
                );
        }
        Modal::Settings => {
            if let Some(error) = this.settings_error.clone() {
                card = card.child(form_error_box(&error));
            }
            let key_focused = this.settings_key.read(cx).is_focused(window);
            let base_focused = this.settings_base.read(cx).is_focused(window);
            let effective = this.config();
            let active_model = active_model_id(&effective.model);
            let model_label = this
                .model_routes
                .iter()
                .find(|route| route.id == active_model)
                .map(|route| route.name.clone())
                .unwrap_or_else(|| active_model.clone());
            let effort = normalize_reasoning_effort(&effective.reasoning_effort);
            let config_hint = if key_focused {
                "支持直接粘贴 sk- 开头的密钥；留空时读取环境变量 DEEPSEEK_API_KEY。"
            } else if base_focused {
                "API 地址默认 https://api.deepseek.com；修改后请保存。"
            } else {
                "API Key 以明文保存在本机 data/config.json；不会写入对话内容。"
            };

            card = card
                .child(field_group("DeepSeek API Key", &this.settings_key, window, cx))
                .child(hint(config_hint))
                .child(field_group("API 地址", &this.settings_base, window, cx))
                .child(hint("连接设置只影响接口调用；模型列表会在打开输入框底部的模型选择器时自动刷新。"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .w_full()
                        .px(px(11.))
                        .py(px(8.))
                        .rounded(px(10.))
                        .bg(rgb(SURFACE_SOFT))
                        .border_1()
                        .border_color(rgb(HAIRLINE))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(rgb(MUTED))
                                .child("当前模型"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(px(11.5))
                                .line_height(px(18.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(rgb(INK))
                                .child(format!("{model_label} · 思考{}", effort_label(&effort))),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .line_height(px(16.))
                                .text_color(rgb(FAINT))
                                .child("在输入框底部切换"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .w_full()
                        .pt(px(2.))
                        .child(
                            ghost_button("取消").id("modal-cancel").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.close_modal(window, cx)
                                }),
                            ),
                        )
                        .child(
                            primary_button("保存设置").id("modal-submit").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.save_settings(window, cx);
                                }),
                            ),
                        ),
                );
        }
        Modal::Usage(message_id) => {
            let message = this.active_session().and_then(|session| {
                session
                    .messages
                    .iter()
                    .find(|message| &message.id == message_id)
                    .cloned()
            });
            let mut content_built = false;
            if let Some(message) = message {
                if let Some(usage) = message.usage.clone() {
                    content_built = true;
                    let effective = this.config();
                    let used_model = if message.model.trim().is_empty() {
                        active_model_id(&effective.model)
                    } else {
                        message.model.trim().to_string()
                    };
                    let provider = provider_label(&effective.base_url);
                    let cache_rate = usage.cache_hit_rate_percent();
                    let mut rows: Vec<AnyElement> = Vec::new();
                    rows.push(
                        usage_stat_row(
                            "提供方 / 模型",
                            format!("{provider} / {used_model}"),
                        )
                        .into_any_element(),
                    );
                    rows.push(
                        usage_stat_row(
                            "缓存命中",
                            if usage.prompt_tokens > 0 {
                                format!("{cache_rate:.1}%")
                            } else {
                                "—".to_string()
                            },
                        )
                        .into_any_element(),
                    );
                    rows.push(
                        usage_stat_row(
                            "未缓存输入",
                            format!("{} tok", format_integer(usage.cache_miss_tokens)),
                        )
                        .into_any_element(),
                    );
                    rows.push(
                        usage_stat_row(
                            "缓存读取",
                            format!("{} tok", format_integer(usage.cache_hit_tokens)),
                        )
                        .into_any_element(),
                    );
                    rows.push(
                        usage_stat_row(
                            "缓存写入",
                            format!("{} tok", format_integer(usage.cache_write_tokens)),
                        )
                        .into_any_element(),
                    );
                    rows.push(
                        usage_stat_row(
                            "输出",
                            format!("{} tok", format_integer(usage.completion_tokens)),
                        )
                        .into_any_element(),
                    );
                    if usage.reasoning_tokens > 0 {
                        rows.push(
                            usage_stat_row(
                                "其中思考（含在输出中）",
                                format!("{} tok", format_integer(usage.reasoning_tokens)),
                            )
                            .into_any_element(),
                        );
                    }
                    if usage.calls > 0 {
                        rows.push(
                            usage_stat_row("模型调用", format!("{} 次", usage.calls))
                                .into_any_element(),
                        );
                    }

                    let cost = estimate_cost(&usage, &used_model, &message.created_at);
                    let cost_block: AnyElement = if let Some(cost) = cost {
                        let period = if cost.peak { "高峰时段" } else { "空闲时段" };
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .w_full()
                            .pt(px(9.))
                            .border_t_1()
                            .border_color(rgb(HAIRLINE))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .line_height(px(18.))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(rgb(INK))
                                                    .child("预估费用"),
                                            )
                                            .child(
                                                div()
                                                    .h(px(18.))
                                                    .px(px(5.))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .rounded(px(4.))
                                                    .bg(rgb(SURFACE_SOFT2))
                                                    .text_size(px(9.))
                                                    .text_color(rgb(MUTED))
                                                    .child(period),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(21.))
                                            .line_height(px(27.))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(INK))
                                            .child(format_cost_cny(cost.total_cny)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .line_height(px(16.))
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "未缓存输入 {} · 缓存读取 {} · 输出 {}",
                                        format_cost_cny(cost.cache_miss_cny),
                                        format_cost_cny(cost.cache_hit_cny),
                                        format_cost_cny(cost.output_cny)
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .line_height(px(16.))
                                    .text_color(rgb(FAINT))
                                    .child(
                                        "按 DeepSeek 官方价目估算；空闲时段为高峰半价，未区分法定节假日，实际以账单为准。",
                                    ),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .w_full()
                            .pt(px(9.))
                            .border_t_1()
                            .border_color(rgb(HAIRLINE))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .line_height(px(18.))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(rgb(INK))
                                            .child("预估费用"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(MUTED))
                                            .child("未配置该模型价格"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .line_height(px(16.))
                                    .text_color(rgb(FAINT))
                                    .child(
                                        "仅对 DeepSeek 官方 deepseek-flash / deepseek-v4-pro 估算费用；自定义模型只显示用量。",
                                    ),
                            )
                            .into_any_element()
                    };

                    card = card.child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .rounded(px(13.))
                            .bg(rgb(SURFACE_SOFT))
                            .border_1()
                            .border_color(rgb(HAIRLINE))
                            .p(px(14.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .pb(px(9.))
                                    .border_b_1()
                                    .border_color(rgb(HAIRLINE))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .size(px(8.))
                                                    .rounded(px(2.))
                                                    .bg(rgb(INK_SOFT)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .line_height(px(18.))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(rgb(INK_SOFT))
                                                    .child("本轮用量"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(17.))
                                            .line_height(px(24.))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(INK))
                                            .child(format!(
                                                "{} tok",
                                                format_integer(usage.total_tokens)
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .pt(px(5.))
                                    .children(rows),
                            )
                            .child(
                                div()
                                    .pt(px(5.))
                                    .text_size(px(10.))
                                    .line_height(px(16.))
                                    .text_color(rgb(FAINT))
                                    .child(format!(
                                        "累计自 {} 次模型调用；每轮都会重复发送系统提示与历史上下文，命中缓存的部分按缓存价计费。",
                                        usage.calls.max(1)
                                    )),
                            )
                            .child(cost_block),
                    );
                }
            }
            if !content_built {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .w_full()
                        .px(px(12.))
                        .py(px(12.))
                        .rounded(px(11.))
                        .bg(rgb(SURFACE_SOFT))
                        .border_1()
                        .border_color(rgb(HAIRLINE))
                        .text_size(px(11.5))
                        .line_height(px(18.))
                        .text_color(rgb(MUTED))
                        .child("这条回复没有记录 token 用量。")
                        .child("旧会话或服务端未返回 usage 时无法估算费用。"),
                );
            }
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .w_full()
                    .pt(px(2.))
                    .child(
                        primary_button("知道了").id("usage-close").on_click(
                            cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
                        ),
                    ),
            );
        }

    }

    div()
        .id("modal-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x0000004D))
        .occlude()
        .on_mouse_down(MouseButton::Left, cx.listener(MainView::backdrop_click))
        .child(card)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_lines_keep_markdown_kinds_and_plain_selection_text() {
        let lines = parse_reply_lines(
            "### 待确认\n\n- **gt6/42 换外屏**：找不到型号\n普通行 `GT6/46`",
        );
        assert_eq!(lines[0].kind, ReplyLineKind::H3);
        assert_eq!(lines[0].text, "待确认");
        assert_eq!(lines[1].kind, ReplyLineKind::Blank);
        assert_eq!(lines[2].kind, ReplyLineKind::Bullet);
        assert_eq!(lines[2].text, "gt6/42 换外屏：找不到型号");
        assert_eq!(lines[3].kind, ReplyLineKind::Paragraph);
        assert_eq!(lines[3].text, "普通行 GT6/46");
        let plain = lines
            .iter()
            .filter(|line| line.kind != ReplyLineKind::Blank)
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(plain, "待确认\ngt6/42 换外屏：找不到型号\n普通行 GT6/46");
    }

    #[test]
    fn sent_user_messages_parse_quotes_for_compact_display() {
        let content = "> 引用 Pima 的回复（01:13）：\n> 待确认：gt6/42 换外屏\n> GT6Pro；请确认具体型号\n\n应该是打错了，它就是gt6/42的\n重新算一下";
        let parsed = parse_user_message(content);
        assert_eq!(parsed.quotes.len(), 1);
        assert_eq!(parsed.quotes[0].time, "01:13");
        assert_eq!(
            parsed.quotes[0].text,
            "待确认：gt6/42 换外屏\nGT6Pro；请确认具体型号"
        );
        assert_eq!(parsed.body, "应该是打错了，它就是gt6/42的\n重新算一下");

        let two = "> 引用 Pima 的回复（01:13）：\n> 第一段\n\n> 引用 Pima 的回复（01:14）：\n> 第二段\n\n追问";
        let parsed = parse_user_message(two);
        assert_eq!(parsed.quotes.len(), 2);
        assert_eq!(parsed.quotes[0].text, "第一段");
        assert_eq!(parsed.quotes[1].time, "01:14");
        assert_eq!(parsed.quotes[1].text, "第二段");
        assert_eq!(parsed.body, "追问");

        let plain = parse_user_message("这是普通问题\n> 普通 Markdown 引用");
        assert!(plain.quotes.is_empty());
        assert_eq!(plain.body, "这是普通问题\n> 普通 Markdown 引用");
    }

    #[test]
    fn sent_user_message_lines_are_selectable_as_plain_text() {
        let list = "gt6/46 黑色 6448 换外屏偏光\nwatch5/46 钛合金 0236 换后盖陶瓷";
        let lines = user_selectable_lines(list);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines.join("\n"), list);

        let quoted = "> 引用 Pima 的回复（01:13）：\n> 待确认：gt6/42 换外屏\n\n应该是打错了\n重新算一下";
        let lines = user_selectable_lines(quoted);
        assert_eq!(lines, vec!["应该是打错了", "重新算一下"]);

        let quote_only = "> 引用 Pima 的回复（01:13）：\n> 只有引用";
        assert!(user_selectable_lines(quote_only).is_empty());
    }

    #[test]
    fn user_line_ranges_map_drag_selection_to_plain_text() {
        let lines: Vec<String> = vec![
            "gt6/46 黑色 6448 换外屏偏光".to_string(),
            String::new(),
            "watch5/46 钛合金 0236 换后盖陶瓷".to_string(),
        ];
        let full = lines.join("\n");
        let ranges = line_byte_ranges(&lines);
        assert_eq!(&full[ranges[0].0..ranges[0].1], lines[0]);
        assert_eq!(ranges[1].0, ranges[1].1);
        assert_eq!(&full[ranges[2].0..ranges[2].1], lines[2]);
        // A drag from line 1 to line 3 keeps the blank line's newline.
        assert_eq!(
            &full[ranges[0].0..ranges[2].1],
            format!("{}\n\n{}", lines[0], lines[2])
        );
        // Partial selection inside the wrapped/right-aligned bubble stays local.
        let start = ranges[2].0;
        assert_eq!(&full[start + 5..start + 9], "5/46");
    }
}
