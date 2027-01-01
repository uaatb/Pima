//! A small multi-line text editor adapted from GPUI 0.3's `view_example` editor.
//!
//! It keeps only what this app needs: caret movement (including Up/Down across
//! soft-wrapped rows, word jumps, Home/End and page moves), mouse click
//! positioning and drag selection, keyboard selection with copy/cut/paste, IME
//! composition, newlines, and submit-on-Enter for the chat composer. Lines soft
//! wrap inside the available width, and the editor auto-grows up to a fixed
//! number of visible rows before scrolling with the wheel.

use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, ScrollEvent, SharedString,
    Style, Subscription, Task, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine, div,
    fill, hsla, point, prelude::*, px, relative, rgba, size,
};
use unicode_segmentation::*;

use crate::actions::{
    Backspace, Copy, Cut, Delete, DeleteWordBackward, DeleteWordForward, DocumentEnd,
    DocumentStart, Down, End, Enter, Home, Left, Newline, PageDown, PageUp, Paste, Right,
    SelectAll, SelectDocumentEnd, SelectDocumentStart, SelectDown, SelectEnd, SelectHome,
    SelectLeft, SelectPageDown, SelectPageUp, SelectRight, SelectUp, SelectWordLeft,
    SelectWordRight, Up, WordLeft, WordRight,
};

const CARET_COLOR: u32 = 0x2E6B55;
/// Same translucent blue the assistant reply selection uses.
const SELECTION_COLOR: u32 = 0x3B6FE04D;

#[derive(Clone, Debug)]
pub enum TextareaEvent {
    Submitted,
}

pub struct Textarea {
    focus_handle: FocusHandle,
    content: String,
    placeholder: SharedString,
    /// Selected byte range, always `start <= end`.
    selected_range: Range<usize>,
    /// When true the active caret end is `selected_range.start`.
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    cursor_visible: bool,
    min_lines: usize,
    max_lines: usize,
    submit_on_enter: bool,
    key_context: &'static str,
    /// First visible visual (soft-wrapped) row (0 = top). Long content scrolls
    /// inside the fixed-height editor instead of silently hiding lines past
    /// `max_lines`.
    scroll_top: usize,
    /// Fractional wheel delta accumulated between whole-row scroll steps.
    scroll_accum: f32,
    /// Set whenever the caret moves or the text changes so the next paint
    /// scrolls the caret back into view. Wheel scrolling leaves it false so
    /// the user can look around without the view snapping back.
    pending_scroll_to_cursor: bool,
    /// Preferred x position kept while moving up/down through short lines.
    vertical_goal_x: Option<Pixels>,
    is_selecting: bool,
    /// Last shaped layout (content + wrapped rows + bounds) used for painting,
    /// hit testing and caret movement between frames.
    last_layout: Option<Rc<ContentLayout>>,
    _blink_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TextareaEvent> for Textarea {}

impl Textarea {
    pub fn new(
        placeholder: impl Into<SharedString>,
        min_lines: usize,
        max_lines: usize,
        submit_on_enter: bool,
        key_context: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let focus_sub = cx.on_focus(&focus_handle, window, |this, _window, cx| {
            this.start_blink(cx);
        });
        let blur_sub = cx.on_blur(&focus_handle, window, |this, _window, cx| {
            this.stop_blink(cx);
        });
        Self {
            focus_handle,
            content: String::new(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            cursor_visible: false,
            min_lines: min_lines.max(1),
            max_lines: max_lines.max(min_lines.max(1)),
            submit_on_enter,
            key_context,
            scroll_top: 0,
            scroll_accum: 0.0,
            pending_scroll_to_cursor: false,
            vertical_goal_x: None,
            is_selecting: false,
            last_layout: None,
            _blink_task: Task::ready(()),
            _subscriptions: vec![focus_sub, blur_sub],
        }
    }

    pub fn handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn text(&self, _cx: &App) -> String {
        self.content.clone()
    }

    pub fn set_text(
        &mut self,
        value: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.content = value.into();
        let end = self.content.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        self.cursor_visible = true;
        self.scroll_top = 0;
        self.scroll_accum = 0.0;
        self.pending_scroll_to_cursor = true;
        self.vertical_goal_x = None;
        self.is_selecting = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_text("", window, cx);
    }

    /// Active end of the selection: where typing and caret movement act.
    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn start_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        self._blink_task = Self::spawn_blink_task(cx);
    }

    fn stop_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = false;
        self._blink_task = Task::ready(());
        self.is_selecting = false;
        cx.notify();
    }

