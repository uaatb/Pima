//! Pima — a small standalone desktop agent for watch repair quotes.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod app;
mod input;
mod textarea;
mod theme;

use gpui::{
    App, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size,
};
use gpui_platform_windows::WindowsPlatform;

use actions::{
    Backspace, Copy, Cut, Delete, DeleteWordBackward, DeleteWordForward, Dismiss, DocumentEnd,
    DocumentStart, Down, End, Enter, Home, Left, Newline, PageDown, PageUp, Paste, Right,
    SelectAll, SelectDocumentEnd, SelectDocumentStart, SelectDown, SelectEnd, SelectHome,
    SelectLeft, SelectPageDown, SelectPageUp, SelectRight, SelectUp, SelectWordLeft,
    SelectWordRight, Up, WordLeft, WordRight,
};
use app::MainView;

fn main() {
    let platform = std::rc::Rc::new(
        WindowsPlatform::new(false).expect("failed to initialize Windows platform"),
    );
    gpui::Application::with_platform(platform).run(|cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("backspace", Backspace, None),
            KeyBinding::new("delete", Delete, None),
            KeyBinding::new("ctrl-backspace", DeleteWordBackward, None),
            KeyBinding::new("ctrl-delete", DeleteWordForward, None),
            KeyBinding::new("left", Left, None),
            KeyBinding::new("right", Right, None),
            KeyBinding::new("up", Up, None),
            KeyBinding::new("down", Down, None),
            KeyBinding::new("shift-left", SelectLeft, None),
            KeyBinding::new("shift-right", SelectRight, None),
            KeyBinding::new("shift-up", SelectUp, None),
            KeyBinding::new("shift-down", SelectDown, None),
            KeyBinding::new("pageup", PageUp, None),
            KeyBinding::new("pagedown", PageDown, None),
            KeyBinding::new("shift-pageup", SelectPageUp, None),
            KeyBinding::new("shift-pagedown", SelectPageDown, None),
            KeyBinding::new("ctrl-left", WordLeft, None),
            KeyBinding::new("ctrl-right", WordRight, None),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, None),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, None),
            KeyBinding::new("ctrl-a", SelectAll, None),
            KeyBinding::new("ctrl-v", Paste, None),
            KeyBinding::new("ctrl-c", Copy, None),
            KeyBinding::new("ctrl-x", Cut, None),
            KeyBinding::new("home", Home, None),
            KeyBinding::new("end", End, None),
            KeyBinding::new("shift-home", SelectHome, None),
            KeyBinding::new("shift-end", SelectEnd, None),
            KeyBinding::new("ctrl-home", DocumentStart, None),
            KeyBinding::new("ctrl-end", DocumentEnd, None),
            KeyBinding::new("ctrl-shift-home", SelectDocumentStart, None),
            KeyBinding::new("ctrl-shift-end", SelectDocumentEnd, None),
            KeyBinding::new("enter", Enter, None),
            KeyBinding::new("shift-enter", Newline, None),
            KeyBinding::new("escape", Dismiss, None),
        ]);

        let bounds = Bounds::centered(None, size(px(1400.), px(860.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Pima".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(1060.), px(680.))),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| MainView::new(window, cx)),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
