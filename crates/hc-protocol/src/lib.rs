//! hc-protocol — единственная граница между ядром и любым фронтом.
//!
//! Решение из `docs/ARCHITECTURE.md` §3: фронты общаются только `Op`/`Event`.
//! Сейчас это in-process enum-ы; для мобильного компаньона те же типы поедут
//! по HTTP+SSE без изменения формы — поэтому serde обязателен уже на M0.

use serde::{Deserialize, Serialize};

/// Версия протокола. Меняется только вместе с ломающим изменением формы.
pub const PROTOCOL_VERSION: u32 = 2;

/// Что фронт может попросить у ядра.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Начать ход с текстом пользователя.
    Submit { text: String },
    /// Прервать текущий ход; ядро обязано закончить его событием `TurnFinished`.
    Cancel,
    /// Ответ на запрос подтверждения инструмента.
    Approve { call_id: u64, allow: bool },
    /// Завершить работу.
    Shutdown,
}

/// Что ядро сообщает фронту.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    TurnStarted {
        turn: u64,
    },
    /// Порция текста от провайдера.
    Token {
        text: String,
    },
    /// Модель попросила инструмент. `args` — уже разобранный JSON.
    ToolCall {
        call_id: u64,
        name: String,
        args: serde_json::Value,
    },
    /// Инструмент запрещён политикой: это данные для модели, а не падение.
    ToolDenied {
        call_id: u64,
        reason: String,
        hint: String,
    },
    /// Только это событие требует Op::Approve для указанного вызова.
    ApprovalRequested {
        call_id: u64,
    },
    ToolResult {
        call_id: u64,
        ok: bool,
        preview: String,
    },
    TurnFinished {
        turn: u64,
        reason: FinishReason,
    },
    Error {
        message: String,
    },
}

/// Почему закончился ход.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// Модель ответила текстом.
    Done,
    /// Пользователь нажал Cancel.
    Cancelled,
    /// Исчерпан бюджет контекста.
    Budget,
    /// Внутренняя ошибка; текст — в `Event::Error`.
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_roundtrips_through_json() {
        let op = Op::Approve {
            call_id: 7,
            allow: false,
        };
        let json = serde_json::to_string(&op).unwrap();
        assert!(json.contains("\"op\":\"approve\""), "tag missing: {json}");
        let back: Op = serde_json::from_str(&json).unwrap();
        assert_eq!(op, back);
    }

    #[test]
    fn event_carries_tool_arguments_as_json() {
        let ev = Event::ToolCall {
            call_id: 1,
            name: "read_file".into(),
            args: serde_json::json!({"path": "/etc/hosts"}),
        };
        let back: Event = serde_json::from_str(&serde_json::to_string(&ev).unwrap()).unwrap();
        assert_eq!(ev, back);
    }

    #[test]
    fn approval_and_denial_roundtrip() {
        for event in [
            Event::ApprovalRequested { call_id: 3 },
            Event::ToolDenied {
                call_id: 3,
                reason: "denied".into(),
                hint: "ask user".into(),
            },
        ] {
            let json = serde_json::to_string(&event).unwrap();
            assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), event);
        }
    }

    #[test]
    fn protocol_version_is_pinned() {
        assert_eq!(
            PROTOCOL_VERSION, 2,
            "bump only with a breaking shape change"
        );
    }
}