    fn spawn_blink_task(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let result = this.update(cx, |editor, cx| {
                    editor.cursor_visible = !editor.cursor_visible;
                    cx.notify();
                });
                if result.is_err() {
                    break;
                }
            }
        })
    }

    fn reset_blink(&mut self, cx: &mut Context<Self>) {
        self.cursor_visible = true;
        self._blink_task = Self::spawn_blink_task(cx);
    }

    /// Shaped layout matching the current content. Re-shapes on demand when
    /// the content changed since the last paint so movement and hit testing
    /// never work against stale geometry.
    fn layout_snapshot(&self, window: &mut Window) -> Option<Rc<ContentLayout>> {
        let last = self.last_layout.as_ref()?;
        if last.content == self.content {
            return Some(last.clone());
        }
        let is_placeholder = self.content.is_empty();
        let display = if is_placeholder {
            self.placeholder.to_string()
        } else {
            self.content.clone()
        };
        let color = if is_placeholder {
            placeholder_color()
        } else {
            last.text_color
        };
        let marked = if is_placeholder {
            None
        } else {
            self.marked_range.as_ref()
        };
        let lines = shape_lines(
            window,
            &display,
            color,
            marked,
            &last.font,
            last.font_size,
            last.wrap_width,
        );
        Some(Rc::new(ContentLayout::new(
            self.content.clone(),
            lines,
            last.bounds,
            last.wrap_width,
            last.line_height,
            last.font.clone(),
            last.font_size,
            last.text_color,
        )))
    }

    fn visible_rows_hint(&self) -> usize {
        match self.last_layout.as_ref() {
            Some(layout) => visible_line_count_for(layout.total_rows, self.min_lines, self.max_lines),
            None => visible_line_count_for(
                self.content.split('\n').count().max(1),
                self.min_lines,
                self.max_lines,
            ),
        }
    }

    // ---- caret & selection movement -------------------------------------

    fn move_to(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        let offset = clamp_offset(&self.content, offset);
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.vertical_goal_x = None;
        self.pending_scroll_to_cursor = true;
        window.notify_text_selection_changed(&self.focus_handle);
        self.reset_blink(cx);
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        let offset = clamp_offset(&self.content, offset);
        let (range, reversed) =
            extend_selection(self.selected_range.clone(), self.selection_reversed, offset);
        self.selected_range = range;
        self.selection_reversed = reversed;
        self.vertical_goal_x = None;
        self.pending_scroll_to_cursor = true;
        window.notify_text_selection_changed(&self.focus_handle);
        self.reset_blink(cx);
        cx.notify();
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let target = previous_boundary(&self.content, self.cursor_offset());
            self.move_to(target, window, cx);
        } else {
            let start = self.selected_range.start;
            self.move_to(start, window, cx);
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let target = next_boundary(&self.content, self.cursor_offset());
            self.move_to(target, window, cx);
        } else {
            let end = self.selected_range.end;
            self.move_to(end, window, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        let target = previous_boundary(&self.content, self.cursor_offset());
        self.select_to(target, window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        let target = next_boundary(&self.content, self.cursor_offset());
        self.select_to(target, window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        let target = previous_word_boundary(&self.content, self.cursor_offset());
        self.move_to(target, window, cx);
    }

    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        let target = next_word_boundary(&self.content, self.cursor_offset());
        self.move_to(target, window, cx);
    }

    fn select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = previous_word_boundary(&self.content, self.cursor_offset());
        self.select_to(target, window, cx);
    }

    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = next_word_boundary(&self.content, self.cursor_offset());
        self.select_to(target, window, cx);
    }

    /// Move the caret (or the selection's active end) by `step` visual rows,
    /// keeping the preferred x column so short lines don't drag the caret.
    fn move_vertical(
        &mut self,
        step: isize,
        extend_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(layout) = self.layout_snapshot(window) else {
            return;
        };
        let cursor = self.cursor_offset();
        let (row, x) = layout.cursor_row_x(cursor);
        let goal_x = self.vertical_goal_x.unwrap_or(x);
        let target_row = step_row(row, step, layout.total_rows);
        let offset = layout.offset_for_row_and_x(target_row, goal_x);
        if extend_selection {
            self.select_to(offset, window, cx);
        } else {
            self.move_to(offset, window, cx);
        }
        self.vertical_goal_x = Some(goal_x);
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(-1, false, window, cx);
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(1, false, window, cx);
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(-1, true, window, cx);
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_vertical(1, true, window, cx);
    }

    fn page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        let step = self.page_step();
        self.move_vertical(-step, false, window, cx);
    }

    fn page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        let step = self.page_step();
        self.move_vertical(step, false, window, cx);
    }

    fn select_page_up(&mut self, _: &SelectPageUp, window: &mut Window, cx: &mut Context<Self>) {
        let step = self.page_step();
        self.move_vertical(-step, true, window, cx);
    }

    fn select_page_down(
        &mut self,
        _: &SelectPageDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let step = self.page_step();
        self.move_vertical(step, true, window, cx);
    }

    fn page_step(&self) -> isize {
        self.visible_rows_hint().saturating_sub(1).max(1) as isize
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        let (start, _) = line_bounds(&self.content, self.cursor_offset());
        self.move_to(start, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        let (_, end) = line_bounds(&self.content, self.cursor_offset());
        self.move_to(end, window, cx);
    }

    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        let (start, _) = line_bounds(&self.content, self.cursor_offset());
        self.select_to(start, window, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        let (_, end) = line_bounds(&self.content, self.cursor_offset());
        self.select_to(end, window, cx);
    }

    fn document_start(&mut self, _: &DocumentStart, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn document_end(&mut self, _: &DocumentEnd, window: &mut Window, cx: &mut Context<Self>) {
        let end = self.content.len();
        self.move_to(end, window, cx);
    }

    fn select_document_start(
        &mut self,
        _: &SelectDocumentStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(0, window, cx);
    }

    fn select_document_end(
        &mut self,
        _: &SelectDocumentEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = self.content.len();
        self.select_to(end, window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        let end = self.content.len();
        self.select_to(end, window, cx);
    }

    // ---- editing --------------------------------------------------------

    /// Replace `range` with `new_text`, leaving the caret after the insertion.
    fn replace_range(
        &mut self,
        range: Range<usize>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = clamp_offset(&self.content, range.start);
        let end = clamp_offset(&self.content, range.end.max(start));
        self.content = self.content[..start].to_owned() + new_text + &self.content[end..];
        let cursor = start + new_text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.pending_scroll_to_cursor = true;
        self.vertical_goal_x = None;
        window.notify_text_input_changed(&self.focus_handle);
        self.reset_blink(cx);
        cx.notify();
    }

    fn delete_selection_or_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_range(range, "", window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let range = self.selected_range.clone();
            self.delete_selection_or_range(range, window, cx);
            return;
        }
        let cursor = self.cursor_offset();
        if cursor > 0 {
            let prev = previous_boundary(&self.content, cursor);
            self.delete_selection_or_range(prev..cursor, window, cx);
        } else {
            self.reset_blink(cx);
        }
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let range = self.selected_range.clone();
            self.delete_selection_or_range(range, window, cx);
            return;
        }
        let cursor = self.cursor_offset();
        if cursor < self.content.len() {
            let next = next_boundary(&self.content, cursor);
            self.delete_selection_or_range(cursor..next, window, cx);
        } else {
            self.reset_blink(cx);
        }
    }

    fn delete_word_backward(
        &mut self,
        _: &DeleteWordBackward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selected_range.is_empty() {
            let range = self.selected_range.clone();
            self.delete_selection_or_range(range, window, cx);
            return;
        }
        let cursor = self.cursor_offset();
        if cursor > 0 {
            let prev = previous_word_boundary(&self.content, cursor);
            self.delete_selection_or_range(prev..cursor, window, cx);
        } else {
            self.reset_blink(cx);
        }
    }

    fn delete_word_forward(
        &mut self,
        _: &DeleteWordForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selected_range.is_empty() {
            let range = self.selected_range.clone();
            self.delete_selection_or_range(range, window, cx);
            return;
        }
        let cursor = self.cursor_offset();
        if cursor < self.content.len() {
            let next = next_word_boundary(&self.content, cursor);
            self.delete_selection_or_range(cursor..next, window, cx);
        } else {
            self.reset_blink(cx);
        }
    }

    fn insert_newline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_text_in_range(None, "\n", window, cx);
    }

    fn enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.submit_on_enter {
            cx.emit(TextareaEvent::Submitted);
        } else {
            self.insert_newline(window, cx);
        }
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        self.insert_newline(window, cx);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            // Chat input stays honest to what is shown: long pasted work lists
            // are preserved line by line so the quote tool can parse them.
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            let range = self.selected_range.clone();
            self.delete_selection_or_range(range, window, cx);
        }
    }

    // ---- mouse ----------------------------------------------------------

    fn offset_for_mouse_position(&self, position: Point<Pixels>, window: &mut Window) -> usize {
        let Some(layout) = self.layout_snapshot(window) else {
            return self.cursor_offset();
        };
        let line_height = layout.line_height.max(px(1.));
        let relative_y = position.y - layout.bounds.top() + line_height * self.scroll_top as f32;
        let row = if relative_y <= px(0.) {
            0
        } else {
            (relative_y / line_height) as usize
        };
        let row = row.min(layout.total_rows.saturating_sub(1));
        layout.offset_for_row_and_x(row, position.x - layout.bounds.left())
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        let index = self.offset_for_mouse_position(event.position, window);
        if event.click_count >= 3 {
            let (start, end) = line_bounds(&self.content, index);
            self.move_to(start, window, cx);
            self.select_to(end, window, cx);
        } else if event.click_count == 2 {
            let range = word_range_at(&self.content, index);
            if range.is_empty() {
                self.move_to(index, window, cx);
            } else {
                self.move_to(range.start, window, cx);
                self.select_to(range.end, window, cx);
            }
        } else if event.modifiers.shift {
            self.select_to(index, window, cx);
        } else {
            self.move_to(index, window, cx);
        }
        self.is_selecting = true;
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting && event.pressed_button == Some(MouseButton::Left) {
            let index = self.offset_for_mouse_position(event.position, window);
            self.select_to(index, window, cx);
        }
    }

    // ---- wheel scrolling ------------------------------------------------

    fn scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let line_height = f32::from(window.line_height()).max(1.0);
        let pixels = event.delta.pixel_delta(window.line_height());
        // GPUI reports positive Y delta when scrolling upward; our scroll_top
        // grows downward, so invert the sign.
        let delta_lines = -f32::from(pixels.y) / line_height;
        let total_rows = self
            .last_layout
            .as_ref()
            .map(|layout| layout.total_rows)
            .unwrap_or_else(|| self.content.split('\n').count().max(1));
        let visible_rows = visible_line_count_for(total_rows, self.min_lines, self.max_lines);
        let (next, accum) = apply_scroll_delta(
            total_rows,
            visible_rows,
            self.scroll_top,
            self.scroll_accum,
            delta_lines,
        );
        if next == self.scroll_top && accum == self.scroll_accum {
            return;
        }
        self.scroll_top = next;
        self.scroll_accum = accum;
        cx.notify();
    }

    // ---- UTF-16 conversion for the platform text input ------------------

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }
}

