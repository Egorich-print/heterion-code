//! GPUI front end: one window and one Op/Event session.
mod prompt;
mod sleep_inhibitor;
#[cfg(feature = "window-smoke")]
mod smoke;
mod theme;

use std::{
    collections::VecDeque,
    io::{Write, stderr},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use async_channel::{Receiver, TrySendError};
use gpui::{
    AnyWindowHandle, App, Application, Bounds, ClickEvent, Div, Entity, FontWeight, Hsla,
    KeyBinding, ScrollHandle, SharedString, Stateful, Task, TitlebarOptions, Window, WindowBounds,
    WindowOptions, actions, div, point, prelude::*, px, size,
};
use hc_core::{Config, Session};
use hc_protocol::{Event, FinishReason, Op};
use prompt::Prompt;
use sleep_inhibitor::SleepInhibitor;

const MAX_ROWS: usize = 80;
const MAX_ROW_BYTES: usize = 16 * 1024;
const MAX_APPROVAL_BYTES: usize = 32 * 1024;

actions!(
    harness,
    [Submit, Cancel, NextControl, PreviousControl, Quit]
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    Submitted,
    Running,
    Ask,
    Cancelling,
    Finished(FinishReason),
    Offline,
    Closing,
}

impl Phase {
    fn active(self) -> bool {
        matches!(
            self,
            Self::Submitted | Self::Running | Self::Ask | Self::Cancelling
        )
    }

    fn status(self) -> (&'static str, &'static str) {
        match self {
            Self::Ready => ("ready", "Готово к отправке"),
            Self::Submitted => ("submitted", "Запрос передан"),
            Self::Running => ("running", "Выполняется"),
            Self::Ask => ("approval_requested", "Нужно ваше решение"),
            Self::Cancelling => ("cancel_requested", "Отмена…"),
            Self::Finished(FinishReason::Done) => ("done", "Ответ готов"),
            Self::Finished(FinishReason::Cancelled) => ("cancelled", "Ход отменён"),
            Self::Finished(FinishReason::Budget) => ("budget", "Достигнут лимит хода"),
            Self::Finished(FinishReason::Failed) => ("failed", "Ход завершился ошибкой"),
            Self::Offline => ("offline", "Исполнитель недоступен"),
            Self::Closing => ("closing", "Освобождаем ресурсы…"),
        }
    }

    fn tone(self) -> Hsla {
        match self {
            Self::Ready => theme::muted(),
            Self::Submitted | Self::Running | Self::Closing => theme::pending(),
            Self::Ask | Self::Cancelling => theme::limit(),
            Self::Finished(FinishReason::Done) => theme::signal(),
            Self::Finished(FinishReason::Cancelled | FinishReason::Budget) => theme::limit(),
            Self::Finished(FinishReason::Failed) | Self::Offline => theme::failure(),
        }
    }
}

fn metric(enabled: bool, tag: &'static str) {
    if enabled {
        let _ = writeln!(stderr().lock(), "hc_metrics status={tag}");
    }
}

struct Approval {
    id: u64,
    title: String,
    args: String,
    complete: bool,
}

impl Approval {
    fn new(id: u64, name: String, args: serde_json::Value) -> Self {
        let action = match name.as_str() {
            "read_file" => "Прочитать файл",
            "write_file" => "Записать или перезаписать файл",
            "search" => "Искать в рабочем каталоге",
            "shell" => "Запустить локальную программу",
            _ => "Вызвать инструмент",
        };
        let (name, name_cut) = approval_preview(&name, 256);
        let (args, args_cut) = approval_preview(&args.to_string(), MAX_APPROVAL_BYTES);
        Self {
            id,
            title: format!("{action} · {name} #{id}"),
            args,
            complete: !name_cut && !args_cut,
        }
    }
}

// Keep Unicode controls in model-supplied approval text from changing visual order.
fn approval_preview(text: &str, max: usize) -> (String, bool) {
    let mut visible = String::new();
    for ch in text.chars() {
        let hidden = ch.is_control()
            || matches!(ch,
                '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}'
            );
        let before = visible.len();
        if hidden {
            visible.extend(ch.escape_unicode());
        } else {
            visible.push(ch);
        }
        if visible.len() > max {
            visible.truncate(before);
            visible.push('…');
            return (visible, true);
        }
    }
    (visible, false)
}

#[derive(PartialEq, Eq)]
enum Role {
    User,
    Assistant,
    Activity,
    Error,
}

struct Row {
    role: Role,
    text: String,
    clipped: bool,
    display: Option<SharedString>,
}

impl Row {
    fn append(&mut self, text: &str) {
        if self.clipped || text.is_empty() {
            return;
        }
        self.display = None;
        let left = MAX_ROW_BYTES - self.text.len();
        if text.len() > left {
            self.text.push_str(&text[..text.floor_char_boundary(left)]);
            self.text.push_str("… [сокращено]");
            self.clipped = true;
        } else {
            self.text.push_str(text);
        }
    }

    fn render(&mut self) -> Div {
        let (tag, kind_tag, bar, surface, label_color, mono) = match self.role {
            Role::User => (
                "ВЫ",
                "ЗАПРОС",
                theme::accent(),
                theme::raised(),
                theme::paper(),
                false,
            ),
            Role::Assistant => (
                "АССИСТЕНТ",
                "ОТВЕТ",
                theme::paper(),
                theme::bg(),
                theme::muted(),
                false,
            ),
            Role::Activity => (
                "ИНСТРУМЕНТ",
                "TOOL",
                theme::control(),
                theme::raised(),
                theme::muted(),
                true,
            ),
            Role::Error => (
                "ОШИБКА",
                "ERROR",
                theme::failure(),
                theme::bad_faint(),
                theme::failure(),
                false,
            ),
        };
        let display = self.display.get_or_insert_with(|| self.text.clone().into());
        let body = div()
            .mt_1()
            .whitespace_normal()
            .when(mono, |body| {
                body.font_family(theme::MONO_FAMILY)
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme::muted())
            })
            .when(!mono, |body| {
                body.text_sm()
                    .line_height(px(21.))
                    .text_color(theme::paper())
            });
        div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .relative()
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(theme::rule())
            .bg(surface)
            .pl_4()
            .pr_3()
            .when(mono, |row| row.py_2())
            .when(!mono, |row| row.py_3())
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(2.))
                    .bg(bar),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .font_family(theme::MONO_FAMILY)
                    .text_size(px(10.))
                    .line_height(px(14.))
                    .text_color(label_color)
                    .child(tag)
                    .child(div().text_color(theme::control()).child(kind_tag)),
            )
            .child(body.child(display.clone()))
    }
}

