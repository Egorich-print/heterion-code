//! One-line GPUI text field. Clipboard line breaks are kept in the submitted text.
use std::ops::Range;

use crate::theme;
use gpui::{
    App, Bounds, ClipboardItem, ContentMask, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, GlobalElementId, InspectorElementId, KeyBinding, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, ShapedLine, SharedString, Style,
    TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill, point, prelude::*, px,
    relative, size,
};

actions!(
    prompt,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy
    ]
);

const MAX_BYTES: usize = 64 * 1024;

pub(crate) fn bind_keys(cx: &mut App) {
    let primary = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    let at = Some("Prompt");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, at),
        KeyBinding::new("delete", Delete, at),
        KeyBinding::new("left", Left, at),
        KeyBinding::new("right", Right, at),
        KeyBinding::new("shift-left", SelectLeft, at),
        KeyBinding::new("shift-right", SelectRight, at),
        KeyBinding::new("home", Home, at),
        KeyBinding::new("end", End, at),
        KeyBinding::new(&format!("{primary}-a"), SelectAll, at),
        KeyBinding::new(&format!("{primary}-v"), Paste, at),
        KeyBinding::new(&format!("{primary}-x"), Cut, at),
        KeyBinding::new(&format!("{primary}-c"), Copy, at),
    ]);
}

pub(crate) struct Prompt {
    pub(crate) focus: FocusHandle,
    pub(crate) text: String,
    pub(crate) marked: Option<Range<usize>>,
    anchor: usize,
    cursor: usize,
    layout: Option<Geometry>,
    shift: Pixels,
    dragging: bool,
    full: bool,
}

impl Prompt {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            marked: None,
            anchor: 0,
            cursor: 0,
            layout: None,
            shift: px(0.),
            dragging: false,
            full: false,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.marked = None;
        self.anchor = 0;
        self.cursor = 0;
        self.layout = None;
        self.shift = px(0.);
        self.full = false;
    }

    pub(crate) fn set_text(&mut self, text: &str) {
        let mut end = text.len().min(64 * 1024);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.text.clear();
        self.text.push_str(&text[..end]);
        self.marked = None;
        self.anchor = end;
        self.cursor = end;
        self.layout = None;
        self.shift = px(0.);
        self.full = false;
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    // ponytail: move over UTF-8 scalar values; use grapheme segmentation if needed.
    fn adjacent(&self, left: bool) -> usize {
        if left {
            self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i)
        } else {
            self.cursor
                + self.text[self.cursor..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8)
        }
    }

    fn move_to(&mut self, index: usize, extend: bool, cx: &mut Context<Self>) {
        self.cursor = index;
        if !extend {
            self.anchor = index;
        }
        cx.notify();
    }

    fn arrow(&mut self, left: bool, extend: bool, cx: &mut Context<Self>) {
        let range = self.selection();
        let index = if extend || range.is_empty() {
            self.adjacent(left)
        } else if left {
            range.start
        } else {
            range.end
        };
        self.move_to(index, extend, cx);
    }

    fn delete(&mut self, left: bool, cx: &mut Context<Self>) {
        let mut range = self.selection();
        if range.is_empty() {
            let adjacent = self.adjacent(left);
            range = adjacent.min(self.cursor)..adjacent.max(self.cursor);
        }
        self.replace(range, "", None, cx);
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        let selected = &self.text[self.selection()];
        if selected.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(selected.to_owned()));
        true
    }

    fn replace(
        &mut self,
        range: Range<usize>,
        text: &str,
        composition: Option<Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        if text.len() > MAX_BYTES - (self.text.len() - range.len()) {
            self.full = true;
            cx.notify();
            return;
        }
        let start = range.start;
        self.text.replace_range(range, text);
        let end = start + text.len();
        let selected = composition.as_ref().map(|r| byte_range(text, r));
        self.marked = composition.and((start != end).then_some(start..end));
        self.anchor = selected.as_ref().map_or(end, |r| start + r.start);
        self.cursor = selected.map_or(end, |r| start + r.end);
        self.layout = None;
        self.full = false;
        cx.notify();
    }

    fn replacement(&self, requested: Option<Range<usize>>) -> Range<usize> {
        requested
            .map(|r| byte_range(&self.text, &r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection())
    }

    fn index_at(&self, x: Pixels) -> usize {
        self.layout.as_ref().map_or(self.cursor, |layout| {
            self.text
                .floor_char_boundary(layout.line.closest_index_for_x(x - layout.origin.x))
        })
    }
}

fn byte_offset(text: &str, utf16: usize) -> usize {
    let mut remaining = utf16;
    for (byte, ch) in text.char_indices() {
        if remaining == 0 {
            return byte;
        }
        remaining = remaining.saturating_sub(ch.len_utf16());
    }
    text.len()
}

fn byte_range(text: &str, utf16: &Range<usize>) -> Range<usize> {
    byte_offset(text, utf16.start)..byte_offset(text, utf16.end.max(utf16.start))
}

fn utf16_range(text: &str, bytes: Range<usize>) -> Range<usize> {
    let start = text[..bytes.start].encode_utf16().count();
    start..start + text[bytes].encode_utf16().count()
}

