//! hc-core — петля агента. Не знает про терминал, окно и сеть.
//!
//! M0-задача: доказать, что граница `Op`/`Event` достаточна для хода
//! "запрос → поток → конец" без единого упоминания UI. Провайдер пока
//! фейковый: он детерминированно отдаёт заданный текст порциями, чтобы
//! тестировать петлю и отмену без сети и без модели.

use hc_protocol::{Event, FinishReason, Op};
use std::sync::mpsc::{Receiver, Sender};

/// Что умеет провайдер. Настоящий появится на M1, интерфейс — уже здесь.
pub trait Provider {
    /// Отдаёт ответ порциями; возвращает `false`, если поток прерван снаружи.
    fn stream(&mut self, prompt: &str, sink: &mut dyn FnMut(&str) -> bool);
}

/// Фейковый провайдер: детерминированный, без сети.
pub struct EchoProvider {
    pub chunks: Vec<String>,
}

impl Default for EchoProvider {
    fn default() -> Self {
        Self { chunks: vec!["Привет".into(), ", ".into(), "мир".into()] }
    }
}

impl Provider for EchoProvider {
    fn stream(&mut self, _prompt: &str, sink: &mut dyn FnMut(&str) -> bool) {
        for chunk in &self.chunks {
            if !sink(chunk) {
                return;
            }
        }
    }
}

/// Один ход. Возвращает причину завершения — вызывающий не угадывает.
pub fn run_turn<P: Provider>(
    turn: u64,
    prompt: &str,
    provider: &mut P,
    ops: &Receiver<Op>,
    out: &Sender<Event>,
) -> FinishReason {
    let _ = out.send(Event::TurnStarted { turn });

    let mut cancelled = false;
    // Собираем событие отправки токена, но между порциями проверяем очередь Op:
    // так отмена работает без отдельного потока и без tokio на M0.
    provider.stream(prompt, &mut |chunk| {
        if matches!(ops.try_recv(), Ok(Op::Cancel)) {
            cancelled = true;
            return false;
        }
        out.send(Event::Token { text: chunk.to_string() }).is_ok()
    });

    let reason = if cancelled { FinishReason::Cancelled } else { FinishReason::Done };
    let _ = out.send(Event::TurnFinished { turn, reason });
    reason
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn drain(rx: &Receiver<Event>) -> Vec<Event> {
        let mut v = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            v.push(ev);
        }
        v
    }

    #[test]
    fn a_turn_streams_tokens_then_finishes() {
        let (op_tx, op_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        let mut provider = EchoProvider::default();

        let reason = run_turn(1, "привет", &mut provider, &op_rx, &ev_tx);
        assert_eq!(reason, FinishReason::Done);

        let events = drain(&ev_rx);
        assert!(matches!(events.first(), Some(Event::TurnStarted { turn: 1 })));
        assert!(matches!(events.last(),
            Some(Event::TurnFinished { turn: 1, reason: FinishReason::Done })));

        let text: String = events
            .iter()
            .filter_map(|e| match e {
                Event::Token { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Привет, мир");

        drop(op_tx);
    }

    #[test]
    fn cancel_stops_the_stream_and_is_reported() {
        let (op_tx, op_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        op_tx.send(Op::Cancel).unwrap();
        let mut provider = EchoProvider::default();

        let reason = run_turn(2, "привет", &mut provider, &op_rx, &ev_tx);
        assert_eq!(reason, FinishReason::Cancelled);

        let events = drain(&ev_rx);
        let tokens = events.iter().filter(|e| matches!(e, Event::Token { .. })).count();
        assert_eq!(tokens, 0, "поcле Cancel не должно уйти ни одного токена");
        assert!(matches!(events.last(),
            Some(Event::TurnFinished { reason: FinishReason::Cancelled, .. })));
    }

    #[test]
    fn a_provider_that_fails_mid_stream_still_finishes_the_turn() {
        struct Broken;
        impl Provider for Broken {
            fn stream(&mut self, _p: &str, sink: &mut dyn FnMut(&str) -> bool) {
                sink("начало");
                // провайдер «умер»: дальше ничего, но контракт требует TurnFinished
            }
        }
        let (_op_tx, op_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        let reason = run_turn(3, "x", &mut Broken, &op_rx, &ev_tx);
        assert_eq!(reason, FinishReason::Done);
        assert!(matches!(drain(&ev_rx).last(), Some(Event::TurnFinished { .. })));
    }
}
