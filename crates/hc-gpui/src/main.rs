//! GPUI front end: one window and one Op/Event session.
mod prompt;
mod sleep_inhibitor;
#[cfg(feature = "window-smoke")]
mod smoke;

use std::{
    collections::VecDeque,
    io::{Write, stderr},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use async_channel::{Receiver, TrySendError};
use gpui::{
    AnyWindowHandle, App, Application, Bounds, ClickEvent, Div, Entity, KeyBinding, ScrollHandle,
    SharedString, Stateful, Task, Window, WindowBounds, WindowOptions, actions, div, point,
    prelude::*, px, rgb, size,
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
        let (label, surface, accent) = match self.role {
            Role::User => ("Вы", 0xe7efff, 0x244d91),
            Role::Assistant => ("Ассистент", 0xffffff, 0x344460),
            Role::Activity => ("Инструменты", 0xf0f3f8, 0x455670),
            Role::Error => ("Ошибка", 0xffece9, 0x912522),
        };
        let display = self.display.get_or_insert_with(|| self.text.clone().into());
        div()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .rounded_md()
            .bg(rgb(surface))
            .px_3()
            .py_2()
            .child(div().text_xs().text_color(rgb(accent)).child(label))
            .child(div().whitespace_normal().child(display.clone()))
    }
}

struct HarnessView {
    prompt: Entity<Prompt>,
    session: Option<Session>,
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
    ) -> Self {
        let (session, error) = match session {
            Ok(session) => (Some(session), None),
            Err(error) => (None, Some(error)),
        };
        let mut this = Self {
            prompt,
            session,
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
                            view.apply(event);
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

    fn apply(&mut self, event: Event) {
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
            .gap_2()
            .rounded_md()
            .bg(rgb(0xfff4db))
            .p_3()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x87520e))
                    .child("РАЗРЕШЕНИЕ НА ОДИН ВЫЗОВ"),
            )
            .child(ask.title.clone())
            .child(
                div()
                    .id(("approval-args", id))
                    .w_full()
                    .min_w_0()
                    .max_h(px(100.))
                    .overflow_scroll()
                    .rounded_md()
                    .bg(rgb(0xfffbf0))
                    .p_2()
                    .text_sm()
                    .child(ask.args.clone()),
            )
            .when(!ask.complete, |panel| {
                panel.child(div().text_sm().child(
                    "Аргументы неполны. Для безопасности этот вызов можно только отклонить.",
                ))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(("deny", id), "Отказать", self.phase == Phase::Ask, 0x8c3324)
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                view.decide(id, false, cx)
                            })),
                    )
                    .child(
                        button(
                            ("allow", id),
                            "Разрешить один раз",
                            self.phase == Phase::Ask && ask.complete,
                            0x255292,
                        )
                        .on_click(
                            cx.listener(move |view, _: &ClickEvent, _, cx| {
                                view.decide(id, true, cx)
                            }),
                        ),
                    ),
            )
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    enabled: bool,
    color: u32,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .rounded_md()
        .px_3()
        .py_2()
        .text_sm()
        .child(label)
        .when(enabled, |button| {
            button
                .tab_index(0)
                .cursor_pointer()
                .bg(rgb(color))
                .text_color(rgb(0xffffff))
                .hover(|style| style.opacity(0.86))
                .focus(|style| style.bg(rgb(0x122640)))
        })
        .when(!enabled, |button| {
            button.bg(rgb(0xe4e9f1)).text_color(rgb(0x56657b))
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
        let composing = self.phase != Phase::Closing;
        let submit = matches!(self.phase, Phase::Ready | Phase::Finished(_));
        let cancel = self.phase.active() && self.phase != Phase::Cancelling;
        let coffee_label = if self.coffee_on {
            "☕ Включена"
        } else {
            "☕ Выключена"
        };

        div()
            .id("harness")
            .key_context("Harness")
            .tab_group()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(0xf6f8fc))
            .text_color(rgb(0x16233a))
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_shrink_0()
                    .child(
                        div().child(div().text_xl().child("heterion-code")).child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x455670))
                                .child(self.phase.status().1),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .max_w(px(220.))
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0x455670))
                                    .child(if self.coffee_pending {
                                        "Переключение…".into()
                                    } else {
                                        self.coffee_note.clone()
                                    }),
                            )
                            .child(
                                button(
                                    "coffee",
                                    coffee_label,
                                    composing && !self.coffee_pending,
                                    if self.coffee_on { 0x17603c } else { 0x495b74 },
                                )
                                .on_click(
                                    cx.listener(|view, _: &ClickEvent, _, cx| {
                                        view.toggle_coffee(cx)
                                    }),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .id("chat")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0xdce3ee))
                    .p_3()
                    .when(self.evicted, |chat| {
                        chat.child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0x455670))
                                .child("Показаны только последние сообщения."),
                        )
                    })
                    .when(self.rows.is_empty(), |chat| {
                        chat.child(div().text_sm().text_color(rgb(0x455670)).child(
                            "Начните с сообщения. Ответ появится здесь по мере поступления.",
                        ))
                    })
                    .children(self.rows.iter_mut().map(Row::render)),
            )
            .children(self.pending.as_ref().map(|ask| self.approval(ask, cx)))
            .when_some(self.notice, |root, notice| {
                root.child(div().text_sm().text_color(rgb(0x9a3412)).child(notice))
            })
            .when(composing, |root| {
                root.child(
                    div()
                        .flex()
                        .items_start()
                        .flex_shrink_0()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(self.prompt.clone()))
                        .child(
                            button("submit", "Submit", submit, 0x255292).on_click(cx.listener(
                                |view, _: &ClickEvent, window, cx| {
                                    view.submit(cx);
                                    window.focus(&view.prompt.read(cx).focus);
                                },
                            )),
                        )
                        .child(
                            button("cancel", "Cancel", cancel, 0x8c3324).on_click(
                                cx.listener(|view, _: &ClickEvent, _, cx| view.cancel(cx)),
                            ),
                        ),
                )
            })
    }
}

fn main() {
    let started = Instant::now();
    let first_frame = (std::env::var("HC_METRICS").as_deref() == Ok("1")).then_some(started);
    let bounds = Bounds {
        origin: point(px(80.), px(80.)),
        size: size(px(900.), px(600.)),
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
        let session = Config::from_env().and_then(|config| {
            hc_core::spawn(config)
                .map_err(|error| format!("Не удалось запустить исполнитель: {error}"))
        });
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(580.), px(480.))),
                    focus: true,
                    ..Default::default()
                },
                |_, cx| {
                    let prompt = cx.new(Prompt::new);
                    cx.new(|_| HarnessView::new(prompt, session, first_frame))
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