#[derive(Clone)]
struct SessionMeta {
    model: String,
    endpoint: String,
    root: String,
}

struct HarnessView {
    prompt: Entity<Prompt>,
    session: Option<Session>,
    meta: SessionMeta,
    events: Option<Task<()>>,
    cleanup: Option<Receiver<()>>,
    phase: Phase,
    last_call: Option<Approval>,
    pending: Option<Approval>,
    rows: VecDeque<Row>,
    evicted: bool,
    saw_token: bool,
    scroll: ScrollHandle,
    notice: Option<&'static str>,
    coffee: Arc<Mutex<Option<SleepInhibitor>>>,
    coffee_on: bool,
    coffee_pending: bool,
    coffee_note: String,
    metrics: bool,
    #[cfg(feature = "window-smoke")]
    smoke_step: Option<u8>,
    first_frame: Option<Instant>,
}

impl HarnessView {
    fn new(
        prompt: Entity<Prompt>,
        session: Result<Session, String>,
        first_frame: Option<Instant>,
        meta: SessionMeta,
    ) -> Self {
        let (session, error) = match session {
            Ok(session) => (Some(session), None),
            Err(error) => (None, Some(error)),
        };
        let mut this = Self {
            prompt,
            session,
            meta,
            events: None,
            cleanup: None,
            phase: Phase::Ready,
            last_call: None,
            pending: None,
            rows: VecDeque::new(),
            evicted: false,
            saw_token: false,
            scroll: ScrollHandle::new(),
            notice: None,
            coffee: Arc::new(Mutex::new(Some(SleepInhibitor::new()))),
            coffee_on: false,
            coffee_pending: false,
            #[cfg(feature = "window-smoke")]
            smoke_step: smoke::enabled().then_some(0),
            coffee_note: "Сон разрешён".into(),
            metrics: first_frame.is_some(),
            first_frame,
        };
        if let Some(error) = error {
            this.push(Role::Error, &error);
            this.set_phase(Phase::Offline);
        } else {
            metric(this.metrics, "ready");
        }
        this
    }