// ---------------------------------------------------------------------------
// Pure text helpers
// ---------------------------------------------------------------------------

fn placeholder_color() -> Hsla {
    hsla(0., 0., 0.35, 0.45)
}

fn visible_line_count_for(total_lines: usize, min_lines: usize, max_lines: usize) -> usize {
    total_lines.clamp(min_lines.max(1), max_lines.max(min_lines.max(1)))
}

/// Clamp the viewport to the content and scroll just enough to keep the
/// caret's line visible.
fn keep_cursor_line_visible(
    total_lines: usize,
    visible_lines: usize,
    cursor_line: usize,
    scroll_top: usize,
) -> usize {
    let max_scroll = total_lines.saturating_sub(visible_lines);
    let mut top = scroll_top.min(max_scroll);
    if cursor_line < top {
        top = cursor_line;
    } else if cursor_line >= top.saturating_add(visible_lines) {
        top = cursor_line + 1 - visible_lines;
    }
    top.min(max_scroll)
}

/// Apply a scroll delta expressed in lines (positive = toward newer/lower
/// lines). Fractional deltas accumulate between calls so trackpad scrolling is
/// smooth, and the result is always clamped to [0, total_lines - visible].
fn apply_scroll_delta(
    total_lines: usize,
    visible_lines: usize,
    scroll_top: usize,
    accumulator: f32,
    delta_lines: f32,
) -> (usize, f32) {
    let max_scroll = total_lines.saturating_sub(visible_lines);
    let top = scroll_top.min(max_scroll);
    if max_scroll == 0 || !delta_lines.is_finite() {
        return (0, 0.0);
    }
    let mut accumulator = accumulator + delta_lines;
    let step = accumulator.trunc();
    if step == 0.0 {
        return (top, accumulator);
    }
    accumulator -= step;
    let requested = top as i64 + step as i64;
    let next = requested.clamp(0, max_scroll as i64) as usize;
    if next == top {
        accumulator = 0.0;
    }
    (next, accumulator)
}

