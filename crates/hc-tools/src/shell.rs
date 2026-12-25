use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::watch;

use crate::{CANCELLED, ensure_live, files::Root};

const MAX_ARGS: usize = 17;
const MAX_ARG: usize = 512;
const MAX_OUTPUT: usize = 8 * 1024;
const TIMEOUT: Duration = Duration::from_secs(6);

pub(crate) struct Argv {
    program: &'static str,
    args: Vec<String>,
}

pub(crate) fn argv(value: Option<&Value>) -> Result<Argv, String> {
    let bad = "доступны только pwd, echo и sleep с числом секунд от 0 до 5";
    let values = value.and_then(Value::as_array).ok_or(bad)?;
    if !(1..=MAX_ARGS).contains(&values.len()) {
        return Err(bad.into());
    }
    let mut args = Vec::with_capacity(values.len());
    for value in values {
        let arg = value.as_str().ok_or(bad)?;
        if arg.len() > MAX_ARG || arg.chars().any(char::is_control) {
            return Err(bad.into());
        }
        args.push(arg);
    }
    let program = match args.as_slice() {
        ["pwd"] => "/bin/pwd",
        ["echo", ..] => "/bin/echo",
        ["sleep", "0" | "1" | "2" | "3" | "4" | "5"] => "/bin/sleep",
        _ => return Err(bad.into()),
    };
    Ok(Argv {
        program,
        args: args.into_iter().skip(1).map(str::to_owned).collect(),
    })
}

pub(crate) async fn run(
    root: &Root,
    argv: Argv,
    mut cancel: watch::Receiver<bool>,
) -> Result<String, String> {
    ensure_live(&cancel)?;
    let root = root.clone();
    let mut cmd = Command::new(argv.program);
    cmd.args(argv.args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: после fork callback делает только fchdir по уже открытому дескриптору.
    unsafe { cmd.pre_exec(move || root.chdir()) };
    let mut child = cmd.spawn().map_err(|_| "не удалось запустить программу")?;
    let result: Result<String, &str> = async {
        let stdout = child.stdout.take().ok_or("не удалось открыть stdout")?;
        let stderr = child.stderr.take().ok_or("не удалось открыть stderr")?;
        tokio::select! {
            biased;
            () = cancelled(&mut cancel) => Err(CANCELLED),
            result = tokio::time::timeout(TIMEOUT, async {
                let (stdout, stderr, status) = tokio::try_join!(
                    capture(stdout),
                    capture(stderr),
                    async { child.wait().await.map_err(|_| "не удалось дождаться программы") },
                )?;
                output(status, stdout, stderr)
            }) => result.map_err(|_| "превышено время выполнения программы")?,
        }
    }
    .await;
    if result.is_err() {
        // В том числе при ошибке чтения, переполнении буфера и таймауте.
        let _ = child.start_kill();
        child
            .wait()
            .await
            .map_err(|_| "не удалось убрать дочерний процесс")?;
    }
    ensure_live(&cancel)?;
    result.map_err(str::to_owned)
}

async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            // Закрытый канал с false не является отменой.
            std::future::pending::<()>().await;
        }
    }
}

async fn capture(reader: impl AsyncRead + Unpin) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_OUTPUT + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "не удалось прочесть вывод программы")?;
    if bytes.len() > MAX_OUTPUT {
        return Err("превышен размер вывода программы");
    }
    Ok(bytes)
}

fn output(status: ExitStatus, stdout: Vec<u8>, stderr: Vec<u8>) -> Result<String, &'static str> {
    if !status.success() {
        return Err("программа завершилась с ошибкой");
    }
    if stdout.len() + stderr.len() > MAX_OUTPUT {
        return Err("превышен размер вывода программы");
    }
    String::from_utf8(stdout).map_err(|_| "вывод программы не в UTF-8")
}
