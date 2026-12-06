//! hc-gpui — единственный фронт проекта. Знает только `Op`/`Event`.
//!
//! Требование владельца (2026-12-06): терминального фронта нет; приложение должно быть
//! настолько же лёгким, насколько была бы TUI-версия. Поэтому здесь нет ни веб-слоя,
//! ни второго рантайма — только gpui и std.

mod sleep_inhibitor;

use gpui::{
    App, Application, Bounds, ClickEvent, Context, IntoElement, Render, Window, WindowBounds,
    WindowOptions, div, point, px, size, prelude::*,
};
use hc_core::{EchoProvider, run_turn};
use hc_protocol::{Event, FinishReason, Op};
use sleep_inhibitor::SleepInhibitor;
use std::sync::mpsc::channel;

struct HarnessView {
    lines: Vec<String>,
    finished: Option<FinishReason>,
    /// Кофейная чашка: ингибитор сна с уборкой процесса.
    coffee: SleepInhibitor,
}

fn one_turn() -> (Vec<String>, FinishReason) {
    let (_op_tx, op_rx) = channel::<Op>();
    let (ev_tx, ev_rx) = channel::<Event>();
    let mut provider = EchoProvider::default();

    let reason = run_turn(1, "привет", &mut provider, &op_rx, &ev_tx);
    drop(ev_tx);

    let mut lines = Vec::new();
    for ev in ev_rx.iter() {
        lines.push(match ev {
            Event::TurnStarted { turn } => format!("ход {turn} начат"),
            Event::Token { text } => format!("токен: {text:?}"),
            Event::ToolCall { name, .. } => format!("инструмент: {name}"),
            Event::ToolDenied { reason, .. } => format!("отказ: {reason}"),
            Event::ToolResult { ok, .. } => format!("результат: ok={ok}"),
            Event::TurnFinished { reason, .. } => format!("ход завершён: {reason:?}"),
            Event::Error { message } => format!("ошибка: {message}"),
        });
    }
    (lines, reason)
}

impl HarnessView {
    fn new() -> Self {
        let (lines, reason) = one_turn();
        Self { lines, finished: Some(reason), coffee: SleepInhibitor::new() }
    }
}

impl Render for HarnessView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let coffee_on = self.coffee.is_active();
        let chip_bg = if coffee_on { gpui::rgb(0x1f7a3d) } else { gpui::rgb(0xe4e4e4) };
        let chip_fg = if coffee_on { gpui::rgb(0xffffff) } else { gpui::rgb(0x333333) };
        let coffee_note = self.coffee.note().to_string();
        let coffee_label = if coffee_on { "☕ включена" } else { "☕ выключена" };

        let coffee_chip = div()
            .id("coffee-chip")
            .px_3()
            .py_1()
            .rounded(px(6.0))
            .bg(chip_bg)
            .text_color(chip_fg)
            .cursor_pointer()
            .child(coffee_label)
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                this.coffee.toggle();
                cx.notify();
            }));

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(div().text_xl().child("heterion-code"))
            .child(coffee_chip)
            .child(div().text_sm().text_color(gpui::rgb(0x666666)).child(coffee_note));

        let mut root = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .size_full()
            .bg(gpui::rgb(0xfafafa))
            .text_color(gpui::rgb(0x111111))
            .child(header)
            .child(div().text_sm().child("поток событий одного хода:"));

        for line in &self.lines {
            root = root.child(div().text_sm().child(line.clone()));
        }
        root
    }
}

fn main() -> anyhow::Result<()> {
    // Фиксированные размер и позиция: окно должно быть предсказуемым и для скриншота,
    // и для замеров. Позиция кратна привычной сетке, чтобы снимать областью без
    // разрешения на запись экрана через id окна.
    let bounds = Bounds {
        origin: point(px(80.0), px(80.0)),
        size: size(px(900.0), px(560.0)),
    };
    Application::new().run(move |cx: &mut App| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: true,
                ..Default::default()
            },
            |_window, cx| cx.new(|_cx| HarnessView::new()),
        )
        .expect("окно должно открыться");
        cx.activate(true);
    });
    Ok(())
}