fn step_row(row: usize, step: isize, total_rows: usize) -> usize {
    if total_rows == 0 {
        return 0;
    }
    if step < 0 {
        row.saturating_sub(step.unsigned_abs())
    } else {
        row.saturating_add(step as usize).min(total_rows - 1)
    }
}

fn clamp_offset(content: &str, offset: usize) -> usize {
    let mut offset = offset.min(content.len());
    while offset > 0 && !content.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn previous_boundary(content: &str, offset: usize) -> usize {
    content
        .grapheme_indices(true)
        .rev()
        .find_map(|(idx, _)| (idx < offset).then_some(idx))
        .unwrap_or(0)
}

fn next_boundary(content: &str, offset: usize) -> usize {
    content
        .grapheme_indices(true)
        .find_map(|(idx, _)| (idx > offset).then_some(idx))
        .unwrap_or(content.len())
}

/// Byte range of the logical line containing `offset` (excluding its newline).
fn line_bounds(content: &str, offset: usize) -> (usize, usize) {
    let offset = clamp_offset(content, offset);
    let start = content[..offset]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let end = content[offset..]
        .find('\n')
        .map(|index| offset + index)
        .unwrap_or(content.len());
    (start, end)
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn previous_word_boundary(content: &str, offset: usize) -> usize {
    let offset = clamp_offset(content, offset);
    let chars: Vec<(usize, char)> = content[..offset].char_indices().collect();
    let mut index = chars.len();
    while index > 0 && !is_word_char(chars[index - 1].1) {
        index -= 1;
    }
    while index > 0 && is_word_char(chars[index - 1].1) {
        index -= 1;
    }
    chars.get(index).map(|&(byte, _)| byte).unwrap_or(0)
}

fn next_word_boundary(content: &str, offset: usize) -> usize {
    let offset = clamp_offset(content, offset);
    let chars: Vec<(usize, char)> = content[offset..].char_indices().collect();
    let mut index = 0;
    while index < chars.len() && !is_word_char(chars[index].1) {
        index += 1;
    }
    while index < chars.len() && is_word_char(chars[index].1) {
        index += 1;
    }
    chars
        .get(index)
        .map(|&(byte, _)| offset + byte)
        .unwrap_or(content.len())
}

/// Word (or single punctuation mark) under `offset`, used by double-click.
fn word_range_at(content: &str, offset: usize) -> Range<usize> {
    let offset = clamp_offset(content, offset);
    if content.is_empty() {
        return 0..0;
    }
    let at_offset = content[offset..].chars().next();
    let previous = content[..offset].chars().next_back();
    let (probe, ch) = match at_offset {
        Some(ch) if is_word_char(ch) => (offset, ch),
        Some(ch) => match previous {
            Some(prev) if is_word_char(prev) => (previous_boundary(content, offset), prev),
            _ => (offset, ch),
        },
        None => match previous {
            Some(prev) => (previous_boundary(content, offset), prev),
            None => return offset..offset,
        },
    };
    if !is_word_char(ch) {
        return probe..probe + ch.len_utf8();
    }
    let mut start = probe;
    while start > 0 {
        let prev = content[..start].chars().next_back().unwrap();
        if is_word_char(prev) {
            start -= prev.len_utf8();
        } else {
            break;
        }
    }
    let mut end = probe + ch.len_utf8();
    while end < content.len() {
        let next = content[end..].chars().next().unwrap();
        if is_word_char(next) {
            end += next.len_utf8();
        } else {
            break;
        }
    }
    start..end
}

/// Extend or shrink a selection toward `offset`, flipping the active end when
/// the caret crosses the anchor. Returns the normalized range and direction.
fn extend_selection(
    mut selected: Range<usize>,
    mut reversed: bool,
    offset: usize,
) -> (Range<usize>, bool) {
    if reversed {
        selected.start = offset;
    } else {
        selected.end = offset;
    }
    if selected.end < selected.start {
        reversed = !reversed;
        (selected.end..selected.start, reversed)
    } else {
        (selected, reversed)
    }
}

// ---------------------------------------------------------------------------
// Shaped layout
// ---------------------------------------------------------------------------

/// Shaped content with soft wrapping plus the geometry needed to map between
/// byte offsets and (visual row, x) positions.
struct ContentLayout {
    content: String,
    lines: Vec<WrappedLine>,
    /// Byte offset where each logical line starts in `content`.
    line_starts: Vec<usize>,
    /// Visual row where each logical line starts.
    row_starts: Vec<usize>,
    total_rows: usize,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    wrap_width: Pixels,
    font: Font,
    font_size: Pixels,
    text_color: Hsla,
}

impl ContentLayout {
    fn new(
        content: String,
        mut lines: Vec<WrappedLine>,
        bounds: Bounds<Pixels>,
        wrap_width: Pixels,
        line_height: Pixels,
        font: Font,
        font_size: Pixels,
        text_color: Hsla,
    ) -> Self {
        if lines.is_empty() {
            lines.push(WrappedLine::default());
        }
        let mut line_starts = Vec::with_capacity(lines.len());
        let mut row_starts = Vec::with_capacity(lines.len());
        let mut offset = 0usize;
        let mut row = 0usize;
        for line in &lines {
            line_starts.push(offset);
            row_starts.push(row);
            offset += line.len() + 1;
            row += line.wrap_boundaries().len() + 1;
        }
        Self {
            content,
            lines,
            line_starts,
            row_starts,
            total_rows: row.max(1),
            bounds,
            line_height,
            wrap_width,
            font,
            font_size,
            text_color,
        }
    }

    fn line_rows(&self, line_index: usize) -> usize {
        self.lines
            .get(line_index)
            .map(|line| line.wrap_boundaries().len() + 1)
            .unwrap_or(1)
    }

    fn line_index_for_offset(&self, offset: usize) -> usize {
        let index = self.line_starts.partition_point(|&start| start <= offset);
        index
            .saturating_sub(1)
            .min(self.lines.len().saturating_sub(1))
    }

    /// Visual (soft-wrapped) row and row-local x for a byte offset.
    fn cursor_row_x(&self, offset: usize) -> (usize, Pixels) {
        let offset = clamp_offset(&self.content, offset);
        let line_index = self.line_index_for_offset(offset);
        let Some(line) = self.lines.get(line_index) else {
            return (0, px(0.));
        };
        let local = offset
            .saturating_sub(self.line_starts[line_index])
            .min(line.len());
        let Some(position) = line.position_for_index(local, self.line_height) else {
            return (self.row_starts[line_index], px(0.));
        };
        let row_in_line = (position.y / self.line_height)
            .round()
            .max(0.0) as usize;
        let row_in_line = row_in_line.min(self.line_rows(line_index).saturating_sub(1));
        (self.row_starts[line_index] + row_in_line, position.x)
    }

    /// Byte offset closest to `x` on the given visual row (clicks, Up/Down).
    fn offset_for_row_and_x(&self, row: usize, x: Pixels) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let row = row.min(self.total_rows.saturating_sub(1));
        let line_index = self
            .row_starts
            .partition_point(|&start| start <= row)
            .saturating_sub(1);
        let Some(line) = self.lines.get(line_index) else {
            return 0;
        };
        let local_row = row - self.row_starts[line_index];
        let y = (local_row as f32 + 0.5) * self.line_height;
        let index = match line.closest_index_for_position(point(x, y), self.line_height) {
            Ok(index) | Err(index) => index,
        };
        (self.line_starts[line_index] + index).min(self.content.len())
    }
}

fn build_runs(
    display: &str,
    font: &Font,
    color: Hsla,
    marked: Option<&Range<usize>>,
) -> Vec<TextRun> {
    let base = TextRun {
        len: display.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let marked = marked.filter(|range| {
        range.start < range.end
            && range.end <= display.len()
            && display.is_char_boundary(range.start)
            && display.is_char_boundary(range.end)
    });
    let Some(marked) = marked else {
        return vec![base];
    };
    [
        TextRun {
            len: marked.start,
            ..base.clone()
        },
        TextRun {
            len: marked.end - marked.start,
            underline: Some(UnderlineStyle {
                color: Some(color),
                thickness: px(1.0),
                wavy: false,
            }),
            ..base.clone()
        },
        TextRun {
            len: display.len() - marked.end,
            ..base
        },
    ]
    .into_iter()
    .filter(|run| run.len > 0)
    .collect()
}

fn shape_lines(
    window: &Window,
    display: &str,
    color: Hsla,
    marked: Option<&Range<usize>>,
    font: &Font,
    font_size: Pixels,
    wrap_width: Pixels,
) -> Vec<WrappedLine> {
    let runs = build_runs(display, font, color, marked);
    window
        .text_system()
        .shape_text(
            SharedString::from(display.to_string()),
            font_size,
            &runs,
            Some(wrap_width.max(px(1.))),
            None,
        )
        .map(|lines| lines.into_iter().collect())
        .unwrap_or_default()
}

/// Number of visual rows the text occupies at `wrap_width`, plus the
/// intrinsic (unwrapped) width when no wrap width is known yet.
fn measure_text_rows(
    window: &mut Window,
    display: &str,
    font: &Font,
    font_size: Pixels,
    wrap_width: Option<Pixels>,
) -> (usize, Pixels) {
    let runs = build_runs(display, font, hsla(0., 0., 0., 1.), None);
    let wrapped = wrap_width.map(|width| width.max(px(1.)));
    match window.text_system().shape_text(
        SharedString::from(display.to_string()),
        font_size,
        &runs,
        wrapped,
        None,
    ) {
        Ok(lines) => {
            let rows = lines
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum::<usize>()
                .max(1);
            let width = lines
                .iter()
                .map(|line| line.size(px(0.)).width)
                .fold(px(0.), |widest, width| widest.max(width));
            (rows, wrapped.unwrap_or(width))
        }
        Err(_) => (
            display.split('\n').count().max(1),
            wrapped.unwrap_or(px(0.)),
        ),
    }
}

/// Byte index where each visual row of a wrapped logical line starts.
fn wrap_row_starts(line: &WrappedLine) -> Vec<usize> {
    let mut starts = vec![0usize];
    for boundary in line.wrap_boundaries() {
        let index = line
            .runs()
            .get(boundary.run_ix)
            .and_then(|run| run.glyphs.get(boundary.glyph_ix))
            .map(|glyph| glyph.index)
            .unwrap_or(0);
        starts.push(index);
    }
    starts
}

fn collect_selection_quads(
    layout: &ContentLayout,
    selection: &Range<usize>,
    scroll_top: usize,
    out: &mut Vec<PaintQuad>,
) {
    let content_len = layout.content.len();
    let sel_start = selection.start.min(content_len);
    let sel_end = selection.end.min(content_len);
    if sel_start >= sel_end {
        return;
    }
    let bounds = layout.bounds;
    let line_height = layout.line_height;
    let wrap_width = layout.wrap_width;
    let line_count = layout.lines.len();

    for index in 0..line_count {
        let line = &layout.lines[index];
        let line_start = layout.line_starts[index];
        let line_len = line.len();
        let line_end = line_start + line_len;
        let has_newline = index + 1 < line_count;
        if sel_end <= line_start || sel_start > line_end {
            continue;
        }
        if sel_start == line_end && !has_newline {
            continue;
        }
        let covers_newline = has_newline && sel_end > line_end;
        let a = sel_start.clamp(line_start, line_end) - line_start;
        let b = sel_end.clamp(line_start, line_end) - line_start;

        let row_starts = wrap_row_starts(line);
        let row_count = row_starts.len();
        let unwrapped = &line.unwrapped_layout;
        let row_x: Vec<Pixels> = row_starts
            .iter()
            .map(|&start| unwrapped.x_for_index(start))
            .collect();
        let line_top_row = layout.row_starts[index];

        for row in 0..row_count {
            let r_start = row_starts[row];
            let r_end = if row + 1 < row_count {
                row_starts[row + 1]
            } else {
                line_len
            };
            let row_origin_x = row_x[row];
            let row_width = if row + 1 < row_count {
                (row_x[row + 1] - row_origin_x).max(px(0.))
            } else {
                (unwrapped.width - row_origin_x).max(px(0.))
            };
            let seg_start = a.max(r_start);
            let seg_end = b.min(r_end);
            let (mut x0, mut x1) = (None, None);
            if seg_start < seg_end {
                x0 = Some((unwrapped.x_for_index(seg_start) - row_origin_x).clamp(px(0.), row_width));
                x1 = Some((unwrapped.x_for_index(seg_end) - row_origin_x).clamp(px(0.), row_width));
            }
            if row + 1 == row_count && covers_newline {
                // The newline itself is invisible; highlight the rest of the
                // row so selected line breaks are still visible.
                let tail_start = x0.unwrap_or_else(|| {
                    (unwrapped.x_for_index(line_len) - row_origin_x).clamp(px(0.), row_width)
                });
                x0 = Some(tail_start);
                x1 = Some(wrap_width.max(tail_start));
            }
            let (Some(x0), Some(x1)) = (x0, x1) else {
                continue;
            };
            if x1 <= x0 {
                continue;
            }
            let top = bounds.top()
                + line_height * ((line_top_row + row) as f32 - scroll_top as f32)
                + px(2.);
            let height = (line_height - px(4.)).max(px(1.));
            out.push(fill(
                Bounds::new(point(bounds.left() + x0, top), size(x1 - x0, height)),
                rgba(SELECTION_COLOR),
            ));
        }
    }
}

impl Focusable for Textarea {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for Textarea {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        let start = clamp_offset(&self.content, range.start);
        let end = clamp_offset(&self.content, range.end.max(start));
        let range = start..end;
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        self.pending_scroll_to_cursor = true;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        self.replace_range(range, new_text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range| self.range_from_utf16(range))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let start = clamp_offset(&self.content, range.start);
        let end = clamp_offset(&self.content, range.end.max(start));
        self.content = self.content[..start].to_owned() + new_text + &self.content[end..];
        if new_text.is_empty() {
            self.marked_range = None;
        } else {
            self.marked_range = Some(start..start + new_text.len());
        }
        let insertion_start_utf16 = self.offset_to_utf16(start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        let cursor = new_selected_range_utf16
            .map(|selected| {
                let from = insertion_start_utf16 + selected.start.min(inserted_length_utf16);
                let to = insertion_start_utf16 + selected.end.min(inserted_length_utf16);
                self.offset_from_utf16(to.max(from))
            })
            .unwrap_or(start + new_text.len());
        let cursor = clamp_offset(&self.content, cursor);
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.pending_scroll_to_cursor = true;
        self.vertical_goal_x = None;
        window.notify_text_input_changed(&self.focus_handle);
        self.reset_blink(cx);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout.clone()?;
        let range = self.range_from_utf16(&range_utf16);
        let (row_start, x_start) = layout.cursor_row_x(range.start);
        let (row_end, x_end) = layout.cursor_row_x(range.end);
        let line_height = layout.line_height;
        let top = element_bounds.top()
            + line_height * (row_start as f32 - self.scroll_top as f32);
        let bottom = element_bounds.top()
            + line_height * (row_end as f32 + 1.0 - self.scroll_top as f32);
        let x_end = if row_end > row_start {
            layout.wrap_width
        } else {
            x_end
        };
        Some(Bounds::from_corners(
            point(element_bounds.left() + x_start, top),
            point(element_bounds.left() + x_end, bottom),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let layout = self.last_layout.as_ref()?;
        if layout.content != self.content {
            return None;
        }
        let line_height = layout.line_height.max(px(1.));
        let relative_y = point.y - layout.bounds.top() + line_height * self.scroll_top as f32;
        let row = if relative_y <= px(0.) {
            0
        } else {
            (relative_y / line_height) as usize
        };
        let row = row.min(layout.total_rows.saturating_sub(1));
        let offset = layout.offset_for_row_and_x(row, point.x - layout.bounds.left());
        Some(self.offset_to_utf16(offset))
    }
}

// ---------------------------------------------------------------------------
// Element
// ---------------------------------------------------------------------------

struct TextareaText {
    editor: Entity<Textarea>,
}

struct TextareaPrepaint {
    layout: Rc<ContentLayout>,
    scroll_top: usize,
    visible_rows: usize,
    selection: Vec<PaintQuad>,
    cursor: Option<PaintQuad>,
}

impl Element for TextareaText {
    type RequestLayoutState = ();
    type PrepaintState = TextareaPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let editor = self.editor.read(cx);
        let content = editor.content.clone();
        let placeholder = editor.placeholder.clone();
        let min_lines = editor.min_lines;
        let max_lines = editor.max_lines;
        let style = window.text_style();
        let font = style.font();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let display = if content.is_empty() {
            placeholder.to_string()
        } else {
            content
        };

        let mut layout_style = Style::default();
        layout_style.size.width = relative(1.).into();
        let layout_id = window.request_measured_layout(
            layout_style,
            move |known_dimensions, available_space, window, _cx| {
                let width = known_dimensions.width.or(match available_space.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let (rows, intrinsic_width) =
                    measure_text_rows(window, &display, &font, font_size, width);
                let visible = visible_line_count_for(rows, min_lines, max_lines);
                size(
                    width.unwrap_or(intrinsic_width),
                    line_height * visible as f32,
                )
            },
        );
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let style = window.text_style();
        let text_color = style.color;
        let font = style.font();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let wrap_width = bounds.size.width.max(px(1.));

        let (
            content,
            placeholder,
            selection,
            cursor_offset,
            cursor_visible,
            focused,
            marked,
            scroll_top,
            pending_scroll,
            min_lines,
            max_lines,
        ) = {
            let editor = self.editor.read(cx);
            (
                editor.content.clone(),
                editor.placeholder.clone(),
                editor.selected_range.clone(),
                editor.cursor_offset(),
                editor.cursor_visible,
                editor.focus_handle.is_focused(window),
                editor.marked_range.clone(),
                editor.scroll_top,
                editor.pending_scroll_to_cursor,
                editor.min_lines,
                editor.max_lines,
            )
        };

        let is_placeholder = content.is_empty();
        let display = if is_placeholder {
            placeholder.to_string()
        } else {
            content.clone()
        };
        let display_color = if is_placeholder {
            placeholder_color()
        } else {
            text_color
        };
        let lines = shape_lines(
            window,
            &display,
            display_color,
            if is_placeholder {
                None
            } else {
                marked.as_ref()
            },
            &font,
            font_size,
            wrap_width,
        );
        let layout = Rc::new(ContentLayout::new(
            content,
            lines,
            bounds,
            wrap_width,
            line_height,
            font,
            font_size,
            text_color,
        ));

        let total_rows = layout.total_rows;
        let visible_rows = visible_line_count_for(total_rows, min_lines, max_lines);
        let max_scroll = total_rows.saturating_sub(visible_rows);
        let mut scroll_top = scroll_top.min(max_scroll);
        if pending_scroll {
            let (cursor_row, _) = layout.cursor_row_x(cursor_offset);
            scroll_top = keep_cursor_line_visible(total_rows, visible_rows, cursor_row, scroll_top);
        }
        let scroll_top = scroll_top.min(max_scroll);

        let mut selection_quads = Vec::new();
        if !selection.is_empty() && !is_placeholder {
            collect_selection_quads(&layout, &selection, scroll_top, &mut selection_quads);
        }

        let cursor = if focused && cursor_visible && selection.is_empty() {
            let (row, x) = layout.cursor_row_x(cursor_offset);
            if row >= scroll_top && row < scroll_top + visible_rows {
                let top = bounds.top() + line_height * (row - scroll_top) as f32;
                Some(fill(
                    Bounds::new(point(bounds.left() + x, top), size(px(1.5), line_height)),
                    gpui::rgb(CARET_COLOR),
                ))
            } else {
                None
            }
        } else {
            None
        };

        self.editor.update(cx, |editor, _cx| {
            editor.last_layout = Some(layout.clone());
            editor.scroll_top = scroll_top;
            editor.pending_scroll_to_cursor = false;
        });

        TextareaPrepaint {
            layout,
            scroll_top,
            visible_rows,
            selection: selection_quads,
            cursor,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.editor.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );

        for quad in prepaint.selection.drain(..) {
            window.paint_quad(quad);
        }

        let layout = prepaint.layout.clone();
        let line_height = layout.line_height;
        let scroll_top = prepaint.scroll_top;
        let visible_end = scroll_top + prepaint.visible_rows;
        for (index, line) in layout.lines.iter().enumerate() {
            let row_start = layout.row_starts[index];
            let row_end = row_start + layout.line_rows(index);
            if row_end <= scroll_top || row_start >= visible_end {
                continue;
            }
            let origin = point(
                bounds.left(),
                bounds.top() + line_height * (row_start as f32 - scroll_top as f32),
            );
            let _ = line.paint(origin, line_height, gpui::TextAlign::Left, None, window, cx);
        }

        if let Some(cursor) = prepaint.cursor.take() {
            window.paint_quad(cursor);
        }
    }
}

impl Render for Textarea {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .w_full()
            .overflow_hidden()
            .key_context(self.key_context)
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_scroll(cx.listener(Self::scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_backward))
            .on_action(cx.listener(Self::delete_word_forward))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::select_page_up))
            .on_action(cx.listener(Self::select_page_down))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::document_start))
            .on_action(cx.listener(Self::document_end))
            .on_action(cx.listener(Self::select_document_start))
            .on_action(cx.listener(Self::select_document_end))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::newline))
            .child(TextareaText {
                editor: cx.entity(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_scrolls_long_content_and_clamps_at_edges() {
        // 12 lines with a 5-line viewport -> scroll_top can range 0..=7.
        let (top, accum) = apply_scroll_delta(12, 5, 0, 0.0, 3.0);
        assert_eq!(top, 3, "wheel down reveals lower lines");
        assert_eq!(accum, 0.0);
        let (top, accum) = apply_scroll_delta(12, 5, top, accum, 10.0);
        assert_eq!(top, 7, "clamped at the bottom");
        assert_eq!(accum, 0.0);
        let (top, accum) = apply_scroll_delta(12, 5, top, accum, -2.0);
        assert_eq!(top, 5, "wheel up returns toward the top");
        let (top, accum) = apply_scroll_delta(12, 5, top, accum, -100.0);
        assert_eq!(top, 0, "clamped at the top");
        assert_eq!(accum, 0.0);
    }

    #[test]
    fn fractional_wheel_deltas_accumulate_between_events() {
        let (top, accum) = apply_scroll_delta(20, 5, 0, 0.0, 0.6);
        assert_eq!(top, 0);
        assert!((accum - 0.6).abs() < 1e-6);
        let (top, accum) = apply_scroll_delta(20, 5, top, accum, 0.6);
        assert_eq!(top, 1);
        assert!((accum - 0.2).abs() < 1e-6);

        // Content that fits does not scroll at all.
        let (top, accum) = apply_scroll_delta(3, 5, 2, 0.5, 4.0);
        assert_eq!(top, 0);
        assert_eq!(accum, 0.0);
    }

    #[test]
    fn cursor_scrolls_into_view_and_viewport_reclamps() {
        // Typing at line 8 with a 5-line window keeps the caret visible.
        assert_eq!(keep_cursor_line_visible(10, 5, 8, 0), 4);
        // Moving the caret back above the viewport scrolls up to it.
        assert_eq!(keep_cursor_line_visible(10, 5, 2, 4), 2);
        // A line already inside the window leaves scroll_top untouched.
        assert_eq!(keep_cursor_line_visible(10, 5, 5, 4), 4);
        // After deleting lines, an old scroll offset clamps to the new max.
        assert_eq!(keep_cursor_line_visible(4, 5, 3, 7), 0);
        assert_eq!(visible_line_count_for(12, 1, 5), 5);
        assert_eq!(visible_line_count_for(3, 2, 5), 3);
    }

    #[test]
    fn horizontal_boundaries_skip_whole_graphemes() {
        let content = "a中e\u{301}b";
        assert_eq!(previous_boundary(content, content.len()), content.len() - 1);
        let after_a = next_boundary(content, 0);
        assert_eq!(&content[..after_a], "a");
        let after_zhong = next_boundary(content, after_a);
        assert_eq!(&content[after_a..after_zhong], "中");
        // "e" + combining accent is one grapheme cluster.
        let after_e = next_boundary(content, after_zhong);
        assert_eq!(&content[after_zhong..after_e], "e\u{301}");
        assert_eq!(previous_boundary(content, after_e), after_zhong);
        assert_eq!(previous_boundary(content, 0), 0);
        assert_eq!(next_boundary(content, content.len()), content.len());
    }

    #[test]
    fn line_bounds_find_logical_line_around_cursor() {
        let content = "first\nsecond line\nthird";
        assert_eq!(line_bounds(content, 0), (0, 5));
        assert_eq!(line_bounds(content, 5), (0, 5), "newline belongs to its line end");
        assert_eq!(line_bounds(content, 6), (6, 17));
        assert_eq!(line_bounds(content, 12), (6, 17));
        assert_eq!(line_bounds(content, 17), (6, 17));
        assert_eq!(line_bounds(content, content.len()), (18, 23));
    }

    #[test]
    fn word_boundaries_jump_over_words_and_punctuation() {
        let content = "hello world";
        assert_eq!(previous_word_boundary(content, 11), 6);
        assert_eq!(previous_word_boundary(content, 8), 6);
        assert_eq!(previous_word_boundary(content, 6), 0);
        assert_eq!(previous_word_boundary(content, 0), 0);
        assert_eq!(next_word_boundary(content, 0), 5);
        assert_eq!(next_word_boundary(content, 5), 11);
        assert_eq!(next_word_boundary(content, 11), 11);

        let punctuated = "foo, bar-baz!";
        assert_eq!(next_word_boundary(punctuated, 0), 3);
        assert_eq!(next_word_boundary(punctuated, 3), 8, "skip punctuation to the next word");
        assert_eq!(next_word_boundary(punctuated, 4), 8);
        assert_eq!(previous_word_boundary(punctuated, 13), 9);
        assert_eq!(previous_word_boundary(punctuated, 12), 9);
        assert_eq!(previous_word_boundary(punctuated, 8), 5);

        // Underscore counts as part of a word.
        let underscored = "foo bar_baz!";
        assert_eq!(next_word_boundary(underscored, 0), 3);
        assert_eq!(next_word_boundary(underscored, 3), 11);
        assert_eq!(previous_word_boundary(underscored, 12), 4);

        // CJK runs are treated as words too.
        let chinese = "换屏幕总成 abc";
        assert_eq!(next_word_boundary(chinese, 0), 15);
        assert_eq!(previous_word_boundary(chinese, 19), 16);
    }

    #[test]
    fn word_range_selects_word_or_single_punctuation() {
        let content = "hello world";
        assert_eq!(word_range_at(content, 0), 0..5);
        assert_eq!(word_range_at(content, 3), 0..5);
        assert_eq!(word_range_at(content, 8), 6..11);
        assert_eq!(word_range_at(content, content.len()), 6..11);

        let content = "foo, bar";
        assert_eq!(word_range_at(content, 3), 0..3, "edge of a word picks that word");
        assert_eq!(word_range_at(content, 4), 4..5, "a lone space selects itself");
        assert_eq!(word_range_at(content, 5), 5..8);
        assert_eq!(word_range_at(content, content.len()), 5..8);
        assert_eq!(word_range_at("", 0), 0..0);
    }

    #[test]
    fn extend_selection_flips_direction_when_caret_crosses_anchor() {
        assert_eq!(extend_selection(5..5, false, 8), (5..8, false));
        assert_eq!(extend_selection(5..5, false, 2), (2..5, true));
        // Active caret is now at the start; extending further keeps it there.
        assert_eq!(extend_selection(2..5, true, 0), (0..5, true));
        // Crossing back past the anchor flips again; the anchor (5) stays put.
        assert_eq!(extend_selection(2..5, true, 9), (5..9, false));
    }

    #[test]
    fn step_row_clamps_to_available_rows() {
        assert_eq!(step_row(3, -1, 10), 2);
        assert_eq!(step_row(0, -1, 10), 0);
        assert_eq!(step_row(8, 1, 10), 9);
        assert_eq!(step_row(9, 1, 10), 9);
        assert_eq!(step_row(2, 5, 10), 7);
        assert_eq!(step_row(2, -10, 10), 0);
        assert_eq!(step_row(0, 1, 0), 0);
    }

    #[test]
    fn clamp_offset_snaps_to_char_boundaries() {
        let content = "a中b";
        assert_eq!(clamp_offset(content, 99), content.len());
        assert_eq!(clamp_offset(content, 2), 1, "inside a multi-byte char snaps back");
        assert_eq!(clamp_offset(content, content.len()), content.len());
    }
}