    fn listen(&mut self, cx: &Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let events = session.events.clone();
        let executor = cx.background_executor().clone();
        self.events = Some(cx.spawn(async move |this, cx| {
            let mut batch = Vec::with_capacity(64);
            while let Ok(event) = events.recv().await {
                batch.push(event);
                // Bound both redraw rate and work in a UI slice, even on a flooded channel.
                executor.timer(Duration::from_millis(16)).await;
                for _ in 1..64 {
                    let Ok(event) = events.try_recv() else {
                        break;
                    };
                    batch.push(event);
                }
                if this
                    .update(cx, |view, cx| {
                        let follow =
                            view.scroll.offset().y + view.scroll.max_offset().height <= px(24.);
                        for event in batch.drain(..) {
                            view.apply(event, cx);
                        }
                        if follow {
                            view.scroll.scroll_to_bottom();
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            this.update(cx, |view, cx| {
                view.offline();
                cx.notify();
            })
            .ok();
        }));
    }

    fn set_phase(&mut self, phase: Phase) {
        if self.phase != phase {
            self.phase = phase;
            metric(self.metrics, phase.status().0);
        }
    }

    fn push(&mut self, role: Role, text: &str) {
        if self.rows.len() == MAX_ROWS {
            self.rows.pop_front();
            self.evicted = true;
        }
        let mut row = Row {
            role,
            text: String::new(),
            clipped: false,
            display: None,
        };
        row.append(text);
        self.rows.push_back(row);
    }

    fn offline(&mut self) {
        self.pending = None;
        self.last_call = None;
        self.notice = None;
        self.set_phase(Phase::Offline);
    }

    fn send(&mut self, op: Op) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        match session.ops.try_send(op) {
            Ok(()) => {
                self.notice = None;
                true
            }
            Err(TrySendError::Full(_)) => {
                self.notice = Some("Очередь исполнителя заполнена. Повторите действие.");
                false
            }
            Err(TrySendError::Closed(_)) => {
                self.offline();
                false
            }
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Ready | Phase::Finished(_)) {
            return;
        }
        let prompt = self.prompt.read(cx);
        if prompt.marked.is_some() || prompt.text.trim().is_empty() {
            return;
        }
        let text = prompt.text.clone();
        if self.send(Op::Submit { text: text.clone() }) {
            self.saw_token = false;
            self.push(Role::User, &text);
            self.scroll.scroll_to_bottom();
            self.set_phase(Phase::Submitted);
            self.prompt.update(cx, |prompt, cx| {
                prompt.clear();
                cx.notify();
            });
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.phase.active() || self.phase == Phase::Cancelling {
            return;
        }
        if self.send(Op::Cancel) {
            self.pending = None;
            self.last_call = None;
            self.set_phase(Phase::Cancelling);
        }
        cx.notify();
    }

    fn decide(&mut self, id: u64, allow: bool, cx: &mut Context<Self>) {
        if self.phase != Phase::Ask
            || !self
                .pending
                .as_ref()
                .is_some_and(|ask| ask.id == id && (!allow || ask.complete))
        {
            return;
        }
        if self.send(Op::Approve { call_id: id, allow }) {
            self.pending = None;
            metric(self.metrics, if allow { "approved" } else { "denied" });
            self.set_phase(Phase::Running);
        }
        cx.notify();
    }

    fn apply(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Error { message } => self.push(Role::Error, &message),
            _ if !self.phase.active() => {}
            Event::TurnStarted { .. } if self.phase == Phase::Submitted => {
                self.set_phase(Phase::Running)
            }
            Event::Token { text } if !text.is_empty() => {
                if !self.saw_token {
                    self.saw_token = true;
                    metric(self.metrics, "first_token");
                }
                if let Some(row) = self
                    .rows
                    .back_mut()
                    .filter(|row| row.role == Role::Assistant)
                {
                    row.append(&text);
                } else {
                    self.push(Role::Assistant, &text);
                }
            }
            Event::ToolCall {
                call_id,
                name,
                args,
            } => {
                let call = Approval::new(call_id, name, args);
                self.push(Role::Activity, &call.title);
                self.last_call = Some(call);
            }
            Event::ApprovalRequested { call_id } if self.phase != Phase::Cancelling => {
                // An unmatched call may be denied, but can never be approved.
                self.pending = Some(
                    self.last_call
                        .take()
                        .filter(|call| call.id == call_id)
                        .unwrap_or_else(|| Approval {
                            id: call_id,
                            title: format!("Неизвестный вызов #{call_id}"),
                            args: "Нет данных о запрошенном действии.".into(),
                            complete: false,
                        }),
                );
                self.set_phase(Phase::Ask);
                self.scroll.scroll_to_bottom();
                let executor = cx.background_executor().clone();
                cx.spawn(async move |this, cx| {
                    executor.timer(Duration::from_millis(32)).await;
                    let _ = this.update(cx, |view, _| view.scroll.scroll_to_bottom());
                })
                .detach();
            }
            Event::ToolDenied {
                call_id,
                reason,
                hint,
            } => {
                self.last_call = None;
                self.push(
                    Role::Activity,
                    &format!("#{call_id} · Отклонено: {reason}\n{hint}"),
                );
            }
            Event::ToolResult {
                call_id,
                ok,
                preview,
            } => {
                self.last_call = None;
                let status = if ok {
                    "Выполнено"
                } else {
                    "Не удалось выполнить"
                };
                self.push(Role::Activity, &format!("#{call_id} · {status}\n{preview}"));
            }
            Event::TurnFinished { reason, .. } => {
                self.last_call = None;
                self.pending = None;
                self.notice = None;
                self.set_phase(Phase::Finished(reason));
            }
            _ => {}
        }
    }

    fn toggle_coffee(&mut self, cx: &mut Context<Self>) {
        if self.coffee_pending || self.phase == Phase::Closing {
            return;
        }
        self.coffee_pending = true;
        let coffee = self.coffee.clone();
        let work = cx.background_executor().spawn(async move {
            let mut coffee = coffee.lock().unwrap_or_else(PoisonError::into_inner);
            coffee
                .as_mut()
                .map(|inhibitor| (inhibitor.toggle(), inhibitor.note().to_owned()))
        });
        cx.spawn(async move |this, cx| {
            if let Some((on, note)) = work.await {
                this.update(cx, |view, cx| {
                    view.coffee_pending = false;
                    view.coffee_on = on;
                    view.coffee_note = note;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    fn cleanup(&mut self, cx: &App) -> Receiver<()> {
        if let Some(done) = &self.cleanup {
            return done.clone();
        }
        self.set_phase(Phase::Closing);
        self.last_call = None;
        self.pending = None;
        self.notice = None;
        let worker = self.session.take().map(|session| {
            // Wake the worker even if it's blocked on a full event channel.
            session.ops.close();
            session.events.close();
            session.worker
        });
        drop(self.events.take());
        let coffee = self.coffee.clone();
        let (done, completion) = async_channel::bounded::<()>(1);
        let metrics = self.metrics;
        cx.background_executor()
            .spawn(async move {
                let inhibitor = coffee.lock().unwrap_or_else(PoisonError::into_inner).take();
                drop(inhibitor);
                if let Some(worker) = worker {
                    let _ = worker.join();
                }
                metric(metrics, "closed");
                done.close();
            })
            .detach();
        self.cleanup = Some(completion.clone());
        completion
    }

    fn close(&mut self, window: AnyWindowHandle, cx: &mut Context<Self>) {
        if self.phase == Phase::Closing {
            return;
        }
        let done = self.cleanup(cx);
        cx.spawn(async move |_, cx| {
            let _ = done.recv().await;
            let _ = window.update(cx, |_, window, _| window.remove_window());
            let _ = cx.update(|app| app.quit());
        })
        .detach();
        cx.notify();
    }

    fn approval(&self, ask: &Approval, cx: &Context<Self>) -> impl IntoElement {
        let id = ask.id;
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_3()
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(theme::limit())
            .bg(theme::raised())
            .p_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .font_family(theme::MONO_FAMILY)
                    .text_size(px(11.))
                    .text_color(theme::limit())
                    .child("РАЗРЕШЕНИЕ · ОДИН ВЫЗОВ")
                    .child(div().text_color(theme::muted()).child(format!("#{id}"))),
            )
            .child(
                div()
                    .text_size(px(15.))
                    .line_height(px(21.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::paper())
                    .child(ask.title.clone()),
            )
            .child(
                div()
                    .id(("approval-args", id))
                    .w_full()
                    .min_w_0()
                    .max_h(px(120.))
                    .overflow_scroll()
                    .rounded(px(theme::RADIUS))
                    .border_1()
                    .border_color(theme::rule())
                    .bg(theme::bg())
                    .p_3()
                    .font_family(theme::MONO_FAMILY)
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(theme::paper())
                    .child(ask.args.clone()),
            )
            .when(!ask.complete, |panel| {
                panel.child(div().text_xs().text_color(theme::limit()).child(
                    "Аргументы неполны. Для безопасности этот вызов можно только отклонить.",
                ))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            ("deny", id),
                            "Отказать",
                            self.phase == Phase::Ask,
                            ButtonKind::Danger,
                        )
                        .on_click(cx.listener(
                            move |view, _: &ClickEvent, _, cx| view.decide(id, false, cx),
                        )),
                    )
                    .child(
                        button(
                            ("allow", id),
                            "Разрешить один раз",
                            self.phase == Phase::Ask && ask.complete,
                            ButtonKind::Primary,
                        )
                        .on_click(
                            cx.listener(move |view, _: &ClickEvent, _, cx| {
                                view.decide(id, true, cx)
                            }),
                        ),
                    ),
            )
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let stream_entity = cx.entity();
        let focus_entity = cx.entity();
        let bottom_entity = cx.entity();
        let quit_entity = cx.entity();
        div()
            .flex()
            .flex_col()
            .w(px(theme::SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(theme::bg())
            .border_r_1()
            .border_color(theme::rule())
            .px_2()
            .py_3()
            .child(div().px_2().pb_4().child(brand()))
            .child(group_label("Работа"))
            .child(nav_item(
                "nav-stream",
                "stream",
                "Поток задачи",
                true,
                move |window, cx| {
                    stream_entity.update(cx, |view, cx| {
                        view.scroll.scroll_to_bottom();
                        let focus = view.prompt.read(cx).focus.clone();
                        window.focus(&focus);
                        cx.notify();
                    });
                },
            ))
            .child(nav_item(
                "nav-focus",
                "focus",
                "К полю ввода",
                false,
                move |window, cx| {
                    focus_entity.update(cx, |view, cx| {
                        let focus = view.prompt.read(cx).focus.clone();
                        window.focus(&focus);
                        cx.notify();
                    });
                },
            ))
            .child(nav_item(
                "nav-bottom",
                "bottom",
                "К последним",
                false,
                move |_, cx| {
                    bottom_entity.update(cx, |view, cx| {
                        view.scroll.scroll_to_bottom();
                        cx.notify();
                    });
                },
            ))
            .child(group_label("Параметры сессии").mt_4())
            .child(meta_block("Модель", self.meta.model.clone()))
            .child(meta_block("Endpoint", self.meta.endpoint.clone()))
            .child(meta_block("Рабочий корень", self.meta.root.clone()))
            .child(meta_block(
                "Протокол",
                format!("v{} · Op/Event", hc_protocol::PROTOCOL_VERSION),
            ))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme::rule())
                    .px_2()
                    .pt_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(div().size(px(6.)).flex_none().bg(self.phase.tone()))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme::paper())
                                    .child(self.phase.status().1),
                            ),
                    )
                    .child(
                        div()
                            .font_family(theme::MONO_FAMILY)
                            .text_size(px(10.))
                            .line_height(px(14.))
                            .text_color(theme::muted())
                            .child("Enter — ход · Esc — стоп"),
                    ),
            )
            .child(div().mt_1().child(nav_item(
                "nav-quit",
                "exit",
                "Выйти",
                false,
                move |window, cx| {
                    let handle = window.window_handle();
                    quit_entity.update(cx, |view, cx| {
                        view.close(handle, cx);
                    });
                },
            )))
    }

    fn empty_state(&self, cx: &mut Context<Self>) -> Div {
        let suggestions = [
            (
                "01",
                "Разобрать структуру проекта",
                "Опиши структуру рабочего каталога и назначение ключевых файлов.",
            ),
            (
                "02",
                "Найти обработку отмены",
                "Найди, где в коде обрабатывается отмена хода, и покажи пути к файлам.",
            ),
            (
                "03",
                "Объяснить разрешения",
                "Какие инструменты доступны без подтверждения, а какие потребуют моего согласия?",
            ),
        ];
        div()
            .flex_shrink_0()
            .w_full()
            .max_w(px(760.))
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(theme::rule())
            .bg(theme::raised())
            .p_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(px(theme::RADIUS))
                            .border_1()
                            .border_color(theme::rule())
                            .bg(theme::bg())
                            .font_family(theme::MONO_FAMILY)
                            .text_sm()
                            .text_color(theme::signal())
                            .child(">"),
                    )
                    .child(
                        div()
                            .font_family(theme::MONO_FAMILY)
                            .text_size(px(11.))
                            .text_color(theme::muted())
                            .child("НОВЫЙ СЕАНС · ОДИН ИСПОЛНИТЕЛЬ"),
                    ),
            )
            .child(
                div()
                    .mt_4()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::paper())
                    .child("Что разберём в проекте?"),
            )
            .child(
                div()
                    .mt_1()
                    .text_sm()
                    .line_height(px(20.))
                    .text_color(theme::muted())
                    .child("Поиск и чтение разрешены по умолчанию. В текущем прототипе история хранится только внутри одного хода — формулируйте задачу целиком."),
            )
            .child(
                div()
                    .mt_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(suggestions.into_iter().enumerate().map(
                        |(index, (number, title, text))| {
                            let entity = cx.entity();
                            div()
                                .id(("suggestion", index))
                                .flex()
                                .items_center()
                                .gap_3()
                                .px_3()
                                .py_2()
                                .rounded(px(theme::RADIUS))
                                .border_1()
                                .border_color(theme::rule())
                                .bg(theme::bg())
                                .cursor_pointer()
                                .hover(|row| {
                                    row.bg(theme::selected())
                                        .border_color(theme::control())
                                })
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |view, cx| {
                                        view.prompt.update(cx, |input, _| input.set_text(text));
                                        let focus = view.prompt.read(cx).focus.clone();
                                        window.focus(&focus);
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .font_family(theme::MONO_FAMILY)
                                        .text_xs()
                                        .text_color(theme::muted())
                                        .child(number),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::paper())
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme::muted())
                                                .child(text),
                                        ),
                                )
                        },
                    )),
            )
    }
}

