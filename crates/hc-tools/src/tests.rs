use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use super::*;

fn allow_all(root: &Path) -> Tools {
    let policy = serde_json::from_str(r#"[{"tool":"*","effect":"allow"}]"#).unwrap();
    Tools::new(root.to_path_buf(), policy).unwrap()
}

fn denied(tools: &Tools, name: &str, args: &Value) -> bool {
    matches!(tools.check(name, args), Decision::Deny(_))
}

#[tokio::test]
async fn can_find_a_symbol_without_returning_file_contents() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    let tools = Tools::new(dir.path().to_path_buf(), Policy::default()).unwrap();
    let (_tx, rx) = watch::channel(false);
    let path = "src/fixture.txt";
    let content = "const NEEDLE = 65741;";
    let write = json!({"path": path, "content": content});
    assert_eq!(tools.check("write_file", &write), Decision::Ask);
    tools
        .execute("write_file", &write, rx.clone())
        .await
        .unwrap();
    fs::write(dir.path().join("src/.env.local"), content).unwrap();
    for _ in 0..2 {
        let result = tools
            .execute("search", &json!({"query": "NEEDLE"}), rx.clone())
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&result).unwrap(),
            vec![path.to_owned()]
        );
        assert!(!result.contains("65741"));
    }
    let read = json!({"path": path});
    assert_eq!(tools.check("read_file", &read), Decision::Allow);
    assert_eq!(
        tools.execute("read_file", &read, rx.clone()).await.unwrap(),
        content
    );
    tools
        .execute("write_file", &json!({"path": path, "content": "new"}), rx)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(dir.path().join(path)).unwrap(), "new");
    assert_eq!(fs::read_dir(dir.path().join("src")).unwrap().count(), 2);
}

#[tokio::test]
async fn floors_apply_even_after_allow_and_a_path_swap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    let outside = dir.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::create_dir(root.join("nested")).unwrap();
    fs::write(outside.join("fixture"), "outside").unwrap();
    fs::hard_link(outside.join("fixture"), root.join("hard")).unwrap();
    fs::write(root.join(".env"), "do not read").unwrap();
    let _socket = UnixListener::bind(root.join("socket")).unwrap();
    symlink(outside.join("fixture"), root.join("link")).unwrap();

    let tools = allow_all(&root);
    let (_tx, rx) = watch::channel(false);
    let absolute = outside.join("fixture");
    for path in [
        "../outside/fixture",
        absolute.to_str().unwrap(),
        ".env",
        ".ENV",
        "socket",
        "link",
        "hard",
    ] {
        let args = json!({"path": path});
        assert!(denied(&tools, "read_file", &args), "{path}");
        assert!(
            tools.execute("read_file", &args, rx.clone()).await.is_err(),
            "{path}"
        );
    }
    let args = json!({"path": "hard", "content": "overwritten"});
    assert!(denied(&tools, "write_file", &args));
    assert!(
        tools
            .execute("write_file", &args, rx.clone())
            .await
            .is_err()
    );

    let args = json!({"path": "nested/new", "content": "new"});
    assert_eq!(tools.check("write_file", &args), Decision::Allow);
    fs::rename(root.join("nested"), root.join("previous")).unwrap();
    symlink(&outside, root.join("nested")).unwrap();
    assert!(denied(&tools, "write_file", &args));
    assert!(
        tools
            .execute("write_file", &args, rx.clone())
            .await
            .is_err()
    );
    assert!(!outside.join("new").exists());
    assert_eq!(
        fs::read_to_string(outside.join("fixture")).unwrap(),
        "outside"
    );

    let renamed = dir.path().join("renamed");
    fs::write(root.join("local"), "root descriptor").unwrap();
    fs::rename(&root, &renamed).unwrap();
    symlink(&outside, &root).unwrap();
    assert_eq!(
        tools
            .execute("read_file", &json!({"path": "local"}), rx)
            .await
            .unwrap(),
        "root descriptor"
    );
}

#[tokio::test]
async fn file_limits_and_pre_cancelled_writes_do_not_leave_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("large"), vec![b'x'; MAX_FILE + 1]).unwrap();
    let tools = allow_all(dir.path());
    let (tx, rx) = watch::channel(false);
    assert!(
        tools
            .execute("read_file", &json!({"path": "large"}), rx.clone())
            .await
            .is_err()
    );
    let oversized = json!({"path": "large", "content": "x".repeat(MAX_FILE + 1)});
    assert!(denied(&tools, "write_file", &oversized));
    tx.send(true).unwrap();
    let result = tools
        .execute("write_file", &json!({"path": "new", "content": "new"}), rx)
        .await;
    assert_eq!(result, Err(CANCELLED.into()));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn shell_is_direct_bounded_and_waits_for_cancelled_child() {
    let dir = tempfile::tempdir().unwrap();
    let tools = allow_all(dir.path());
    let (tx, rx) = watch::channel(false);
    for argv in [
        json!(["/bin/pwd"]),
        json!(["pwd", "-P"]),
        json!(["sleep", "6"]),
        json!(["sh", "-c", "pwd"]),
    ] {
        assert!(denied(&tools, "shell", &json!({"argv": argv})));
    }
    let pwd = tools
        .execute("shell", &json!({"argv": ["pwd"]}), rx.clone())
        .await
        .unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    assert_eq!(Path::new(pwd.trim()), canonical.as_path());
    let literal = tools
        .execute(
            "shell",
            &json!({"argv": ["echo", "$HOME; pwd"]}),
            rx.clone(),
        )
        .await
        .unwrap();
    assert_eq!(literal, "$HOME; pwd\n");
    let mut argv = vec!["echo".to_owned()];
    argv.extend(std::iter::repeat_n("x".repeat(512), 16));
    assert!(
        tools
            .execute("shell", &json!({"argv": argv}), rx.clone())
            .await
            .is_err()
    );

    let args = json!({"argv": ["sleep", "5"]});
    let execute = tools.execute("shell", &args, rx);
    tokio::pin!(execute);
    tokio::select! {
        biased;
        result = &mut execute => panic!("sleep завершился до отмены: {result:?}"),
        () = tokio::time::sleep(Duration::from_millis(100)) => tx.send(true).unwrap(),
    }
    let result = tokio::time::timeout(Duration::from_secs(2), &mut execute)
        .await
        .unwrap();
    assert_eq!(result, Err(CANCELLED.into()));
}