impl EntityInputHandler for Prompt {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = byte_range(&self.text, &range);
        *actual = Some(utf16_range(&self.text, bytes.clone()));
        Some(self.text[bytes].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: utf16_range(&self.text, self.selection()),
            reversed: self.cursor < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|r| utf16_range(&self.text, r))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(self.replacement(range), text, None, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = text.encode_utf16().count();
        self.replace(
            self.replacement(range),
            text,
            Some(selection.unwrap_or(end..end)),
            cx,
        );
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let bytes = byte_range(&self.text, &range);
        Some(layout.range_bounds(bytes, bounds))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        layout.bounds.localize(&position)?;
        Some(
            self.text[..self.index_at(position.x)]
                .encode_utf16()
                .count(),
        )
    }
}

impl Render for Prompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        div()
            .key_context("Prompt")
            .track_focus(&self.focus)
            .tab_index(0)
            .w_full()
            .min_w_0()
            .on_action(cx.listener(|this, _: &Left, _, cx| this.arrow(true, false, cx)))
            .on_action(cx.listener(|this, _: &Right, _, cx| this.arrow(false, false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.arrow(true, true, cx)))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.arrow(false, true, cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.move_to(0, false, cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.move_to(this.text.len(), false, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.anchor = 0;
                this.move_to(this.text.len(), true, cx);
            }))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.delete(true, cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.delete(false, cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                this.copy(cx);
            }))
            .on_action(cx.listener(|this, _: &Cut, _, cx| {
                if this.copy(cx) {
                    this.delete(true, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Paste, window, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    this.replace_text_in_range(None, &text, window, cx);
                }
            }))
            .child(
                div()
                    .w_full()
                    .min_h(px(42.))
                    .px_3()
                    .py_2()
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(if focused {
                        theme::paper()
                    } else {
                        theme::control()
                    })
                    .bg(theme::raised())
                    .text_color(theme::paper())
                    .cursor(CursorStyle::IBeam)
                    .line_height(px(22.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus);
                            this.dragging = true;
                            this.move_to(this.index_at(ev.position.x), ev.modifiers.shift, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        if this.dragging {
                            this.move_to(this.index_at(ev.position.x), true, cx);
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.dragging = false),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.dragging = false),
                    )
                    .child(Field(cx.entity())),
            )
            .when(self.full, |row| {
                row.child(
                    div()
                        .text_xs()
                        .text_color(theme::limit())
                        .child("Изменение не внесено: лимит сообщения — 64 КиБ."),
                )
            })
    }
}

struct Field(Entity<Prompt>);

struct Geometry {
    line: ShapedLine,
    origin: Point<Pixels>,
    bounds: Bounds<Pixels>,
}

impl Geometry {
    fn range_bounds(&self, range: Range<usize>, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        let a = self.origin.x + self.line.x_for_index(range.start);
        let b = self.origin.x + self.line.x_for_index(range.end);
        Bounds::from_corners(
            point(a.min(b), bounds.top()),
            point(a.max(b), bounds.bottom()),
        )
    }
}

impl IntoElement for Field {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for Field {
    type RequestLayoutState = ();
    type PrepaintState = Option<Geometry>;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.0.read(cx);
        let style = window.text_style();
        let placeholder = input.text.is_empty();
        let display: SharedString = if placeholder {
            "Введите сообщение или вставьте из буфера…".into()
        } else {
            // Space is one byte too, so ShapedLine indices still refer to the real text.
            input.text.replace(['\n', '\r', '\t'], " ").into()
        };
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color: if placeholder {
                theme::control()
            } else {
                style.color
            },
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(r) = &input.marked {
            [
                TextRun {
                    len: r.start,
                    ..run.clone()
                },
                TextRun {
                    len: r.len(),
                    underline: Some(UnderlineStyle {
                        color: None,
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display.len() - r.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };
        let line = window.text_system().shape_line(
            display,
            style.font_size.to_pixels(window.rem_size()),
            &runs,
            None,
        );
        let width = (bounds.size.width - px(10.)).max(px(0.));
        let caret = line.x_for_index(input.cursor);
        let shift = input
            .shift
            .max(caret - width)
            .min(caret)
            .clamp(px(0.), (line.width - width).max(px(0.)));
        Some(Geometry {
            line,
            origin: point(bounds.left() + px(4.) - shift, bounds.top()),
            bounds,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        layout: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(layout) = layout.take() else {
            return;
        };
        let input = self.0.read(cx);
        let focus = input.focus.clone();
        let cursor = input.cursor;
        let range = input.selection();
        let focused = focus.is_focused(window);
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if focused && !range.is_empty() {
                window.paint_quad(fill(
                    layout.range_bounds(range.clone(), bounds),
                    theme::accent_faint(),
                ));
            }
            let _ = layout
                .line
                .paint(layout.origin, window.line_height(), window, cx);
            if focused && range.is_empty() {
                let x = layout.origin.x + layout.line.x_for_index(cursor);
                window.paint_quad(fill(
                    Bounds::new(point(x, bounds.top()), size(px(1.), bounds.size.height)),
                    theme::signal(),
                ));
            }
        });
        self.0.update(cx, |input, _| {
            input.shift = (bounds.left() + px(4.)) - layout.origin.x;
            input.layout = Some(layout);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_ime_ranges_without_splitting_utf8_or_surrogates() {
        let text = "я🦀!";
        assert_eq!(byte_range(text, &(1..3)), 2..6);
        assert_eq!(byte_range(text, &(2..3)), 6..6);
        assert_eq!(utf16_range(text, 2..6), 1..3);
    }
}