// Brand arrow mark with dither wake (mirrors packaging/icon-src/icon-mark.svg).
// 'p' = theme paper, 'a' = theme accent; grid 14x10 at 2px cells = 28x20px.
const BRAND_CELLS: [&str; 10] = [
    "pp............",
    ".pp.....aa....",
    "..pp.....aa...",
    "...ppppppppaa.",
    "..pp.....aa...",
    ".pp.....aa....",
    "pp............",
    "..............",
    "..............",
    "..........pppp",
];

fn brand() -> impl IntoElement {
    let mark = div().flex().flex_col().children(BRAND_CELLS.map(|row| {
        div().flex().children(row.chars().map(|cell| {
            let square = div().size(px(2.));
            match cell {
                'p' => square.bg(theme::paper()),
                'a' => square.bg(theme::accent()),
                _ => square,
            }
        }))
    }));
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .size(px(32.))
                .flex_none()
                .rounded(px(4.))
                .border_1()
                .border_color(theme::rule())
                .bg(theme::bg())
                .flex()
                .items_center()
                .justify_center()
                .child(mark),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::paper())
                        .child("Heterion Code"),
                )
                .child(
                    div()
                        .font_family(theme::MONO_FAMILY)
                        .text_size(px(10.))
                        .line_height(px(13.))
                        .text_color(theme::muted())
                        .child("native · gpui"),
                ),
        )
}

