//! Инструменты M1: операции внутри доверенного корня и ограниченный запуск argv.

mod files;
mod shell;

use std::path::PathBuf;

use hc_policy::{Decision, Policy};
use serde_json::{Value, json};
use tokio::sync::watch;

const MAX_FILE: usize = 128 * 1024;
const MAX_PATH: usize = 1024;
const MAX_DEPTH: usize = 32;
const CANCELLED: &str = "инструмент отменён";

pub struct Tools {
    root: files::Root,
    policy: Policy,
}

impl Tools {
    pub fn new(root: PathBuf, policy: Policy) -> Result<Self, String> {
        Ok(Self {
            root: files::Root::open(&root)?,
            policy,
        })
    }

    pub fn check(&self, name: &str, args: &Value) -> Decision {
        let floor = Request::parse(name, args).and_then(|request| match request {
            Request::Read(path) => self.root.check(&path, false),
            Request::Write(path, _) => self.root.check(&path, true),
            _ => Ok(()),
        });
        match floor {
            Ok(()) => self.policy.check(name),
            Err(reason) => Decision::Deny(reason),
        }
    }

    /// Ядро разрешает Ask для конкретного вызова и дожидается возврата при Cancel.
    pub async fn execute(
        &self,
        name: &str,
        args: &Value,
        cancel: watch::Receiver<bool>,
    ) -> Result<String, String> {
        ensure_live(&cancel)?;
        let request = Request::parse(name, args)?;
        if let Decision::Deny(reason) = self.policy.check(name) {
            return Err(reason);
        }
        if let Request::Shell(argv) = request {
            return shell::run(&self.root, argv, cancel).await;
        }
        let root = self.root.clone();
        // Нельзя бросать JoinHandle при Cancel: worker проверяет флаг и сам убирает файлы.
        tokio::task::spawn_blocking(move || {
            ensure_live(&cancel)?;
            match request {
                Request::Read(path) => root.read(&path, &cancel),
                Request::Write(path, content) => root.write(&path, &content, &cancel),
                Request::Search(query) => root.search(&query, &cancel),
                Request::Shell(_) => Err("неверный файловый запрос".into()),
            }
        })
        .await
        .map_err(|_| "файловый инструмент аварийно завершился".to_string())?
    }
}

/// Порядок и форма схем одинаковы на каждом раунде.
pub fn schemas() -> Vec<Value> {
    [
        (
            "read_file",
            "Читает текстовый UTF-8 файл под рабочим корнем.",
            json!({"path": {"type": "string"}}),
            json!(["path"]),
        ),
        (
            "write_file",
            "Записывает UTF-8 файл под рабочим корнем.",
            json!({"path": {"type": "string"}, "content": {"type": "string"}}),
            json!(["path", "content"]),
        ),
        (
            "search",
            "Ищет подстроку в пути или тексте файлов. Возвращает только относительные пути, в пределах лимита.",
            json!({"query": {"type": "string"}}),
            json!(["query"]),
        ),
        (
            "shell",
            "Запускает напрямую pwd, echo или sleep (не более 5 секунд).",
            json!({"argv": {"type": "array", "items": {"type": "string"}}}),
            json!(["argv"]),
        ),
    ]
    .into_iter()
    .map(|(name, description, properties, required)| {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": {
                    "type": "object", "properties": properties,
                    "required": required, "additionalProperties": false
                }
            }
        })
    })
    .collect()
}

fn ensure_live(cancel: &watch::Receiver<bool>) -> Result<(), String> {
    if *cancel.borrow() {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

enum Request {
    Read(String),
    Write(String, String),
    Search(String),
    Shell(shell::Argv),
}

impl Request {
    fn parse(name: &str, args: &Value) -> Result<Self, String> {
        let args = args.as_object().ok_or("ожидался объект аргументов")?;
        let string = |key| {
            args.get(key)
                .and_then(Value::as_str)
                .ok_or("ожидался строковый аргумент")
        };
        match (name, args.len()) {
            ("read_file", 1) => Ok(Self::Read(files::path(string("path")?)?.into())),
            ("write_file", 2) => {
                let content = string("content")?;
                if content.len() > MAX_FILE {
                    return Err("превышен размер записи".into());
                }
                Ok(Self::Write(
                    files::path(string("path")?)?.into(),
                    content.into(),
                ))
            }
            ("search", 1) => {
                let query = string("query")?;
                if query.trim().is_empty() || query.len() > 256 || query.contains('\0') {
                    return Err("недопустимый поисковый запрос".into());
                }
                Ok(Self::Search(query.into()))
            }
            ("shell", 1) => Ok(Self::Shell(shell::argv(args.get("argv"))?)),
            _ => Err("неизвестный инструмент или неверные аргументы".into()),
        }
    }
}

#[cfg(test)]
mod tests;