fn group_label(text: &'static str) -> Div {
    div()
        .px_2()
        .pb_1()
        .pt_2()
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::muted())
        .child(text)
}

fn nav_item(
    id: &'static str,
    icon: &'static str,
    label: &'static str,
    active: bool,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_2()
        .min_h(px(36.))
        .rounded(px(theme::RADIUS))
        .text_sm()
        .text_color(if active {
            theme::paper()
        } else {
            theme::muted()
        })
        .when(active, |row| {
            row.font_weight(FontWeight::SEMIBOLD)
                .bg(theme::selected())
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_2()
                        .bottom_2()
                        .w(px(2.))
                        .bg(theme::paper()),
                )
        })
        .tab_index(0)
        .focus(|style| style.shadow(theme::focus_ring()))
        .cursor_pointer()
        .hover(|row| row.bg(theme::raised()).text_color(theme::paper()))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(theme::nav_icon(icon, active))
        .child(div().min_w_0().flex_1().truncate().child(label))
}

fn compact_middle(value: &str, max_chars: usize) -> String {
    let count = value.chars().count();
    if count <= max_chars || max_chars < 3 {
        return value.to_string();
    }
    let keep = max_chars - 1;
    let left = keep.div_ceil(2);
    let right = keep - left;
    format!(
        "{}…{}",
        value.chars().take(left).collect::<String>(),
        value.chars().skip(count - right).collect::<String>()
    )
}

fn meta_block(label: &'static str, value: String) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .px_2()
        .py_2()
        .gap_1()
        .child(
            div()
                .font_family(theme::MONO_FAMILY)
                .text_size(px(10.))
                .line_height(px(13.))
                .text_color(theme::muted())
                .child(label),
        )
        .child(
            div()
                .font_family(theme::MONO_FAMILY)
                .text_size(px(11.))
                .line_height(px(15.))
                .text_color(theme::paper())
                .child(compact_middle(&value, 22)),
        )
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Secondary,
    Danger,
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    enabled: bool,
    kind: ButtonKind,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .min_h(px(40.))
        .px_4()
        .py_2()
        .rounded(px(theme::RADIUS))
        .border_1()
        .text_sm()
        .line_height(px(18.))
        .child(label);
    let styled = match kind {
        ButtonKind::Primary => base
            .border_color(theme::paper())
            .bg(theme::paper())
            .text_color(theme::bg())
            .font_weight(FontWeight::SEMIBOLD),
        ButtonKind::Secondary => base
            .border_color(theme::control())
            .bg(theme::raised())
            .text_color(theme::paper()),
        ButtonKind::Danger => base
            .border_color(theme::failure().opacity(0.55))
            .bg(theme::raised())
            .text_color(theme::failure()),
    };
    styled
        .when(enabled, |button| {
            let button = button
                .tab_index(0)
                .cursor_pointer()
                .focus(|style| style.shadow(theme::focus_ring()));
            match kind {
                ButtonKind::Primary => button.hover(|style| style.opacity(0.88)),
                ButtonKind::Secondary => {
                    button.hover(|style| style.bg(theme::selected()).border_color(theme::paper()))
                }
                ButtonKind::Danger => button
                    .hover(|style| style.bg(theme::bad_faint()).border_color(theme::failure())),
            }
        })
        .when(!enabled, |button| {
            button
                .bg(theme::bg())
                .border_color(theme::rule())
                .text_color(theme::control())
        })
}

impl Render for HarnessView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(start) = self.first_frame.take() {
            window.on_next_frame(move |_, _| {
                let _ = writeln!(
                    stderr().lock(),
                    "hc_metrics first_frame_ms={}",
                    start.elapsed().as_millis()
                );
            });
        }
        #[cfg(feature = "window-smoke")]
        self.drive_fixture(window, cx);
        let row_elements: Vec<Div> = self.rows.iter_mut().map(Row::render).collect();
        let composing = self.phase != Phase::Closing;
        let narrow = window.viewport_size().width < px(980.);
        let submit = matches!(self.phase, Phase::Ready | Phase::Finished(_));
        let cancel = self.phase.active() && self.phase != Phase::Cancelling;
        let coffee_label = if self.coffee_on {
            "Чашка: вкл"
        } else {
            "Чашка: выкл"
        };
        let status_tone = self.phase.tone();

        div()
            .id("harness")
            .key_context("Harness")
            .tab_group()
            .size_full()
            .flex()
            .flex_row()
            .bg(theme::bg())
            .text_color(theme::paper())
            .on_action(|_: &NextControl, window, _| window.focus_next())
            .on_action(|_: &PreviousControl, window, _| window.focus_prev())
            .on_action(cx.listener(|view, _: &Submit, _, cx| {
                if view.prompt.read(cx).marked.is_some() {
                    cx.propagate();
                } else {
                    view.submit(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &Cancel, _, cx| {
                if view.prompt.read(cx).marked.is_some() || !view.phase.active() {
                    cx.propagate();
                } else {
                    view.cancel(cx);
                }
            }))
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(theme::bg())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(theme::rule())
                            .px_6()
                            .py_4()
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .flex_col()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xl()
                                            .line_height(px(26.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::paper())
                                            .child("Диалог с агентом"),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme::MONO_FAMILY)
                                            .text_xs()
                                            .text_color(theme::muted())
                                            .child(compact_middle(
                                                &format!(
                                                    "{} · {}",
                                                    self.meta.model, self.meta.endpoint
                                                ),
                                                54,
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_shrink_0()
                                    .gap_3()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .rounded(px(theme::RADIUS))
                                            .border_1()
                                            .border_color(theme::rule())
                                            .bg(theme::raised())
                                            .px_3()
                                            .py_2()
                                            .child(
                                                div().size(px(6.)).bg(status_tone),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .line_height(px(16.))
                                                    .text_color(theme::paper())
                                                    .child(self.phase.status().1),
                                            ),
                                    )
                                    .when(!narrow, |group| {
                                        group.child(
                                            div()
                                                .max_w(px(170.))
                                                .truncate()
                                                .font_family(theme::MONO_FAMILY)
                                                .text_size(px(10.))
                                                .text_color(theme::muted())
                                                .child(if self.coffee_pending {
                                                    "Переключение…".to_string()
                                                } else {
                                                    self.coffee_note.clone()
                                                }),
                                        )
                                    })
                                    .child(
                                        button(
                                            "coffee",
                                            coffee_label,
                                            composing && !self.coffee_pending,
                                            ButtonKind::Secondary,
                                        )
                                        .on_click(cx.listener(
                                            |view, _: &ClickEvent, _, cx| {
                                                view.toggle_coffee(cx)
                                            },
                                        )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .mx_6()
                            .mt_4()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(px(theme::RADIUS))
                            .bg(theme::raised())
                            .border_l_2()
                            .border_color(theme::limit())
                            .px_3()
                            .py_2()
                            .text_xs()
                            .line_height(px(18.))
                            .text_color(theme::paper())
                            .child("Локальный шлюз не означает локальный инференс: результаты инструментов получает выбранная модель."),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_shrink_0()
                            .px_6()
                            .pt_4()
                            .pb_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::paper())
                                    .child("Поток событий"),
                            )
                            .child(
                                div()
                                    .font_family(theme::MONO_FAMILY)
                                    .text_size(px(10.))
                                    .text_color(theme::muted())
                                    .child(format!("строк: {}", self.rows.len())),
                            ),
                    )
                    .child(
                        div()
                            .id("chat")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .overflow_x_hidden()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .gap_3()
                            .px_6()
                            .py_3()
                            .when(self.evicted, |chat| {
                                chat.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(theme::MONO_FAMILY)
                                        .text_xs()
                                        .text_color(theme::limit())
                                        .child("В окне показаны только последние 80 строк."),
                                )
                            })
                            .when(self.rows.is_empty(), |chat| {
                                chat.child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .justify_center()
                                        .pt_2()
                                        .child(self.empty_state(cx)),
                                )
                            })
                            .children(row_elements)
                            .when_some(self.pending.as_ref(), |chat, ask| {
                                chat.child(
                                    div()
                                        .w_full()
                                        .flex_shrink_0()
                                        .pt_1()
                                        .child(self.approval(ask, cx)),
                                )
                            }),
                    )
                    .when_some(self.notice, |root, notice| {
                        root.child(
                            div()
                                .mx_6()
                                .mb_3()
                                .flex_shrink_0()
                                .rounded(px(theme::RADIUS))
                                .border_l_2()
                                .border_color(theme::failure())
                                .bg(theme::bad_faint())
                                .px_3()
                                .py_2()
                                .text_xs()
                                .text_color(theme::failure())
                                .child(notice),
                        )
                    })
                    .when(composing, |root| {
                        root.child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_shrink_0()
                                .gap_2()
                                .border_t_1()
                                .border_color(theme::rule())
                                .bg(theme::bg())
                                .px_6()
                                .py_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .font_family(theme::MONO_FAMILY)
                                        .text_size(px(10.))
                                        .line_height(px(14.))
                                        .text_color(theme::muted())
                                        .child("ЗАДАНИЕ АГЕНТУ")
                                        .child("Enter — отправить · Esc — стоп · Tab — фокус"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_start()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(self.prompt.clone()),
                                        )
                                        .child(
                                            button(
                                                "submit",
                                                "Отправить",
                                                submit,
                                                ButtonKind::Primary,
                                            )
                                            .on_click(cx.listener(
                                                |view, _: &ClickEvent, window, cx| {
                                                    view.submit(cx);
                                                    window.focus(
                                                        &view.prompt.read(cx).focus,
                                                    );
                                                },
                                            )),
                                        )
                                        .child(
                                            button(
                                                "cancel",
                                                "Стоп",
                                                cancel,
                                                ButtonKind::Danger,
                                            )
                                            .on_click(cx.listener(
                                                |view, _: &ClickEvent, _, cx| view.cancel(cx),
                                            )),
                                        ),
                                ),
                        )
                    }),
            )
    }
}

fn main() {
    let started = Instant::now();
    let first_frame = (std::env::var("HC_METRICS").as_deref() == Ok("1")).then_some(started);
    let bounds = Bounds {
        origin: point(px(60.), px(60.)),
        size: size(px(1100.), px(720.)),
    };
    Application::new().run(move |cx: &mut App| {
        prompt::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("enter", Submit, Some("Prompt")),
            KeyBinding::new("escape", Cancel, Some("Harness")),
            KeyBinding::new("tab", NextControl, Some("Harness")),
            KeyBinding::new("shift-tab", PreviousControl, Some("Harness")),
            KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-q"
                } else {
                    "ctrl-q"
                },
                Quit,
                None,
            ),
        ]);
        let (meta, session) = match Config::from_env() {
            Ok(config) => {
                let meta = SessionMeta {
                    model: config.model.clone(),
                    endpoint: config.base_url.clone(),
                    root: config.root.display().to_string(),
                };
                let session = hc_core::spawn(config)
                    .map_err(|error| format!("Не удалось запустить исполнитель: {error}"));
                (meta, session)
            }
            Err(error) => (
                SessionMeta {
                    model: "не задана".into(),
                    endpoint: "недопустимая конфигурация env".into(),
                    root: "—".into(),
                },
                Err(error),
            ),
        };
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(820.), px(580.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Heterion Code".into()),
                        appears_transparent: false,
                        traffic_light_position: None,
                    }),
                    app_id: Some("com.heterion.code".into()),
                    focus: true,
                    ..Default::default()
                },
                |_, cx| {
                    let prompt = cx.new(Prompt::new);
                    cx.new(|_| HarnessView::new(prompt, session, first_frame, meta))
                },
            )
            .expect("окно должно открыться");
        window
            .update(cx, |view, window, cx| {
                view.listen(cx);
                let weak = cx.weak_entity();
                window.focus(&view.prompt.read(cx).focus);
                window.on_window_should_close(cx, move |window, cx| {
                    weak.update(cx, |view, cx| view.close(window.window_handle(), cx))
                        .is_err()
                });
                cx.on_release(|view, cx| {
                    drop(view.cleanup(cx));
                })
                .detach();
                cx.on_app_quit(|view, cx| {
                    let done = view.cleanup(cx);
                    async move {
                        let _ = done.recv().await;
                    }
                })
                .detach();
            })
            .expect("окно должно существовать");
        cx.on_action(move |_: &Quit, cx| {
            let _ = window.update(cx, |view, window, cx| {
                view.close(window.window_handle(), cx)
            });
        });
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_approval_cannot_be_accepted_and_rows_truncate_on_char_boundaries() {
        let ask = Approval::new(
            1,
            "write_file".into(),
            serde_json::json!({"content": "я".repeat(MAX_APPROVAL_BYTES)}),
        );
        assert!(!ask.complete);
        assert!(ask.args.ends_with('…'));
        assert_eq!(
            approval_preview("x\u{202e}y", 32),
            ("x\\u{202e}y".into(), false)
        );
        let mut row = Row {
            role: Role::Assistant,
            text: "a".repeat(MAX_ROW_BYTES - 1),
            clipped: false,
            display: None,
        };
        row.append("я");
        let len = row.text.len();
        row.append("ignored");
        assert!(row.clipped);
        assert_eq!(row.text.len(), len);
    }
}
