#[allow(dead_code)]
#[path = "../src/protocol.rs"]
mod protocol;

use serde_json::{Value, json};
use std::{
    fs,
    io::BufReader,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

fn find_node<'a>(nodes: &'a Value, id: &str) -> Option<&'a Value> {
    nodes.as_array()?.iter().find_map(|node| {
        if node["id"] == id {
            Some(node)
        } else {
            find_node(&node["children"], id)
        }
    })
}

fn page_node<'a>(frame: &'a Value, id: &str) -> &'a Value {
    find_node(&frame["params"]["nodes"], id).unwrap_or_else(|| panic!("missing {id}: {frame}"))
}

#[test]
fn project_menu_only_offers_checkout_for_local_projects() {
    let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    let project_items: Vec<_> = manifest["contributes"]["menus"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| {
            item["where"]
                .as_array()
                .unwrap()
                .contains(&json!("project"))
        })
        .collect();
    assert_eq!(
        project_items,
        [&json!({
            "command":"main:winc.svn.checkout", "where":["project"],
            "title":"%checkout%", "when":{"remote":false}
        })]
    );
    for (source, title) in [
        (
            include_str!("../locales/en-US.json"),
            "Check out SVN working copy…",
        ),
        (include_str!("../locales/zh-CN.json"), "检出 SVN 工作副本…"),
    ] {
        let locale: Value = serde_json::from_str(source).unwrap();
        assert_eq!(locale["checkout"], title);
        assert!(locale.get("addRepo").is_none());
    }
}

#[test]
fn svn_context_menus_require_the_target_to_be_in_scope() {
    let manifest: Value = serde_json::from_str(include_str!("../plugin.json")).unwrap();
    let menus = manifest["contributes"]["menus"].as_array().unwrap();
    let context_items: Vec<_> = menus
        .iter()
        .filter(|item| {
            item["where"]
                .as_array()
                .unwrap()
                .iter()
                .any(|location| matches!(location.as_str(), Some("file" | "editor" | "folder")))
        })
        .collect();
    assert_eq!(context_items.len(), 9);
    for item in context_items {
        assert_eq!(item["when"]["remote"], false, "{item}");
        assert_eq!(item["when"]["inScope"], true, "{item}");
        assert!(item["when"].get("projectFiles").is_none(), "{item}");
    }
}

#[test]
fn sidebar_follows_working_copy_metadata() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("winc-svn-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let mut plugin = Command::new(env!("CARGO_BIN_EXE_winc-svn"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = plugin.stdin.take().unwrap();
    let mut output = BufReader::new(plugin.stdout.take().unwrap());
    let visible = |message: Value, expected: bool| {
        assert_eq!(message["method"], "winc/setPageVisible");
        assert_eq!(message["params"]["page"], "changes");
        assert_eq!(message["params"]["visible"], expected);
    };
    protocol::notify(
        &mut input,
        "winc/initialize",
        json!({"workspace":{"path":root}}),
    )
    .unwrap();
    let selection = protocol::read(&mut output).unwrap().unwrap();
    assert_eq!(selection["method"], "winc/watchSelection");
    assert_eq!(selection["params"]["enabled"], true);
    let watch = protocol::read(&mut output).unwrap().unwrap();
    assert_eq!(watch["method"], "winc/watchFiles");
    protocol::request(&mut input, 99, "test/unused", json!({})).unwrap();
    visible(protocol::read(&mut output).unwrap().unwrap(), false);
    fs::create_dir(root.join(".svn")).unwrap();
    fs::write(root.join(".svn/wc.db"), []).unwrap();
    protocol::notify(
        &mut input,
        "winc/filesChanged",
        json!({"files":[{"path":root.join(".svn/wc.db") }]}),
    )
    .unwrap();
    loop {
        let message = protocol::read(&mut output).unwrap().unwrap();
        if message["method"] == "winc/setPageVisible" && message["params"]["page"] == "changes" {
            visible(message, true);
            break;
        }
    }
    protocol::notify(&mut input, "winc/pageOpened", json!({"page":"changes"})).unwrap();
    loop {
        let message = protocol::read(&mut output).unwrap().unwrap();
        if message["method"] == "winc/render" {
            break;
        }
    }
    protocol::notify(&mut input, "winc/exit", json!({})).unwrap();
    assert!(plugin.wait().unwrap().success());
    fs::remove_dir_all(root).unwrap();
}

fn svn(root: &std::path::Path, program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    if cfg!(target_os = "linux") {
        command.env("LC_ALL", "C.UTF-8");
    }
    let output = command.current_dir(root).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn submitting_the_message_commits_selected_changes_in_real_working_copies() {
    if ["svn", "svnadmin"]
        .iter()
        .any(|name| Command::new(name).arg("--version").output().is_err())
    {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    let workspace = dir.join("workspace");
    fs::create_dir(&workspace).unwrap();
    for name in ["alpha", "beta"] {
        let repository = format!("repo-{name}");
        svn(&dir, "svnadmin", &["create", &repository]);
        let url = format!(
            "file://{}",
            dir.join(repository).to_string_lossy().replace('\\', "/")
        );
        let url = if cfg!(windows) {
            url.replacen("file://", "file:///", 1)
        } else {
            url
        };
        svn(&workspace, "svn", &["checkout", &url, name]);
        let copy = workspace.join(name);
        fs::write(copy.join("测试.txt"), "base\n").unwrap();
        svn(&copy, "svn", &["add", "测试.txt"]);
        svn(&copy, "svn", &["commit", "-m", "seed"]);
        svn(&copy, "svn", &["changelist", "demo", "测试.txt"]);
        fs::write(copy.join("测试.txt"), "updated\n").unwrap();
    }
    fs::create_dir_all(workspace.join("gamma/.git")).unwrap();

    let mut plugin = Command::new(env!("CARGO_BIN_EXE_winc-svn"))
        .env("WINC_SVN_STATE_DIR", dir.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = plugin.stdin.take().unwrap();
    let mut output = BufReader::new(plugin.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(message)) = protocol::read(&mut output) {
            if tx.send(message).is_err() {
                break;
            }
        }
    });
    let read = |predicate: &dyn Fn(&Value) -> bool| loop {
        let message = rx.recv_timeout(std::time::Duration::from_secs(8)).unwrap();
        if predicate(&message) {
            break message;
        }
    };
    protocol::notify(
        &mut input,
        "winc/initialize",
        json!({"workspace":{"path":workspace}}),
    )
    .unwrap();
    protocol::notify(&mut input, "winc/pageOpened", json!({"page":"changes"})).unwrap();
    let badge = read(&|v| v["method"] == "winc/setBadge");
    assert_eq!(
        badge["params"],
        json!({"page":"changes","badge":2,"tooltip":null})
    );
    let render = read(&|v| v["method"] == "winc/render");
    let tree = page_node(&render, "changes-tree");
    assert_eq!(tree["searchable"], true);
    let repos = tree["items"].as_array().unwrap();
    assert_eq!(repos.len(), 2);
    let submit = |input: &mut _, value: &str| {
        protocol::notify(
            input,
            "winc/submit",
            json!({"page":"changes","id":"message","value":value}),
        )
        .unwrap();
    };
    submit(&mut input, "no selection");
    let empty = read(&|v| v["method"] == "winc/notify" || v["method"] == "winc/showPick");
    assert_eq!(empty["method"], "winc/notify");
    assert_eq!(empty["params"]["message"], "Select files to commit");
    for repo in repos {
        assert_eq!(repo["items"][0]["text"], "demo");
        let file = &repo["items"][0]["items"][0];
        assert_eq!(file["text"], "测试.txt");
        protocol::notify(&mut input,"winc/change",json!({
            "page":"changes","id":"changes-tree","item":file["id"],"property":"checked","value":true
        })).unwrap();
    }
    protocol::notify(
        &mut input,
        "winc/input",
        json!({"page":"changes","id":"message","value":"previous draft"}),
    )
    .unwrap();
    let message = "两仓库提交\n\n通过快捷键提交";
    submit(&mut input, message);
    let pick = read(&|v| v["method"] == "winc/showPick");
    protocol::write(
        &mut input,
        &json!({"jsonrpc":"2.0","id":pick["id"],"result":{"index":1}}),
    )
    .unwrap();
    let cleared = read(&|v| v["method"] == "winc/setBadge" && v["params"]["badge"] == 0);
    assert_eq!(cleared["params"], json!({"page":"changes","badge":0}));
    let outcome = read(&|v| v["method"] == "winc/notify");
    assert_eq!(
        outcome["params"]["message"], "Committed 2 repositories",
        "{outcome}"
    );
    for name in ["alpha", "beta"] {
        let copy = workspace.join(name);
        assert!(svn(&copy, "svn", &["status"]).trim().is_empty());
        let log = svn(&copy, "svn", &["log", "-l", "1", "测试.txt"]);
        assert!(log.contains(message), "{log}");
    }

    for name in ["alpha", "beta"] {
        fs::write(workspace.join(name).join("测试.txt"), "second edit\n").unwrap();
    }
    let peer = dir.join("peer");
    svn(
        &dir,
        "svn",
        &[
            "checkout",
            &repo_url(&dir.join("repo-beta")),
            peer.to_str().unwrap(),
        ],
    );
    fs::write(peer.join("测试.txt"), "committed elsewhere\n").unwrap();
    svn(&peer, "svn", &["commit", "-m", "advance beta"]);
    protocol::notify(
        &mut input,
        "winc/click",
        json!({"page":"changes","id":"refresh"}),
    )
    .unwrap();
    let changed = read(&|v| {
        find_node(&v["params"]["nodes"], "changes-tree").is_some_and(|tree| {
            tree["items"].as_array().is_some_and(|items| {
                items.len() == 2 && items.iter().all(|repo| repo["count"] == 1)
            })
        })
    });
    for repo in page_node(&changed, "changes-tree")["items"]
        .as_array()
        .unwrap()
    {
        protocol::notify(
            &mut input,
            "winc/change",
            json!({
                "page":"changes","id":"changes-tree","item":repo["items"][0]["items"][0]["id"],
                "property":"checked","value":true
            }),
        )
        .unwrap();
    }
    submit(&mut input, "partial commit");
    let pick = read(&|v| v["method"] == "winc/showPick");
    protocol::write(
        &mut input,
        &json!({"jsonrpc":"2.0","id":pick["id"],"result":{"index":1}}),
    )
    .unwrap();
    let outcome = read(&|v| v["method"] == "winc/notify");
    assert_eq!(outcome["params"]["level"], "error");
    assert_eq!(
        outcome["params"]["message"],
        "Committed 1/2 repositories. Couldn't finish the SVN commit: Working copy is out of date. Update first"
    );
    assert!(
        svn(&workspace.join("alpha"), "svn", &["status"])
            .trim()
            .is_empty()
    );
    assert!(svn(&workspace.join("beta"), "svn", &["status"]).starts_with('M'));
    protocol::notify(&mut input, "winc/exit", json!({})).unwrap();
    assert!(plugin.wait().unwrap().success());
}

#[test]
fn real_svn_text_and_property_conflict_uses_native_merge_protocol_and_blame() {
    if ["svn", "svnadmin"]
        .iter()
        .any(|name| Command::new(name).arg("--version").output().is_err())
    {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    svn(&dir, "svnadmin", &["create", "repo"]);
    let url = format!(
        "file://{}",
        dir.join("repo").to_string_lossy().replace('\\', "/")
    );
    let url = if cfg!(windows) {
        url.replacen("file://", "file:///", 1)
    } else {
        url
    };
    svn(&dir, "svn", &["checkout", &url, "a"]);
    let a = dir.join("a");
    let b = dir.join("b");
    fs::write(a.join("file.txt"), "base\n").unwrap();
    svn(&a, "svn", &["add", "file.txt"]);
    svn(&a, "svn", &["propset", "fixture:kind", "base", "file.txt"]);
    svn(&a, "svn", &["commit", "-m", "seed"]);
    svn(&dir, "svn", &["checkout", &url, "b"]);
    fs::write(a.join("file.txt"), "incoming\n").unwrap();
    svn(
        &a,
        "svn",
        &["propset", "fixture:kind", "incoming", "file.txt"],
    );
    svn(&a, "svn", &["commit", "-m", "remote change"]);
    let file = b.join("file.txt");
    fs::write(&file, "local\n").unwrap();
    svn(&b, "svn", &["propset", "fixture:kind", "local", "file.txt"]);
    svn(&b, "svn", &["update", "--non-interactive"]);
    assert!(svn(&b, "svn", &["status", "file.txt"]).starts_with("CC"));
    assert!(b.join("file.txt.prej").is_file());
    let info = svn(&b, "svn", &["info", "--xml", "file.txt"]);
    assert!(info.contains("type=\"text\"") && info.contains("type=\"property\""));

    let mut plugin = Command::new(env!("CARGO_BIN_EXE_winc-svn"))
        .env("WINC_SVN_STATE_DIR", dir.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = plugin.stdin.take().unwrap();
    let mut output = BufReader::new(plugin.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(message)) = protocol::read(&mut output) {
            if tx.send(message).is_err() {
                break;
            }
        }
    });
    let read = |method: &str| loop {
        let message = rx.recv_timeout(std::time::Duration::from_secs(12)).unwrap();
        assert!(
            message["method"] != "winc/notify" || message["params"]["level"] != "error",
            "{message}"
        );
        assert!(
            method != "winc/openMerge" || message["method"] != "winc/showPick",
            "{message}"
        );
        if message["method"] == method {
            break message;
        }
    };
    protocol::notify(
        &mut input,
        "winc/initialize",
        json!({"workspace":{"path":b}}),
    )
    .unwrap();
    let badge = read("winc/setBadge");
    let status = read("winc/setStatus");
    protocol::notify(&mut input, "winc/pageOpened", json!({"page":"changes"})).unwrap();
    let render = read("winc/render");
    let repo = &page_node(&render, "changes-tree")["items"][0];
    // SVN may report its merge marker files as unversioned alongside the conflict.
    let count = repo["count"].as_u64().unwrap();
    assert_eq!(
        badge["params"],
        json!({"page":"changes","badge":count,"tooltip":"1 conflict"})
    );
    assert_eq!(status["params"]["text"], "b · r2 · 1 conflict");
    assert_eq!(status["params"]["icon"], "icons/svn.svg");
    assert_eq!(repo["detail"], "");
    assert!(find_node(&render["params"]["nodes"], "changes-context").is_none());
    let conflict = &repo["items"][0];
    assert_eq!(conflict["text"], "Conflicts");
    assert_eq!(conflict["checked"], false);
    let file_id = &conflict["items"][0]["id"];
    protocol::notify(
        &mut input,
        "winc/click",
        json!({"page":"changes","id":"changes-tree","item":file_id}),
    )
    .unwrap();
    let merge = read("winc/openMerge");
    assert_eq!(merge["params"]["threePane"], true);
    for (key, expected) in [
        ("ours", "local\n"),
        ("theirs", "incoming\n"),
        ("base", "base\n"),
    ] {
        assert_eq!(
            fs::read_to_string(merge["params"][key].as_str().unwrap()).unwrap(),
            expected
        );
    }
    protocol::write(
        &mut input,
        &json!({"jsonrpc":"2.0","id":merge["id"],"result":{"document":7}}),
    )
    .unwrap();
    fs::write(&file, "incoming\n").unwrap();
    protocol::notify(
        &mut input,
        "winc/mergeResolved",
        json!({"document":7,"path":file}),
    )
    .unwrap();
    read("winc/setFileMarks");
    let status = svn(&b, "svn", &["status", "--xml", "file.txt"]);
    assert!(!status.contains("conflicted"));
    assert_eq!(
        svn(&b, "svn", &["propget", "fixture:kind", "file.txt"]).trim(),
        "local"
    );
    assert!(!b.join("file.txt.prej").exists());

    protocol::notify(
        &mut input,
        "winc/documentOpened",
        json!({"document":7,"revision":1,"path":file,"text":"incoming\n"}),
    )
    .unwrap();
    protocol::notify(
        &mut input,
        "winc/action",
        json!({"action":"blame","context":{"path":file}}),
    )
    .unwrap();
    let blame = read("winc/setDecorations");
    assert_eq!(blame["params"]["items"][0]["id"], "svn-r2");
    protocol::notify(
        &mut input,
        "winc/decorationClicked",
        json!({"document":7,"id":"svn-r2","item":"log"}),
    )
    .unwrap();
    let page = read("winc/runCommand");
    protocol::write(
        &mut input,
        &json!({"jsonrpc":"2.0","id":page["id"],"result":{"ran":true}}),
    )
    .unwrap();
    protocol::notify(&mut input, "winc/pageOpened", json!({"page":"history"})).unwrap();
    let log = loop {
        let message = read("winc/render");
        if message["params"]["page"] == "history"
            && find_node(&message["params"]["nodes"], "log-entries").is_some()
        {
            break message;
        }
    };
    assert!(
        log["params"]["nodes"].to_string().contains("remote change"),
        "{log}"
    );
    protocol::notify(&mut input, "winc/exit", json!({})).unwrap();
    assert!(plugin.wait().unwrap().success());
}

#[test]
fn svnserve_authentication_retries_without_logging_the_password() {
    use std::{
        net::{TcpListener, TcpStream},
        time::{Duration, Instant},
    };

    if ["svn", "svnadmin", "svnserve"]
        .iter()
        .any(|name| Command::new(name).arg("--version").output().is_err())
    {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    svn(&dir, "svnadmin", &["create", "repo"]);
    fs::write(dir.join("repo/conf/svnserve.conf"),"[general]\nanon-access = none\nauth-access = write\npassword-db = passwd\nrealm = Winc integration fixture\n").unwrap();
    let password = "only-a-test-password-8421";
    fs::write(
        dir.join("repo/conf/passwd"),
        format!("[users]\nfixture = {password}\n"),
    )
    .unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let port = address.port().to_string();
    drop(socket);
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let server = Command::new("svnserve")
        .current_dir(&dir)
        .args([
            "-d",
            "--foreground",
            "--listen-host",
            "127.0.0.1",
            "--listen-port",
            &port,
            "--root",
            ".",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _server = Server(server);
    let deadline = Instant::now() + Duration::from_secs(4);
    while TcpStream::connect(address).is_err() {
        assert!(Instant::now() < deadline, "svnserve did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let copy = dir.join("authenticated");
    let svn_path = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|path| path.join(if cfg!(windows) { "svn.exe" } else { "svn" }))
        .find(|path| path.is_file())
        .unwrap();
    let mut plugin = Command::new(env!("CARGO_BIN_EXE_winc-svn"))
        .env("WINC_SVN_STATE_DIR", dir.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = plugin.stdin.take().unwrap();
    let mut output = BufReader::new(plugin.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(message)) = protocol::read(&mut output) {
            if tx.send(message).is_err() {
                break;
            }
        }
    });
    let read = |method: &str| loop {
        let message = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            !message.to_string().contains(password),
            "password appeared in a plugin message"
        );
        assert!(
            message["method"] != "winc/notify" || message["params"]["level"] != "error",
            "{message}"
        );
        if message["method"] == method {
            break message;
        }
    };
    let answer = |input: &mut std::process::ChildStdin, ask: &Value, result: Value| {
        protocol::write(
            input,
            &json!({"jsonrpc":"2.0","id":ask["id"],"result":result}),
        )
        .unwrap();
    };
    protocol::notify(
        &mut input,
        "winc/initialize",
        json!({"settings":{"svnPath":svn_path}}),
    )
    .unwrap();
    protocol::notify(&mut input, "winc/action", json!({"action":"checkout"})).unwrap();
    let ask = read("winc/showInput");
    assert_input_prompt(
        &ask,
        "Repository URL",
        "e.g. https://svn.example.com/repo/trunk",
    );
    answer(
        &mut input,
        &ask,
        json!({"value":format!("svn://{address}/repo")}),
    );
    let ask = read("winc/showInput");
    assert_input_prompt(
        &ask,
        "Destination directory",
        "Enter an absolute path to a new or empty directory",
    );
    answer(&mut input, &ask, json!({"value":copy}));
    let ask = read("winc/showInput");
    assert_eq!(ask["params"]["title"], "SVN username · 127.0.0.1");
    answer(&mut input, &ask, json!({"value":"fixture"}));
    let ask = read("winc/showInput");
    assert_eq!(ask["params"]["password"], true);
    answer(&mut input, &ask, json!({"value":password}));
    let ask = read("winc/showPick");
    assert_eq!(
        ask["params"]["items"],
        json!([{"label":"Remember using SVN"},{"label":"Use for this session"}])
    );
    answer(&mut input, &ask, json!({"index":1}));
    // An initial empty-workspace status is in flight before checkout finishes.
    loop {
        let message = read("winc/setPageVisible");
        if message["params"]["visible"] == true {
            break;
        }
    }
    assert!(copy.join(".svn/wc.db").is_file());
    protocol::notify(&mut input, "winc/pageOpened", json!({"page":"output"})).unwrap();
    let output = read("winc/render");
    assert!(
        output["params"]["nodes"]
            .to_string()
            .contains("svn checkout"),
        "{output}"
    );
    protocol::notify(&mut input, "winc/exit", json!({})).unwrap();
    assert!(plugin.wait().unwrap().success());
}

#[test]
fn svn_externals_git_marks_and_non_text_conflicts() {
    if ["svn", "svnadmin"]
        .iter()
        .any(|name| Command::new(name).arg("--version").output().is_err())
    {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    svn(&dir, "svnadmin", &["create", "repo"]);
    let url = format!(
        "file://{}",
        dir.join("repo").to_string_lossy().replace('\\', "/")
    );
    let url = if cfg!(windows) {
        url.replacen("file://", "file:///", 1)
    } else {
        url
    };
    svn(
        &dir,
        "svn",
        &[
            "mkdir",
            &format!("{url}/trunk"),
            &format!("{url}/vendor"),
            "-m",
            "layout",
        ],
    );
    svn(
        &dir,
        "svn",
        &["checkout", &format!("{url}/trunk"), "upstream"],
    );
    let upstream = dir.join("upstream");
    fs::write(upstream.join("binary.dat"), [0, 1]).unwrap();
    fs::write(upstream.join("tree.txt"), "base\n").unwrap();
    fs::write(upstream.join("props.txt"), "unchanged\n").unwrap();
    svn(
        &upstream,
        "svn",
        &["add", "binary.dat", "tree.txt", "props.txt"],
    );
    svn(
        &upstream,
        "svn",
        &["propset", "fixture:kind", "base", "props.txt"],
    );
    svn(
        &upstream,
        "svn",
        &[
            "propset",
            "svn:mime-type",
            "application/octet-stream",
            "binary.dat",
        ],
    );
    svn(
        &upstream,
        "svn",
        &["propset", "svn:externals", "^/vendor external", "."],
    );
    svn(&upstream, "svn", &["commit", "-m", "seed"]);

    let workspace = dir.join("work");
    fs::create_dir(&workspace).unwrap();
    svn(
        &workspace,
        "svn",
        &["checkout", &format!("{url}/trunk"), "copy"],
    );
    let root = workspace.join("copy");
    let external = root.join("external");
    assert!(external.join(".svn/wc.db").is_file());
    let binary = root.join("binary.dat");
    let tree = root.join("tree.txt");
    let props = root.join("props.txt");
    fs::write(upstream.join("binary.dat"), [0, 2]).unwrap();
    svn(&upstream, "svn", &["delete", "tree.txt"]);
    svn(
        &upstream,
        "svn",
        &["propset", "fixture:kind", "incoming", "props.txt"],
    );
    svn(&upstream, "svn", &["commit", "-m", "incoming"]);
    fs::write(&binary, [0, 3]).unwrap();
    fs::write(&tree, "local edit\n").unwrap();
    svn(
        &root,
        "svn",
        &["propset", "fixture:kind", "local", "props.txt"],
    );
    fs::write(external.join("untracked.txt"), "external\n").unwrap();
    svn(&root, "svn", &["update", "--non-interactive"]);
    assert!(svn(&root, "svn", &["status"]).contains("Tree conflicts: 1"));
    assert!(svn(&root, "svn", &["status", "props.txt"]).starts_with(" C"));
    let git = workspace.join("git");
    fs::create_dir_all(git.join(".git")).unwrap();
    fs::write(git.join("git-only.txt"), "outside SVN\n").unwrap();

    let mut plugin = Command::new(env!("CARGO_BIN_EXE_winc-svn"))
        .env("WINC_SVN_STATE_DIR", dir.join("state"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = plugin.stdin.take().unwrap();
    let mut output = BufReader::new(plugin.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(message)) = protocol::read(&mut output) {
            if tx.send(message).is_err() {
                break;
            }
        }
    });
    let read = |method: &str| loop {
        let message = rx.recv_timeout(std::time::Duration::from_secs(12)).unwrap();
        assert!(
            message["method"] != "winc/notify" || message["params"]["level"] != "error",
            "{message}"
        );
        if message["method"] == method {
            break message;
        }
    };
    let answer = |input: &mut std::process::ChildStdin, ask: &Value, result: usize| {
        protocol::write(
            input,
            &json!({"jsonrpc":"2.0","id":ask["id"],"result":{"index":result}}),
        )
        .unwrap();
    };
    protocol::notify(
        &mut input,
        "winc/initialize",
        json!({"workspace":{"path":workspace},"locale":"zh-CN"}),
    )
    .unwrap();
    let scope = read("winc/setScope");
    let paths = |field| {
        scope["params"][field]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| std::path::PathBuf::from(path.as_str().unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(paths("roots").len(), 1);
    assert!(paths("roots")[0].ends_with("work/copy"));
    assert_eq!(paths("exclude").len(), 1);
    assert!(paths("exclude")[0].ends_with("copy/external"));
    let marks = read("winc/setFileMarks").to_string();
    assert!(
        marks.contains("binary.dat")
            && !marks.contains("git-only")
            && !marks.contains("untracked.txt"),
        "{marks}"
    );
    protocol::notify(&mut input, "winc/pageOpened", json!({"page":"changes"})).unwrap();
    let render = read("winc/render");
    let tree_rows = page_node(&render, "changes-tree");
    assert_eq!(
        tree_rows["items"].as_array().unwrap().len(),
        1,
        "{tree_rows}"
    );
    protocol::notify(
        &mut input,
        "winc/action",
        json!({"action":"merge","context":{"path":binary}}),
    )
    .unwrap();
    let pick = read("winc/showPick");
    assert_eq!(pick["params"]["title"], "解决 SVN 冲突 · binary.dat");
    answer(&mut input, &pick, 2);
    answer(&mut input, &read("winc/showPick"), 1);
    read("winc/setFileMarks");
    assert_eq!(fs::read(&binary).unwrap(), [0, 2]);
    protocol::notify(
        &mut input,
        "winc/action",
        json!({"action":"merge","context":{"path":tree}}),
    )
    .unwrap();
    let pick = read("winc/showPick");
    assert_eq!(pick["params"]["title"], "解决 SVN 树冲突 · tree.txt");
    answer(&mut input, &pick, 2);
    answer(&mut input, &read("winc/showPick"), 1);
    read("winc/setFileMarks");
    assert!(!tree.exists());
    protocol::notify(
        &mut input,
        "winc/action",
        json!({"action":"merge","context":{"path":props}}),
    )
    .unwrap();
    let pick = read("winc/showPick");
    assert_eq!(pick["params"]["title"], "解决 SVN 属性冲突 · props.txt");
    answer(&mut input, &pick, 3);
    read("winc/setFileMarks");
    let property_status = svn(&root, "svn", &["status", "--xml", "props.txt"]);
    assert!(!property_status.contains("conflicted"));
    assert_eq!(fs::read_to_string(&props).unwrap(), "unchanged\n");
    let status = svn(&root, "svn", &["status", "--ignore-externals"]);
    assert!(
        !status.contains("Tree conflicts") && !status.contains("binary.dat"),
        "{status}"
    );
    protocol::notify(&mut input, "winc/exit", json!({})).unwrap();
    assert!(plugin.wait().unwrap().success());
}

struct Plugin {
    child: std::process::Child,
    input: std::process::ChildStdin,
    messages: std::sync::mpsc::Receiver<Value>,
}

impl Plugin {
    fn start(workspace: &std::path::Path, state: &std::path::Path) -> Self {
        Self::start_localized(workspace, state, "en-US")
    }

    fn start_localized(workspace: &std::path::Path, state: &std::path::Path, locale: &str) -> Self {
        Self::start_with_capabilities(workspace, state, locale, Value::Null)
    }

    fn start_with_capabilities(
        workspace: &std::path::Path,
        state: &std::path::Path,
        locale: &str,
        capabilities: Value,
    ) -> Self {
        Self::start_initialized(
            workspace,
            state,
            json!({"locale":locale,"capabilities":capabilities}),
        )
    }

    fn start_initialized(
        workspace: &std::path::Path,
        state: &std::path::Path,
        mut params: Value,
    ) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_winc-svn"))
            .env("WINC_SVN_STATE_DIR", state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (sender, messages) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(Some(message)) = protocol::read(&mut output) {
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        let mut plugin = Self {
            child,
            input,
            messages,
        };
        params["workspace"] = json!({"path":workspace});
        plugin.notify("winc/initialize", params);
        plugin
    }

    fn notify(&mut self, method: &str, params: Value) {
        protocol::notify(&mut self.input, method, params).unwrap();
    }

    fn click(&mut self, page: &str, id: &str) {
        self.notify("winc/click", json!({"page":page,"id":id}));
    }

    fn move_log(&mut self, from: &str, to: &str, tab: u64, width: u32) -> Value {
        self.click(from, "log-move-view");
        let closed = self.next("winc/setPageVisible");
        assert_eq!(closed["params"], json!({"page":from,"visible":false}));
        let command = self.next("winc/runCommand");
        assert_eq!(command["params"]["command"], format!("page:winc.svn.{to}"));
        self.notify(
            "winc/pageOpened",
            json!({"page":to,"tab":tab,"width":width,"height":500}),
        );
        self.answer(&command, json!({"ran":true}));
        let moved = self.until(|frame| {
            assert!(
                !frame["params"]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Loading log")),
                "moving an initialized log must not reload it"
            );
            frame["method"] == "winc/render" && frame["params"]["page"] == to
        });
        assert_eq!(moved["params"]["width"], "full");
        assert!(find_node(&moved["params"]["nodes"], "cancel-job").is_none());
        moved
    }

    fn until(&self, mut accepts: impl FnMut(&Value) -> bool) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let frame = self
                .messages
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .expect("timed out waiting for SVN protocol");
            if accepts(&frame) {
                return frame;
            }
        }
    }

    fn next(&self, method: &str) -> Value {
        self.until(|frame| frame["method"] == method)
    }

    fn hidden_workspace_pages(&self) {
        let mut seen = std::collections::BTreeSet::new();
        self.until(|frame| {
            if frame["method"] == "winc/setPageVisible"
                && frame["params"]["visible"] == false
                && let Some(page @ ("history" | "history-tab" | "output")) =
                    frame["params"]["page"].as_str()
            {
                seen.insert(page.to_owned());
            }
            seen.len() == 3
        });
    }

    fn render(&self, page: &str) -> Value {
        self.until(|frame| frame["method"] == "winc/render" && frame["params"]["page"] == page)
    }

    fn settled(&self, page: &str) -> Value {
        self.until(|frame| {
            frame["method"] == "winc/render"
                && frame["params"]["page"] == page
                && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
        })
    }

    fn status(&self, text: &str) -> Value {
        self.until(|frame| frame["method"] == "winc/setStatus" && frame["params"]["text"] == text)
    }

    fn open_changes(&mut self) -> Value {
        self.notify("winc/pageOpened", json!({"page":"changes"}));
        self.settled("changes")
    }

    fn row_action(&mut self, row: &Value, action: &str) {
        self.notify(
            "winc/treeAction",
            json!({"page":"changes","id":"changes-tree",
            "item":row["id"],"action":action}),
        );
    }

    fn checked(&mut self, row: &Value, checked: bool) {
        self.notify(
            "winc/change",
            json!({"page":"changes","id":"changes-tree",
            "item":row["id"],"property":"checked","value":checked}),
        );
    }

    fn answer(&mut self, frame: &Value, result: Value) {
        protocol::write(
            &mut self.input,
            &json!({"jsonrpc":"2.0","id":frame["id"],"result":result}),
        )
        .unwrap();
    }

    fn finish(mut self) {
        self.notify("winc/exit", json!({}));
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn available() -> bool {
    ["svn", "svnadmin"].iter().all(|name| {
        Command::new(name)
            .arg("--version")
            .output()
            .is_ok_and(|result| result.status.success())
    })
}

fn repo_url(repo: &std::path::Path) -> String {
    let path = repo.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        format!("file:///{path}")
    } else {
        format!("file://{path}")
    }
}

fn create_copy(dir: &std::path::Path, repo: &str, copy: &std::path::Path) {
    svn(dir, "svnadmin", &["create", repo]);
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    svn(
        dir,
        "svn",
        &[
            "checkout",
            &repo_url(&dir.join(repo)),
            copy.to_str().unwrap(),
        ],
    );
}

#[test]
fn scope_follows_discovery_removal_addition_and_workspace_switches() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let copy = workspace.join("copy");
    let plain = temp.path().join("plain");
    create_copy(temp.path(), "repo", &copy);
    fs::create_dir(&plain).unwrap();
    let mut plugin = Plugin::start(&workspace, &temp.path().join("state"));
    let managed = plugin.next("winc/setScope")["params"].clone();
    let roots = managed["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert!(std::path::Path::new(roots[0].as_str().unwrap()).ends_with("workspace/copy"));
    assert_eq!(managed["exclude"], json!([]));
    plugin.open_changes();

    plugin.click("changes", "refresh");
    let refreshed = plugin.until(|frame| {
        assert_ne!(
            frame["method"], "winc/setScope",
            "unchanged scope was sent again: {frame}"
        );
        frame["method"] == "winc/render" && frame["params"]["page"] == "changes"
    });
    let empty = json!({"roots":[],"exclude":[]});
    plugin.row_action(first_repo(&refreshed), "remove-repo");
    assert_eq!(plugin.next("winc/setScope")["params"], empty);
    plugin.notify("winc/action", json!({"action":"add-repo"}));
    let prompt = plugin.next("winc/showInput");
    plugin.answer(&prompt, json!({"value":copy}));
    assert_eq!(plugin.next("winc/setScope")["params"], managed);

    plugin.notify("winc/workspaceChanged", json!({"path":plain}));
    assert_eq!(plugin.next("winc/setScope")["params"], empty);
    plugin.notify("winc/workspaceChanged", json!({"path":workspace}));
    assert_eq!(plugin.next("winc/setScope")["params"], managed);
    plugin.finish();
}

#[test]
fn repository_scan_depth_limits_discovery_and_updates_immediately() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    create_copy(temp.path(), "shallow-repo", &workspace.join("shallow"));
    create_copy(
        temp.path(),
        "deep-repo",
        &workspace.join("projects/team/deep"),
    );
    let mut plugin = Plugin::start_initialized(
        &workspace,
        &temp.path().join("state"),
        json!({"settings":{"repositoryScanDepth":1}}),
    );
    let check_scope = |frame: Value, expected: &[&str]| {
        let roots = frame["params"]["roots"].as_array().unwrap();
        assert_eq!(roots.len(), expected.len(), "{frame}");
        for path in expected {
            assert!(
                roots
                    .iter()
                    .any(|root| { std::path::Path::new(root.as_str().unwrap()).ends_with(path) }),
                "missing {path}: {frame}"
            );
        }
    };
    check_scope(plugin.next("winc/setScope"), &["workspace/shallow"]);
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"repositoryScanDepth":3}}),
    );
    check_scope(
        plugin.next("winc/setScope"),
        &["workspace/shallow", "workspace/projects/team/deep"],
    );
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"repositoryScanDepth":1}}),
    );
    check_scope(plugin.next("winc/setScope"), &["workspace/shallow"]);
    plugin.finish();
}

#[test]
fn inline_blame_tracks_edits_and_restores_after_full_file_blame() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let file = copy.join("lines.txt");
    fs::write(&file, "first\nsecond\n").unwrap();
    svn(&copy, "svn", &["add", "lines.txt"]);
    svn(&copy, "svn", &["commit", "-m", "first revision"]);
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    assert_eq!(
        plugin.next("winc/watchSelection")["params"]["enabled"],
        true
    );
    plugin.notify(
        "winc/documentOpened",
        json!({
            "document":7,"revision":1,"path":file,"text":"first\nsecond\n"
        }),
    );
    let caret = |plugin: &mut Plugin, revision, line| {
        plugin.notify(
            "winc/selectionChanged",
            json!({
                "document":7,"revision":revision,
                "selections":[{"start":{"line":line,"column":1},"end":{"line":line,"column":1}}]
            }),
        );
    };
    let note = |plugin: &Plugin, line| {
        let frame = no_auth_prompt(plugin, |frame| {
            if frame["method"] != "winc/setDecorations" {
                return false;
            }
            assert_ne!(
                frame["params"]["items"],
                json!([]),
                "cleared while typing or moving"
            );
            frame["params"]["items"][0]["line"] == line
        });
        assert_eq!(frame["params"]["items"].as_array().unwrap().len(), 1);
        frame["params"]["items"][0].clone()
    };
    caret(&mut plugin, 1, 1);
    let first = note(&plugin, 1);
    assert_eq!(first["id"], "svn-r1");
    assert_eq!(first["color"], "muted");
    assert!(first.get("tone").is_none());
    assert_eq!(first["menu"][0]["id"], "log");
    assert!(first["tooltip"].as_str().unwrap().contains("r1"));
    caret(&mut plugin, 1, 2);
    assert_eq!(note(&plugin, 2)["id"], "svn-r1");

    plugin.notify(
        "winc/documentChanged",
        json!({
            "document":7,"revision":2,"text":"local\nfirst\nsecond\n","modified":true
        }),
    );
    no_auth_prompt(&plugin, |frame| {
        assert_ne!(
            frame["method"], "winc/setDecorations",
            "cleared before the new caret"
        );
        frame["method"] == "winc/setLineMarks" && frame["params"]["revision"] == 2
    });
    caret(&mut plugin, 2, 1);
    let uncommitted = note(&plugin, 1);
    assert_eq!(uncommitted["text"], "Uncommitted changes");
    assert_eq!(uncommitted["color"], "muted");
    assert!(uncommitted.get("tone").is_none());
    caret(&mut plugin, 2, 3);
    assert_eq!(note(&plugin, 3)["id"], "svn-r1");

    let action = json!({"action":"blame","context":{"path":file}});
    plugin.notify("winc/action", action.clone());
    let full = plugin.next("winc/setDecorations");
    assert_eq!(full["params"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(full["params"]["items"][0]["color"], "muted");
    caret(&mut plugin, 2, 2);
    plugin.notify("winc/action", action);
    assert_eq!(
        plugin.next("winc/setDecorations")["params"]["items"],
        json!([])
    );
    assert_eq!(note(&plugin, 2)["id"], "svn-r1");

    fs::write(&file, "new base\nsecond\n").unwrap();
    svn(&copy, "svn", &["commit", "-m", "second revision"]);
    plugin.notify("winc/filesChanged", json!({"files":[{"path":file}]}));
    plugin.notify(
        "winc/documentChanged",
        json!({
            "document":7,"revision":3,"text":"new base\nsecond\n","modified":false
        }),
    );
    caret(&mut plugin, 3, 1);
    no_auth_prompt(&plugin, |frame| {
        frame["method"] == "winc/setDecorations" && frame["params"]["items"][0]["id"] == "svn-r2"
    });
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"inlineBlame":false}}),
    );
    assert_eq!(
        plugin.next("winc/setDecorations")["params"]["items"],
        json!([])
    );
    plugin.finish();
}

#[test]
fn line_marks_send_baselines_to_capable_hosts_and_clear_them_on_detach() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let (small, large) = (copy.join("small.txt"), copy.join("large.txt"));
    fs::write(&small, "base\n").unwrap();
    fs::write(&large, "this base is bigger than the test limit\n").unwrap();
    svn(&copy, "svn", &["add", "small.txt", "large.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);

    let mut plugin = Plugin::start_with_capabilities(
        &copy,
        &temp.path().join("state"),
        "en-US",
        json!({"limits":{"lineBaselineBytes":16}}),
    );
    let line_marks = |plugin: &Plugin, id, revision| {
        plugin.until(|frame| {
            frame["method"] == "winc/setLineMarks"
                && frame["params"]["document"] == id
                && frame["params"]["revision"] == revision
        })["params"]
            .clone()
    };
    plugin.notify(
        "winc/documentOpened",
        json!({
            "document":7,"revision":1,"path":small,"text":"base\n"
        }),
    );
    let initial = line_marks(&plugin, 7, 1);
    assert_eq!(
        initial["baseline"],
        json!({"title":"SVN BASE","text":"base\n"})
    );
    assert_eq!(initial["marks"], json!([]));
    plugin.notify(
        "winc/documentChanged",
        json!({
            "document":7,"revision":2,"text":"local only\n","modified":true
        }),
    );
    plugin.notify(
        "winc/documentOpened",
        json!({
            "document":8,"revision":1,"path":large,"text":"unsaved\n","modified":true
        }),
    );
    let fallback = plugin.until(|frame| {
        if frame["method"] != "winc/setLineMarks" {
            return false;
        }
        assert_ne!(
            frame["params"]["document"], 7,
            "resent marks for the same baseline"
        );
        frame["params"]["document"] == 8 && frame["params"]["revision"] == 1
    })["params"]
        .clone();
    assert!(fallback.get("baseline").is_none());
    assert_eq!(
        fallback["marks"][0],
        json!({"kind":"modified","start":1,"end":1})
    );
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"ignoredRepositories":"copy"}}),
    );
    let cleared = line_marks(&plugin, 7, 2);
    assert_eq!(cleared.get("baseline"), Some(&Value::Null));
    assert_eq!(cleared["marks"], json!([]));
    plugin.finish();
}

#[test]
fn svn_dock_pages_close_when_the_project_changes_or_loses_its_last_working_copy() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let next = temp.path().join("next");
    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    for (copy, repository, message) in [
        (&first, "repo-a", "first project commit"),
        (&next, "repo-b", "next project commit"),
    ] {
        create_copy(temp.path(), repository, copy);
        fs::write(copy.join("readme.txt"), message).unwrap();
        svn(copy, "svn", &["add", "readme.txt"]);
        svn(copy, "svn", &["commit", "-m", message]);
    }
    fs::write(next.join("readme.txt"), "local change").unwrap();
    let mut plugin = Plugin::start(&first, &temp.path().join("state"));
    let show_docks = |plugin: &mut Plugin, revision: &str, layout_icon: &str| {
        plugin.notify("winc/pageOpened", json!({"page":"history"}));
        let log = plugin.settled("history");
        assert_eq!(
            page_node(&log, "log-entries")["items"][0]["text"],
            format!("r1 · {revision}")
        );
        assert_eq!(page_node(&log, "log-path-layout")["icon"], layout_icon);
        plugin.notify("winc/pageOpened", json!({"page":"output"}));
        plugin.render("output")
    };
    let output = show_docks(&mut plugin, "first project commit", "winc:folder");
    assert!(output["params"]["nodes"].to_string().contains("first"));
    plugin.click("history", "log-path-layout");
    let tree = plugin.settled("history");
    assert_eq!(page_node(&tree, "log-path-layout")["icon"], "winc:list");

    // Keep alwaysVisible enabled during a project switch. It must not retain project-specific tabs.
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"alwaysVisible":true}}),
    );
    plugin.status("first · r0");
    plugin.notify("winc/workspaceChanged", json!({"path":next}));
    plugin.hidden_workspace_pages();
    plugin.until(|frame| {
        assert!(
            frame["method"] != "winc/render" || frame["params"]["page"] == "changes",
            "unexpected dock render: {frame}"
        );
        frame["method"] == "winc/setStatus" && frame["params"]["text"] == "next · r0 (1)"
    });
    for page in ["history", "output"] {
        plugin.notify("winc/pageClosed", json!({"page":page}));
    }
    let fresh_output = show_docks(&mut plugin, "next project commit", "winc:list");
    assert!(
        !fresh_output["params"]["nodes"]
            .to_string()
            .contains("first")
    );

    plugin.notify("winc/settingsChanged", json!({"settings":{}}));
    plugin.status("next · r0 (1)");
    fs::rename(next.join(".svn"), temp.path().join("saved-metadata")).unwrap();
    plugin.notify("winc/filesChanged", json!({"rescan":true}));
    plugin.hidden_workspace_pages();
    let cleared = plugin.next("winc/setBadge");
    assert_eq!(cleared["params"], json!({"page":"changes","badge":0}));
    plugin.until(|frame| frame["method"] == "winc/setStatus" && frame["params"]["text"].is_null());

    plugin.notify("winc/workspaceChanged", json!({"path":plain}));
    plugin.hidden_workspace_pages();
    let cleared = plugin.next("winc/setBadge");
    assert_eq!(cleared["params"], json!({"page":"changes","badge":0}));
    plugin.finish();
}

const TEST_SVN_PASSWORD: &str = "fixture-svn-secret-71";

struct AuthServer(std::process::Child, std::net::SocketAddr);

impl AuthServer {
    fn start(root: &std::path::Path) -> Self {
        use std::{
            net::{TcpListener, TcpStream},
            time::{Duration, Instant},
        };

        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        drop(socket);
        let server = Command::new("svnserve")
            .current_dir(root)
            .args([
                "-d",
                "--foreground",
                "--listen-host",
                "127.0.0.1",
                "--listen-port",
                &address.port().to_string(),
                "--root",
                ".",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let server = Self(server, address);
        let deadline = Instant::now() + Duration::from_secs(4);
        while TcpStream::connect(address).is_err() {
            assert!(Instant::now() < deadline, "svnserve did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        server
    }

    fn checkout(&self, repository: &str, copy: &std::path::Path, password: &str) {
        use std::io::Write;
        let mut client = Command::new("svn")
            .args([
                "checkout",
                "--non-interactive",
                "--no-auth-cache",
                "--username",
                "fixture",
                "--password-from-stdin",
                &format!("svn://{}/{repository}", self.1),
            ])
            .arg(copy)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(client.stdin.take().unwrap(), "{password}").unwrap();
        let result = client.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

impl Drop for AuthServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn secure_repository(root: &std::path::Path, name: &str, realm: &str, password: &str) {
    let seed = root.join("seeds").join(name);
    create_copy(root, name, &seed);
    fs::write(seed.join("client.txt"), "before\n").unwrap();
    svn(&seed, "svn", &["add", "client.txt"]);
    svn(&seed, "svn", &["commit", "-m", "seed"]);
    fs::write(seed.join("client.txt"), "after\n").unwrap();
    svn(&seed, "svn", &["commit", "-m", "remote revision"]);
    let config = root.join(name).join("conf");
    fs::write(config.join("svnserve.conf"), format!("[general]\nanon-access = none\nauth-access = write\npassword-db = passwd\nauthz-db = authz\nrealm = {realm}\n")).unwrap();
    fs::write(
        config.join("passwd"),
        format!("[users]\nfixture = {password}\n"),
    )
    .unwrap();
    fs::write(config.join("authz"), "[/]\nfixture = rw\n").unwrap();
}

fn auth_available() -> bool {
    available() && Command::new("svnserve").arg("--version").output().is_ok()
}

fn no_auth_prompt(plugin: &Plugin, mut accept: impl FnMut(&Value) -> bool) -> Value {
    plugin.until(|frame| {
        assert!(
            !frame.to_string().contains(TEST_SVN_PASSWORD),
            "credential appeared in a plugin message"
        );
        assert!(
            !matches!(
                frame["method"].as_str(),
                Some("winc/showInput" | "winc/showPick")
            ),
            "unexpected prompt: {frame}"
        );
        accept(frame)
    })
}

fn auth_notice(plugin: &Plugin, message: &str) -> Value {
    no_auth_prompt(plugin, |frame| {
        if frame["method"] != "winc/notify" {
            return false;
        }
        assert!(
            frame["params"]["message"]
                .as_str()
                .unwrap()
                .starts_with(message),
            "{frame}"
        );
        true
    })
}

fn authenticate(plugin: &mut Plugin, repository: &str, prefilled: &str, password: &str) {
    let user = plugin.next("winc/showInput");
    assert_eq!(
        user["params"]["title"],
        format!("SVN username · {repository}")
    );
    assert_eq!(user["params"]["value"], prefilled);
    assert_input_prompt(&user, "Username", "Enter your SVN username");
    plugin.answer(&user, json!({"value":"fixture"}));
    let ask = plugin.next("winc/showInput");
    assert_eq!(ask["params"]["password"], true);
    assert_eq!(ask["params"]["value"], "");
    assert_input_prompt(&ask, "Password", "Enter your SVN password");
    plugin.answer(&ask, json!({"value":password}));
    let remember = plugin.next("winc/showPick");
    plugin.answer(&remember, json!({"index":1}));
}

#[test]
fn svnserve_inline_blame_retries_after_foreground_and_background_login() {
    if !auth_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    secure_repository(root, "repo", "Inline blame login", TEST_SVN_PASSWORD);
    let repo = repo_url(&root.join("repo"));
    svn(
        root,
        "svn",
        &[
            "copy",
            &format!("{repo}/client.txt"),
            &format!("{repo}/peer.txt"),
            "-m",
            "copy fixture",
        ],
    );
    let server = AuthServer::start(root);
    let copy = root.join("copy");
    server.checkout("repo", &copy, TEST_SVN_PASSWORD);
    for foreground in [false, true] {
        let state = root.join(if foreground {
            "foreground"
        } else {
            "background"
        });
        let mut plugin = Plugin::start(&copy, &state);
        plugin.notify(
            "winc/documentOpened",
            json!({
                "document":7,"revision":1,"path":copy.join("client.txt"),"text":"after\n"
            }),
        );
        plugin.notify(
            "winc/selectionChanged",
            json!({
                "document":7,"revision":1,
                "selections":[{"start":{"line":1,"column":1},"end":{"line":1,"column":1}}]
            }),
        );

        if foreground {
            let peer = copy.join("peer.txt");
            plugin.notify(
                "winc/documentOpened",
                json!({
                    "document":8,"revision":1,"path":peer,"text":"after\n"
                }),
            );
            plugin.notify(
                "winc/action",
                json!({"action":"blame","context":{"path":peer}}),
            );
        } else {
            plugin.notify("winc/pageOpened", json!({"page":"history"}));
            no_auth_prompt(&plugin, |frame| {
                find_node(&frame["params"]["nodes"], "log-auth-required").is_some()
            });
            plugin.click("history", "log-refresh");
        }
        authenticate(&mut plugin, "copy", "", TEST_SVN_PASSWORD);

        // The host hasn't moved the caret or sent a new document revision since login.
        let decoration = no_auth_prompt(&plugin, |frame| {
            frame["method"] == "winc/setDecorations" && frame["params"]["document"] == 7
        });
        assert_eq!(decoration["params"]["items"][0]["id"], "svn-r2");
        assert_eq!(decoration["params"]["items"][0]["color"], "muted");
        plugin.finish();
    }
}

#[test]
fn svnserve_restored_history_waits_for_a_refresh_and_handles_expired_interaction() {
    if !auth_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let plain = root.join("plain");
    fs::create_dir(&plain).unwrap();
    secure_repository(root, "repo", "Restored history realm", TEST_SVN_PASSWORD);
    let server = AuthServer::start(root);
    let copy = root.join("copy");
    server.checkout("repo", &copy, TEST_SVN_PASSWORD);
    let mut plugin = Plugin::start(&plain, &root.join("state"));
    plugin.notify("winc/workspaceChanged", json!({"path":copy}));
    plugin.hidden_workspace_pages();

    let hint = "SVN authentication required. Click Refresh to sign in.";
    for (tab, page) in [(10, "history"), (11, "history-tab")] {
        if tab == 11 {
            plugin.notify("winc/workspaceChanged", json!({"path":plain}));
            plugin.hidden_workspace_pages();
            plugin.notify("winc/workspaceChanged", json!({"path":copy}));
            plugin.hidden_workspace_pages();
        }
        plugin.notify(
            "winc/pageOpened",
            json!({"page":page,"tab":tab,"width":800,"height":400}),
        );
        let paused = no_auth_prompt(&plugin, |frame| {
            assert_ne!(frame["method"], "winc/notify", "{frame}");
            find_node(&frame["params"]["nodes"], "log-auth-required").is_some()
        });
        assert_eq!(paused["params"]["page"], page);
        assert_eq!(page_node(&paused, "log-auth-required")["text"], hint);
        assert_eq!(page_node(&paused, "log-refresh")["disabled"], false);
        assert!(find_node(&paused["params"]["nodes"], "log-loading").is_none());
    }

    plugin.click("history-tab", "log-refresh");
    let input = plugin.next("winc/showInput");
    assert_eq!(input["params"]["title"], "SVN username · copy");
    // The host returns this code when the five-second grant expires during a network request.
    protocol::write(&mut plugin.input, &json!({
        "jsonrpc":"2.0","id":input["id"],"error":{"code":-32004,"message":"winc/showInput 只在点击插件、运行动作或打开其页面之后的 5 秒内有效，且只能用一次"}
    })).unwrap();
    assert_eq!(auth_notice(&plugin, hint)["params"]["level"], "info");
    let paused = no_auth_prompt(&plugin, |frame| {
        assert_ne!(frame["method"], "winc/notify", "{frame}");
        find_node(&frame["params"]["nodes"], "log-auth-required").is_some()
    });
    assert_eq!(page_node(&paused, "log-auth-required")["text"], hint);
    assert!(find_node(&paused["params"]["nodes"], "cancel-job").is_none());
    assert!(find_node(&paused["params"]["nodes"], "log-loading").is_none());

    plugin.click("history-tab", "log-refresh");
    authenticate(&mut plugin, "copy", "", TEST_SVN_PASSWORD);
    let log = plugin.settled("history-tab");
    assert!(find_node(&log["params"]["nodes"], "log-auth-required").is_none());
    assert_eq!(
        page_node(&log, "log-entries")["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A fresh project-open can still load silently using the authenticated session.
    plugin.notify("winc/workspaceChanged", json!({"path":plain}));
    plugin.hidden_workspace_pages();
    plugin.notify("winc/workspaceChanged", json!({"path":copy}));
    plugin.hidden_workspace_pages();
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","tab":12,"width":800,"height":400}),
    );
    let cached = no_auth_prompt(&plugin, |frame| {
        assert_ne!(frame["method"], "winc/notify", "{frame}");
        find_node(&frame["params"]["nodes"], "log-entries").is_some()
    });
    assert!(find_node(&cached["params"]["nodes"], "log-auth-required").is_none());

    // Export consumes the click grant for saveFile; its successful selection allows authentication.
    fs::write(
        root.join("repo/conf/passwd"),
        "[users]\nfixture = new-archive-password\n",
    )
    .unwrap();
    plugin.click("history", "log-export-zip");
    let save = plugin.next("winc/saveFile");
    let archive = root.join("export.zip");
    plugin.answer(&save, json!(archive));
    let input = plugin.next("winc/showInput");
    protocol::write(
        &mut plugin.input,
        &json!({
            "jsonrpc":"2.0","id":input["id"],"error":{"code":-32004,"message":"expired showInput"}
        }),
    )
    .unwrap();
    assert_eq!(
        auth_notice(
            &plugin,
            "SVN authentication required. Retry the operation to sign in."
        )["params"]["level"],
        "info"
    );
    assert!(!archive.exists());
    plugin.settled("history");
    plugin.click("history", "log-export-zip");
    let save = plugin.next("winc/saveFile");
    plugin.answer(&save, json!(archive));
    authenticate(&mut plugin, "copy", "fixture", "new-archive-password");
    assert_eq!(plugin.next("winc/notify")["params"]["level"], "info");
    assert!(archive.is_file());
    plugin.finish();
}

#[test]
fn svnserve_session_credentials_cross_repositories_log_and_diff_jobs() {
    if !auth_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let workspace = root.join("working");
    fs::create_dir_all(&workspace).unwrap();
    for repository in ["admin", "api", "app"] {
        secure_repository(root, repository, "Company realm", TEST_SVN_PASSWORD);
    }
    let server = AuthServer::start(root);
    for repository in ["admin", "api", "app"] {
        server.checkout(repository, &workspace.join(repository), TEST_SVN_PASSWORD);
    }
    let mut plugin = Plugin::start(&workspace, &root.join("state"));
    plugin.open_changes();
    plugin.click("changes", "update");
    authenticate(&mut plugin, "admin", "", TEST_SVN_PASSWORD);
    auth_notice(&plugin, "Updated 3 working copies");

    plugin.click("changes", "history");
    let open = no_auth_prompt(&plugin, |frame| frame["method"] == "winc/runCommand");
    plugin.answer(&open, json!({"ran":true}));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":400}),
    );
    let history = no_auth_prompt(&plugin, |frame| {
        find_node(&frame["params"]["nodes"], "log-changes").is_some()
    });
    let file = &page_node(&history, "log-changes")["items"][0];
    plugin.notify(
        "winc/click",
        json!({"page":"history","id":"log-changes","item":file["id"]}),
    );
    let diff = no_auth_prompt(&plugin, |frame| frame["method"] == "winc/showDiff");
    assert_eq!(diff["params"]["left"]["text"], "before\n");
    assert_eq!(diff["params"]["right"]["text"], "after\n");
    plugin.answer(&diff, json!({}));

    let replacement = "fixture-rotated-secret-29";
    for repository in ["admin", "api", "app"] {
        fs::write(
            root.join(repository).join("conf/passwd"),
            format!("[users]\nfixture = {replacement}\n"),
        )
        .unwrap();
    }
    plugin.click("changes", "update");
    authenticate(&mut plugin, "admin", "fixture", replacement);
    auth_notice(&plugin, "Updated 3 working copies");

    // Even identical credentials must be explicitly supplied for a separate realm on this server.
    secure_repository(root, "other", "Separate realm", replacement);
    server.checkout("other", &workspace.join("other"), replacement);
    plugin.notify("winc/filesChanged", json!({"rescan":true}));
    no_auth_prompt(&plugin, |frame| {
        find_node(&frame["params"]["nodes"], "repository")
            .is_some_and(|select| select["options"][4] == "other")
    });
    plugin.notify(
        "winc/change",
        json!({"page":"changes","id":"repository","property":"value","value":4}),
    );
    plugin.click("changes", "update");
    authenticate(&mut plugin, "other", "", replacement);
    auth_notice(&plugin, "Updated the working copy");

    fs::write(root.join("admin/conf/authz"), "[/]\nfixture =\n").unwrap();
    plugin.notify(
        "winc/change",
        json!({"page":"changes","id":"repository","property":"value","value":1}),
    );
    plugin.click("changes", "update");
    let denied = no_auth_prompt(&plugin, |frame| frame["method"] == "winc/notify");
    assert_eq!(denied["params"]["level"], "error");
    assert!(
        denied["params"]["message"]
            .as_str()
            .unwrap()
            .contains("Couldn't update from SVN: admin (Access forbidden)"),
        "{denied}"
    );
    plugin.click("changes", "manage");
    pick_label(&mut plugin, "SVN output");
    let open = plugin.next("winc/runCommand");
    plugin.answer(&open, json!({"ran":true}));
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    assert!(output.contains("SVN access forbidden · admin"), "{output}");
    assert!(!output.contains(TEST_SVN_PASSWORD) && !output.contains(replacement));
    plugin.finish();
}

#[test]
fn history_parallel_log_retries_through_one_svnserve_login_for_multiple_repositories() {
    if !auth_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let workspace = root.join("working");
    fs::create_dir(&workspace).unwrap();
    let realm = format!(
        "Log fixture {}",
        root.file_name().unwrap().to_string_lossy()
    );
    for repository in ["alpha", "beta"] {
        secure_repository(root, repository, &realm, TEST_SVN_PASSWORD);
    }
    let server = AuthServer::start(root);
    for repository in ["alpha", "beta"] {
        server.checkout(repository, &workspace.join(repository), TEST_SVN_PASSWORD);
    }

    let mut plugin = Plugin::start(&workspace, &root.join("state"));
    plugin.open_changes();
    plugin.click("changes", "history");
    let open = no_auth_prompt(&plugin, |frame| frame["method"] == "winc/runCommand");
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":400}),
    );
    plugin.answer(&open, json!({"ran":true}));
    authenticate(&mut plugin, "alpha", "", TEST_SVN_PASSWORD);
    let history = no_auth_prompt(&plugin, |frame| {
        assert_ne!(frame["method"], "winc/notify", "{frame}");
        find_node(&frame["params"]["nodes"], "log-entries").is_some()
    });
    let rows = page_node(&history, "log-entries")["items"]
        .as_array()
        .unwrap();
    assert_eq!(rows.len(), 4);
    for repository in ["alpha", "beta"] {
        let entries = rows
            .iter()
            .filter(|row| row["detail"].as_str().unwrap().ends_with(repository));
        let titles: Vec<_> = entries.map(|row| row["text"].as_str().unwrap()).collect();
        assert_eq!(titles, ["r2 · remote revision", "r1 · seed"]);
    }

    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = no_auth_prompt(&plugin, |frame| {
        frame["method"] == "winc/render" && frame["params"]["page"] == "output"
    });
    let logs: Vec<_> = output["params"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str())
        .flat_map(str::lines)
        .filter(|line| line.starts_with("$ svn log --xml --verbose --limit 40 -r "))
        .map(|line| {
            line.split_once(" · ")
                .unwrap()
                .0
                .rsplit('/')
                .next()
                .unwrap()
        })
        .collect();
    // Each repository challenges once, then succeeds with the shared login.
    // The discarded parallel attempts never appear in the command log.
    assert_eq!(
        logs,
        ["beta@HEAD", "beta@HEAD", "alpha@HEAD", "alpha@HEAD"],
        "{output}"
    );
    plugin.finish();
}

#[test]
fn history_parallel_cat_retries_through_one_svnserve_login() {
    if !auth_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let copy = root.join("copy");
    let realm = format!(
        "Diff fixture {}",
        root.file_name().unwrap().to_string_lossy()
    );
    secure_repository(root, "repo", &realm, TEST_SVN_PASSWORD);
    let config = root.join("repo/conf/svnserve.conf");
    let restricted = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        restricted.replace("anon-access = none", "anon-access = read"),
    )
    .unwrap();
    fs::write(root.join("repo/conf/authz"), "[/]\n* = r\nfixture = rw\n").unwrap();
    let server = AuthServer::start(root);
    server.checkout("repo", &copy, TEST_SVN_PASSWORD);

    let mut plugin = Plugin::start(&copy, &root.join("state"));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":400}),
    );
    let history = no_auth_prompt(&plugin, |frame| {
        find_node(&frame["params"]["nodes"], "log-changes").is_some()
    });
    let file = group(page_node(&history, "log-changes"), "client.txt");
    // Let the history load anonymously, then require credentials for both cat commands.
    fs::write(&config, restricted).unwrap();
    plugin.notify(
        "winc/click",
        json!({"page":"history","id":"log-changes","item":file["id"]}),
    );
    authenticate(&mut plugin, "copy", "", TEST_SVN_PASSWORD);
    let diff = no_auth_prompt(&plugin, |frame| frame["method"] == "winc/showDiff");
    assert_eq!(diff["params"]["left"]["text"], "before\n");
    assert_eq!(diff["params"]["right"]["text"], "after\n");
    plugin.answer(&diff, json!({}));

    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = no_auth_prompt(&plugin, |frame| {
        frame["method"] == "winc/render" && frame["params"]["page"] == "output"
    });
    let cats: Vec<_> = revision_cat_lines(&output)
        .into_iter()
        .map(|line| line.split_ascii_whitespace().nth(4).unwrap())
        .collect();
    // The abandoned parallel attempts stay out of the log. The serial left side
    // runs once to challenge and once after login; the right side reuses the session.
    assert_eq!(cats, ["2", "1", "1"], "{output}");
    plugin.finish();
}

#[test]
fn svnserve_dismissing_authentication_stops_subsequent_batch_streams() {
    if !auth_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let workspace = root.join("working");
    fs::create_dir_all(&workspace).unwrap();
    for (repository, realm) in [("admin", "Realm A"), ("app", "Realm B")] {
        secure_repository(root, repository, realm, TEST_SVN_PASSWORD);
    }
    let server = AuthServer::start(root);
    for repository in ["admin", "app"] {
        server.checkout(repository, &workspace.join(repository), TEST_SVN_PASSWORD);
    }
    let mut plugin = Plugin::start(&workspace, &root.join("state"));
    plugin.open_changes();
    for id in ["update", "incoming-check", "history"] {
        plugin.click("changes", id);
        if id == "history" {
            let open = plugin.next("winc/runCommand");
            plugin.answer(&open, json!({"ran":true}));
            plugin.notify("winc/pageOpened", json!({"page":"history"}));
        }
        let user = plugin.next("winc/showInput");
        assert_eq!(user["params"]["title"], "SVN username · admin");
        if id == "incoming-check" {
            plugin.answer(&user, json!({"value":"fixture"}));
            let password = plugin.next("winc/showInput");
            plugin.answer(&password, json!({"value":null}));
        } else {
            plugin.answer(&user, json!({"value":null}));
        }
        let cancelled = auth_notice(&plugin, "SVN authentication cancelled");
        assert_eq!(cancelled["params"]["level"], "info");
    }
    plugin.click("changes", "manage");
    pick_label(&mut plugin, "SVN output");
    let open = plugin.next("winc/runCommand");
    plugin.answer(&open, json!({"ran":true}));
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output");
    let commands: Vec<_> = output["params"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str())
        .flat_map(str::lines)
        .filter(|line| {
            [
                "$ svn update",
                "$ svn status -u",
                "$ svn log --xml --verbose",
            ]
            .iter()
            .any(|command| line.starts_with(command))
        })
        .collect();
    assert_eq!(commands.len(), 3, "{output}");
    assert!(
        commands.iter().all(|line| line.contains("admin")),
        "{output}"
    );
    plugin.finish();
}

#[test]
fn svn_http_403_is_reported_without_asking_for_credentials() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Duration,
    };

    if !available() {
        return;
    }
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    let peer = std::thread::spawn(move || {
        let (mut client, _) = socket.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = Vec::new();
        let mut byte = [0];
        while !request.ends_with(b"\r\n\r\n") && request.len() < 32_768 {
            client.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        assert!(request.starts_with(b"OPTIONS /restricted "));
        client
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
    });
    let temp = tempfile::tempdir().unwrap();
    let mut plugin = Plugin::start(temp.path(), &temp.path().join("state"));
    plugin.click("changes", "checkout");
    enter(
        &mut plugin,
        &format!("http://{address}/restricted"),
        "Repository URL",
        "e.g. https://svn.example.com/repo/trunk",
    );
    enter(
        &mut plugin,
        temp.path().join("checkout").to_str().unwrap(),
        "Destination directory",
        "Enter an absolute path to a new or empty directory",
    );
    let error = auth_notice(&plugin, "Access forbidden");
    assert_eq!(
        error["params"],
        json!({"level":"error","message":"Access forbidden"})
    );
    peer.join().unwrap();
    plugin.finish();
}

#[test]
fn nested_svn_annotations_and_sidebar_actions_use_the_real_working_copy() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let left = workspace.join("left/copy");
    let right = workspace.join("right/copy");
    create_copy(temp.path(), "left-repo", &left);
    create_copy(temp.path(), "right-repo", &right);
    fs::write(workspace.join(".git"), "gitdir: fixture").unwrap();
    for name in ["one.txt", "two.txt", "keep.txt"] {
        fs::write(left.join(name), "base\n").unwrap();
    }
    svn(&left, "svn", &["add", "one.txt", "two.txt", "keep.txt"]);
    svn(&left, "svn", &["commit", "-m", "seed tracked files"]);
    fs::write(right.join("right.txt"), "right repository\n").unwrap();
    svn(&right, "svn", &["add", "right.txt"]);
    svn(&right, "svn", &["commit", "-m", "seed right copy"]);
    svn(&left, "svn", &["changelist", "demo", "one.txt", "two.txt"]);
    svn(&left, "svn", &["changelist", "keep", "keep.txt"]);
    for name in ["one.txt", "two.txt", "keep.txt", "new.txt"] {
        fs::write(left.join(name), "updated\n").unwrap();
    }

    let mut plugin = Plugin::start(&workspace, &temp.path().join("state"));
    let file_marks = plugin.next("winc/setFileMarks");
    assert!(
        file_marks["params"]["marks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mark| mark["kind"] == "modified"
                && mark["path"].as_str().unwrap().ends_with("one.txt"))
    );
    let status = plugin.next("winc/setStatus");
    assert_eq!(status["params"]["text"], "2 repos · 4 changes");
    assert_eq!(status["params"]["icon"], "icons/svn.svg");
    let tooltip = status["params"]["tooltip"].as_str().unwrap();
    let names = |parent: &str| format!("{parent}{}copy", std::path::MAIN_SEPARATOR);
    let (left_name, right_name) = (names("left"), names("right"));
    assert_eq!(
        tooltip,
        format!(
            "{left_name} · r0 · 4 changes · 0 conflicts · ↓0\n\
                 {right_name} · r0 · 0 changes · 0 conflicts · ↓0\n\
                 Click to manage SVN working copies"
        )
    );
    // Activation is authoritative even before documentOpened, and follows already-open tabs.
    let active = |id, file| json!({"document":id,"path":file,"remote":null});
    plugin.notify("winc/activeEditorChanged", active(31, left.join("one.txt")));
    plugin.status(&format!("{left_name} · r0 (4)"));
    plugin.notify(
        "winc/activeEditorChanged",
        active(32, right.join("right.txt")),
    );
    plugin.status(&format!("{right_name} · r0"));
    plugin.notify("winc/activeEditorChanged", active(31, left.join("one.txt")));
    plugin.status(&format!("{left_name} · r0 (4)"));
    plugin.notify(
        "winc/activeEditorChanged",
        active(33, workspace.join("plain.txt")),
    );
    plugin.status("2 repos · 4 changes");
    plugin.notify("winc/activeEditorChanged", active(31, left.join("one.txt")));
    plugin.status(&format!("{left_name} · r0 (4)"));
    plugin.notify(
        "winc/activeEditorChanged",
        json!({"document":null,"plugin":"winc.svn","page":"history-tab","tab":34}),
    );
    plugin.status("2 repos · 4 changes");
    plugin.notify(
        "winc/documentOpened",
        json!({"document":31,"revision":1,"path":left.join("one.txt"),"text":"updated\n"}),
    );
    let line_marks = plugin.next("winc/setLineMarks");
    assert_eq!(line_marks["params"]["document"], 31);
    assert_eq!(line_marks["params"]["marks"][0]["kind"], "modified");

    plugin.notify(
        "winc/pageOpened",
        json!({"page":"changes","width":288,"height":500}),
    );
    let render = plugin.render("changes");
    assert_eq!(page_node(&render, "changes-scroll")["grow"], true);
    assert_eq!(page_node(&render, "repository")["compact"], true);
    assert_eq!(page_node(&render, "repository")["icon"], "winc:folder");
    for (id, icon) in [
        ("update", "winc:sync"),
        ("incoming-check", "winc:download"),
        ("history", "winc:history"),
        ("path-layout", "winc:folder"),
        ("toggle-fold-all", "icons/collapse-all.svg"),
        ("refresh", "winc:refresh"),
        ("manage", "icons/more.svg"),
    ] {
        let button = page_node(&render, id);
        assert_eq!(button["icon"], icon);
        assert_eq!(button["compact"], true);
        assert!(button["tooltip"].is_string());
    }
    let labels = page_node(&render, "repository")["options"]
        .as_array()
        .unwrap();
    let left_name: std::path::PathBuf = ["left", "copy"].into_iter().collect();
    let right_name: std::path::PathBuf = ["right", "copy"].into_iter().collect();
    assert_eq!(labels, &[json!("All"), json!(left_name), json!(right_name)]);
    let repos = page_node(&render, "changes-tree")["items"]
        .as_array()
        .unwrap();
    assert_eq!(repos.len(), 2);
    assert_eq!(repos[0]["text"], json!(left_name));
    let quiet = &repos[1];
    assert_eq!(quiet["id"], "quiet-repositories");
    assert_eq!(quiet["text"], "Repositories without changes");
    assert_eq!(quiet["count"], 1);
    assert_eq!(quiet["expanded"], false);
    assert!(quiet.get("checked").is_none());
    let quiet_repo = &quiet["items"][0];
    assert_eq!(quiet_repo["text"], json!(right_name));
    assert_eq!(quiet_repo["icon"], "winc:folder");
    assert!(quiet_repo.get("count").is_none());
    let message = page_node(&render, "message");
    assert_eq!(message["multiline"], true);
    assert_eq!(
        message["placeholder"],
        if cfg!(target_os = "macos") {
            "Commit message (⌘↩)"
        } else {
            "Commit message (Ctrl+Enter)"
        }
    );
    assert_eq!(page_node(&render, "commit")["icon"], "winc:git-commit");
    assert_eq!(page_node(&render, "commit")["primary"], true);
    assert_eq!(page_node(&render, "messages")["icon"], "winc:clock");
    let card = page_node(&render, "commit-card");
    assert_eq!(card["type"], "box");
    assert!(card.get("style").is_none());
    assert_eq!(card["gap"], 6);
    assert_eq!(card["children"][0], json!({"type":"separator"}));
    assert_eq!(card["children"][1]["id"], "message");
    assert!(find_node(&card["children"], "commit").is_some());
    assert_eq!(render["params"]["nodes"][0]["id"], "changes-toolbar");
    assert!(find_node(&render["params"]["nodes"], "changes-context").is_none());
    assert_eq!(
        page_node(&render, "incoming-check")["icon"],
        "winc:download"
    );

    plugin.notify(
        "winc/pageResized",
        json!({"page":"changes","width":151,"height":500}),
    );
    let tight = plugin.settled("changes");
    assert_eq!(
        page_node(&tight, "changes-toolbar")["children"][0]["id"],
        "repository-picker"
    );
    plugin.click("changes", "repository-picker");
    pick_label(&mut plugin, right_name.to_str().unwrap());
    let picked = plugin.settled("changes");
    assert_eq!(first_repo(&picked), quiet_repo);
    assert_eq!(
        page_node(&picked, "changes-tree")["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    plugin.click("changes", "repository-picker");
    pick_label(&mut plugin, "All repositories");
    plugin.until(|frame| {
        find_node(&frame["params"]["nodes"], "changes-tree")
            .is_some_and(|tree| tree["items"].as_array().unwrap().len() == 2)
    });
    plugin.notify(
        "winc/pageResized",
        json!({"page":"changes","width":288,"height":500}),
    );
    plugin.settled("changes");

    let rows = &page_node(&render, "changes-tree")["items"][0]["items"];
    let group = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "demo")
        .unwrap();
    let keep = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "keep")
        .unwrap();
    let untracked = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "Unversioned")
        .unwrap();
    let tracked_id = group["items"][0]["id"].clone();
    let new_id = untracked["items"][0]["id"].clone();
    let group_id = group["id"].as_str().unwrap();
    let keep_id = keep["id"].as_str().unwrap();
    for checked in [true, false] {
        plugin.notify("winc/change",json!({"page":"changes","id":"changes-tree","item":group_id,"property":"checked","value":checked}));
        let render = plugin.render("changes");
        let groups = page_node(&render, "changes-tree")["items"][0]["items"]
            .as_array()
            .unwrap();
        let changed = groups.iter().find(|row| row["id"] == group_id).unwrap();
        let unaffected = groups.iter().find(|row| row["id"] == keep_id).unwrap();
        assert_eq!(changed["checked"], checked);
        assert!(
            changed["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["checked"] == checked)
        );
        assert_eq!(unaffected["checked"], false);
        assert_eq!(
            page_node(&render, "commit")["text"],
            if checked { "Commit (2)" } else { "Commit (0)" }
        );
    }

    plugin.notify(
        "winc/click",
        json!({"page":"changes","id":"changes-tree","item":tracked_id}),
    );
    let diff = plugin.next("winc/showDiff");
    assert_eq!(diff["params"]["left"]["title"], "BASE");
    assert_eq!(diff["params"]["right"]["title"], "Working copy");
    assert_eq!(diff["params"]["left"]["text"], "base\n");
    plugin.answer(&diff, json!({}));
    plugin.notify(
        "winc/treeAction",
        json!({"page":"changes","id":"changes-tree","action":"open-file","item":tracked_id}),
    );
    assert!(
        plugin.next("winc/openFile")["params"]["path"]
            .as_str()
            .unwrap()
            .ends_with("one.txt")
    );
    plugin.notify(
        "winc/click",
        json!({"page":"changes","id":"changes-tree","item":new_id}),
    );
    assert!(
        plugin.next("winc/openFile")["params"]["path"]
            .as_str()
            .unwrap()
            .ends_with("new.txt")
    );

    plugin.notify(
        "winc/action",
        json!({"action":"diff","context":{"target":"file","path":left.join("one.txt")}}),
    );
    let diff = plugin.next("winc/showDiff");
    assert_eq!(diff["params"]["left"]["text"], "base\n");
    plugin.answer(&diff, json!({}));
    plugin.notify(
        "winc/action",
        json!({"action":"revert","context":{"target":"file","path":left.join("one.txt")}}),
    );
    let confirm = plugin.next("winc/showPick");
    plugin.answer(&confirm, json!({"index":1}));
    plugin.render("changes");
    assert_eq!(fs::read_to_string(left.join("one.txt")).unwrap(), "base\n");

    plugin.notify(
        "winc/action",
        json!({"action":"folder-history","context":{"target":"folder","path":left}}),
    );
    let open = plugin.next("winc/runCommand");
    assert_eq!(open["params"]["command"], "page:winc.svn.history");
    plugin.answer(&open, json!({"ran":true}));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":560,"height":300}),
    );
    let log = plugin.settled("history");
    assert_eq!(log["params"]["width"], "full");
    assert_eq!(page_node(&log, "log-repository")["value"], 1);
    let filter = page_node(&log, "log-clear-path");
    assert_eq!(filter["icon"], "winc:clean");
    assert_eq!(filter["tooltip"], "Clear path filter");
    let header = page_node(&log, "log-header")["children"]
        .as_array()
        .unwrap();
    assert_eq!(header.len(), 1);
    let toolbar = &header[0]["children"];
    assert_eq!(toolbar[3]["id"], "log-move-view");
    assert_eq!(&toolbar[4], filter);
    assert_eq!(toolbar[5]["text"], ".");
    let columns = page_node(&log, "log-columns");
    assert_eq!(columns["children"][0]["maxHeight"], 260);
    assert_eq!(columns["children"][1]["maxHeight"], 260);
    let entries = page_node(&log, "log-entries");
    assert_eq!(entries["items"].as_array().unwrap().len(), 1);
    assert!(
        entries["items"][0]["text"]
            .as_str()
            .unwrap()
            .contains("seed tracked files")
    );
    assert!(
        entries["items"][0]["detail"]
            .as_str()
            .unwrap()
            .ends_with(left_name.to_str().unwrap())
    );
    assert_eq!(entries["selected"], "rev:0");
    assert_eq!(page_node(&log, "log-detail")["style"], "card");
    assert_eq!(page_node(&log, "log-changes")["items"][0]["mark"], "added");
    plugin.notify(
        "winc/pageResized",
        json!({"page":"history","width":559,"height":300}),
    );
    let stacked = plugin.render("history");
    assert!(find_node(&stacked["params"]["nodes"], "log-columns").is_none());
    assert_eq!(page_node(&stacked, "log-entries")["selected"], "rev:0");
    let header = page_node(&stacked, "log-header")["children"]
        .as_array()
        .unwrap();
    assert_eq!(header.len(), 2);
    assert_eq!(header[0]["children"].as_array().unwrap().len(), 4);
    assert_eq!(&header[1]["children"][0], filter);
    assert_eq!(header[1]["children"][1]["text"], ".");
    plugin.click("history", "log-clear-path");
    let left_log = plugin.settled("history");
    assert!(find_node(&left_log["params"]["nodes"], "log-clear-path").is_none());
    assert_eq!(page_node(&left_log, "log-repository")["value"], 1);
    assert_eq!(
        page_node(&left_log, "log-entries")["items"],
        entries["items"]
    );
    plugin.click("history", "log-path-layout");
    let tree = plugin.settled("history");
    assert_eq!(page_node(&tree, "log-path-layout")["icon"], "winc:list");
    plugin.notify(
        "winc/change",
        json!({"page":"history","id":"log-repository","property":"value","value":2}),
    );
    let right_log = plugin.settled("history");
    assert_eq!(page_node(&right_log, "log-entries")["selected"], "rev:0");
    assert_eq!(
        page_node(&right_log, "log-path-layout")["icon"],
        "winc:list"
    );
    assert!(
        page_node(&right_log, "log-detail")["children"]
            .to_string()
            .contains("seed right copy")
    );
    plugin.finish();
}

#[test]
fn svn_batch_update_and_cleanup_continue_after_a_bad_repository() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let bad = workspace.join("alpha");
    let good = workspace.join("beta");
    let writer = temp.path().join("writer");
    create_copy(temp.path(), "bad-repo", &bad);
    create_copy(temp.path(), "good-repo", &good);
    svn(
        temp.path(),
        "svn",
        &[
            "checkout",
            &repo_url(&temp.path().join("good-repo")),
            writer.to_str().unwrap(),
        ],
    );
    fs::create_dir(writer.join("nested")).unwrap();
    fs::write(writer.join("received.txt"), "incoming\n").unwrap();
    svn(&writer, "svn", &["add", "received.txt", "nested"]);
    svn(&writer, "svn", &["commit", "-m", "incoming update"]);
    fs::rename(
        temp.path().join("bad-repo"),
        temp.path().join("unavailable"),
    )
    .unwrap();

    let mut plugin = Plugin::start(&workspace, &temp.path().join("state"));
    plugin.notify("winc/pageOpened", json!({"page":"changes"}));
    let clean = plugin.render("changes");
    let quiet = quiet_group(&clean).unwrap();
    assert_eq!(quiet["count"], 2);
    assert_eq!(quiet["expanded"], true);
    plugin.click("changes", "update");
    let notice = plugin.next("winc/notify");
    assert_eq!(notice["params"]["level"], "error");
    let message = notice["params"]["message"].as_str().unwrap();
    assert!(
        message.contains("Updated 1/2 working copies") && message.contains("alpha"),
        "{message}"
    );
    assert_eq!(
        fs::read_to_string(good.join("received.txt")).unwrap(),
        "incoming\n"
    );

    fs::write(writer.join("nested/next.txt"), "next update\n").unwrap();
    fs::write(writer.join("outside.txt"), "separate path\n").unwrap();
    svn(&writer, "svn", &["add", "nested/next.txt", "outside.txt"]);
    svn(&writer, "svn", &["commit", "-m", "scoped folder update"]);
    let folder = good.join("nested");
    plugin.notify(
        "winc/action",
        json!({
            "action":"folder-update","context":{"target":"folder","path":folder}
        }),
    );
    notice_text(&plugin, "Updated the working copy");
    assert_eq!(
        fs::read_to_string(folder.join("next.txt")).unwrap(),
        "next update\n"
    );
    assert!(!good.join("outside.txt").exists());
    plugin.notify(
        "winc/action",
        json!({
            "action":"folder-cleanup","context":{"target":"folder","path":folder}
        }),
    );
    notice_text(&plugin, "Cleaned up the working copy");

    let db = bad.join(".svn/wc.db");
    fs::rename(&db, temp.path().join("bad-wc-backup.db")).unwrap();
    fs::write(db, "invalid test database").unwrap();
    plugin.click("changes", "manage");
    let menu = plugin.next("winc/showPick");
    plugin.answer(&menu, json!({"index":4}));
    let cleanup = plugin.next("winc/notify");
    assert!(
        cleanup["params"]["message"]
            .as_str()
            .unwrap()
            .contains("Cleaned up 1/2 working copies"),
        "{cleanup}"
    );

    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output");
    assert_eq!(output["params"]["width"], "full");
    assert_eq!(output["params"]["nodes"][0]["center"], true);
    assert!(find_node(&output["params"]["nodes"], "checkout").is_none());
    assert!(find_node(&output["params"]["nodes"], "add-repo").is_none());
    assert_eq!(page_node(&output, "clear-output")["icon"], "winc:clean");
    assert_eq!(page_node(&output, "history")["icon"], "winc:history");
    let payload = output["params"].to_string();
    assert!(
        payload.contains("Cleaned up 1/2 working copies")
            && payload.contains("alpha")
            && payload.contains("beta"),
        "{output}"
    );
    let subfolder = std::path::Path::new("beta").join("nested");
    assert!(
        output["params"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| {
                node["text"].as_str().is_some_and(|record| {
                    let prefix = format!("{} · ", subfolder.display());
                    record.starts_with("$ svn cleanup")
                        && record.contains(&prefix)
                        && record.ends_with(" ms · exit 0")
                        && !record.contains('\n')
                })
            }),
        "{output}"
    );
    let records = output["params"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str());
    assert!(
        records.clone().any(|line| {
            line.starts_with("$ svn status --xml")
                && !line.contains('\n')
                && line.contains(" ms · exit 0 · ")
                && line.ends_with(" bytes")
        }),
        "{output}"
    );
    assert!(
        records.clone().any(|record| {
            record.starts_with("$ svn update")
                && record.split_once('\n').is_some_and(|(head, stderr)| {
                    head.ends_with(" ms · exit 1") && stderr.contains("svn:")
                })
                && !record.ends_with('\n')
        }),
        "{output}"
    );
    plugin.click("output", "clear-output");
    let cleared = plugin.render("output");
    assert_eq!(page_node(&cleared, "clear-output")["disabled"], true);
    assert!(cleared["params"]["nodes"].to_string().contains("0 entries"));
    assert!(
        cleared["params"]["nodes"]
            .to_string()
            .contains("SVN command output will appear here.")
    );
    plugin.finish();
}

#[cfg(unix)]
#[test]
fn svn_error_notices_summarize_file_revert_and_batch_failures() {
    use std::os::unix::fs::PermissionsExt;

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let alpha = workspace.join("alpha");
    let beta = workspace.join("beta");
    create_copy(temp.path(), "repo-alpha", &alpha);
    create_copy(temp.path(), "repo-beta", &beta);
    let file = alpha.join("edit.txt");
    fs::write(&file, "base\n").unwrap();
    svn(&alpha, "svn", &["add", "edit.txt"]);
    svn(&alpha, "svn", &["commit", "-m", "base"]);
    fs::write(&file, "local edit\n").unwrap();
    fs::write(alpha.join("untracked.txt"), "new\n").unwrap();

    let executable = temp.path().join("fixture-svn");
    fs::write(
        &executable,
        r#"#!/bin/sh
case "$1" in
    add)
        printf '%s\n' "svn: E155015: '$PWD/edit.txt' remains in conflict" >&2 ;;
    revert)
        printf '%s\n' "svn: E155004: Working copy locked at '$PWD'" >&2 ;;
    update)
        if [ -f .svn/use-other-error ]; then
            printf '%s\n' 'svn: E170013: Unable to connect to the fixture' >&2
        else
            printf '%s\n' "svn: E155004: Working copy locked at '$PWD'" >&2
        fi ;;
    *) exec svn "$@" ;;
esac
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();

    let mut plugin = Plugin::start_localized(&workspace, &temp.path().join("state"), "zh-CN");
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"svnPath":executable}}),
    );
    let changes = plugin.open_changes();
    let assert_error = |plugin: &Plugin, reason| {
        let notice = plugin.next("winc/notify");
        assert_eq!(notice["params"], json!({"level":"error","message":reason}));
    };
    plugin.row_action(&group(first_repo(&changes), "未受控")["items"][0], "add");
    assert_error(&plugin, "存在未解决的冲突");
    plugin.notify(
        "winc/action",
        json!({"action":"revert","context":{"target":"file","path":file}}),
    );
    confirm(&mut plugin);
    assert_error(&plugin, "未能还原改动：工作副本已锁定，请先执行清理");
    assert_eq!(fs::read_to_string(&file).unwrap(), "local edit\n");

    plugin.click("changes", "update");
    assert_error(
        &plugin,
        "未能更新：alpha, beta（工作副本已锁定，请先执行清理）",
    );
    fs::write(beta.join(".svn/use-other-error"), "").unwrap();
    plugin.click("changes", "update");
    assert_error(&plugin, "未能更新：alpha, beta。详见 SVN 输出。");

    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    for raw in ["svn: E155015:", "svn: E155004:", "svn: E170013:"] {
        assert!(output.contains(raw), "{output}");
    }
    plugin.finish();
}

#[cfg(unix)]
#[test]
fn svn_commit_reports_the_real_hook_reason_and_keeps_the_raw_output() {
    use std::os::unix::fs::PermissionsExt;

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let file = copy.join("edit.txt");
    fs::write(&file, "base\n").unwrap();
    svn(&copy, "svn", &["add", "edit.txt"]);
    svn(&copy, "svn", &["commit", "-m", "base"]);
    fs::write(&file, "local edit\n").unwrap();

    let hook = temp.path().join("repo/hooks/pre-commit");
    let reason = "Record a ticket number in the commit message.";
    fs::write(
        &hook,
        format!("#!/bin/sh\nprintf '%s\\n' '{reason}' >&2\nexit 1\n"),
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let changes = plugin.open_changes();
    plugin.checked(&group(first_repo(&changes), "Changes")["items"][0], true);
    plugin.notify(
        "winc/submit",
        json!({"page":"changes","id":"message","value":"draft"}),
    );
    confirm(&mut plugin);
    let notice = plugin.next("winc/notify");
    assert_eq!(
        notice["params"],
        json!({"level":"error","message":format!("Couldn't finish the SVN commit: {reason}")})
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "local edit\n");

    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    assert!(
        output.contains("svn: E165001:")
            && output.contains("details follow")
            && output.contains(reason),
        "{output}"
    );
    plugin.finish();
}

fn first_repo(render: &Value) -> &Value {
    let first = &page_node(render, "changes-tree")["items"][0];
    if first["id"] == "quiet-repositories" {
        &first["items"][0]
    } else {
        first
    }
}

fn quiet_group(render: &Value) -> Option<&Value> {
    find_node(&render["params"]["nodes"], "changes-tree")?["items"]
        .as_array()?
        .last()
        .filter(|row| row["id"] == "quiet-repositories")
}

fn group<'a>(repo: &'a Value, title: &str) -> &'a Value {
    repo["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == title)
        .unwrap_or_else(|| panic!("missing {title}: {repo}"))
}

fn assert_text_menu(row: &Value, ids: &[&str]) {
    let items = row["menu"].as_array().unwrap();
    assert_eq!(items.len(), ids.len(), "{row}");
    for (item, id) in items.iter().zip(ids) {
        assert_eq!(item["id"], *id);
        assert!(item["title"].is_string());
        assert!(item.get("icon").is_none(), "{item}");
    }
}

fn confirm(plugin: &mut Plugin) {
    let ask = plugin.next("winc/showPick");
    plugin.answer(&ask, json!({"index":1}));
}

#[test]
fn revert_confirmation_uses_the_dialog_or_the_legacy_picker() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let relative = std::path::PathBuf::from(
        "nested-folder-name-long-enough-to-exercise-the-confirmation-title",
    )
    .join("working-file-with-a-name-that-should-stay-in-the-details.txt");
    let file = copy.join(&relative);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "pristine\n").unwrap();
    svn(
        &copy,
        "svn",
        &["add", "--parents", relative.to_str().unwrap()],
    );
    svn(&copy, "svn", &["commit", "-m", "fixture"]);

    for modern in [true, false] {
        fs::write(&file, "local edit\n").unwrap();
        let state = temp.path().join(if modern { "modern" } else { "legacy" });
        let capabilities = if modern {
            json!({"requests":["winc/showConfirm"]})
        } else {
            json!({"requests":["winc/showPick"]})
        };
        let mut plugin = Plugin::start_with_capabilities(&copy, &state, "en-US", capabilities);
        plugin.open_changes();
        let revert = json!({"action":"revert","context":{"target":"file","path":file}});
        for confirmed in [false, true] {
            plugin.notify("winc/action", revert.clone());
            let request = plugin.until(|frame| {
                matches!(
                    frame["method"].as_str(),
                    Some("winc/showConfirm" | "winc/showPick")
                )
            });
            assert_eq!(fs::read_to_string(&file).unwrap(), "local edit\n");
            let params = &request["params"];
            assert_eq!(params["title"], "Revert local changes?");
            if modern {
                assert_eq!(request["method"], "winc/showConfirm");
                assert_eq!(params["confirm"], "Revert");
                assert_eq!(params["destructive"], true);
                let detail = params["detail"].as_str().unwrap();
                assert!(detail.contains(relative.to_str().unwrap()), "{detail}");
                assert!(detail.contains("\n\nLocal changes"), "{detail}");
                plugin.answer(&request, json!({"confirmed":confirmed}));
            } else {
                assert_eq!(request["method"], "winc/showPick");
                assert_eq!(params["items"][0]["label"], "Cancel");
                assert_eq!(params["items"][1]["label"], "Revert");
                assert!(
                    params["items"][1]["detail"]
                        .as_str()
                        .unwrap()
                        .contains(relative.to_str().unwrap())
                );
                plugin.answer(&request, json!({"index":usize::from(confirmed)}));
            }
        }
        plugin.next("winc/notify");
        assert_eq!(fs::read_to_string(&file).unwrap(), "pristine\n");
        plugin.finish();
    }
}

#[test]
fn unversioned_items_require_confirmation_before_permanent_deletion() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    fs::write(copy.join("scheduled.txt"), "versioned\n").unwrap();
    svn(&copy, "svn", &["add", "scheduled.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    svn(&copy, "svn", &["delete", "scheduled.txt"]);

    let file = copy.join("scratch.txt");
    let folder = copy.join("scratch-dir");
    let staged_while_open = copy.join("staged.txt");
    let vanished = copy.join("vanished.txt");
    fs::write(&file, "discard me\n").unwrap();
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("nested.txt"), "nested\n").unwrap();
    fs::write(&staged_while_open, "keep me\n").unwrap();
    fs::write(&vanished, "removed separately\n").unwrap();

    let mut plugin = Plugin::start_with_capabilities(
        &copy,
        &temp.path().join("state"),
        "en-US",
        json!({"requests":["winc/showConfirm"]}),
    );
    let initial = plugin.open_changes();
    let repo = first_repo(&initial);
    let scheduled = group(group(repo, "Changes"), "scheduled.txt");
    assert_eq!(scheduled["mark"], "deleted");
    assert_text_menu(scheduled, &["diff", "file-history", "changelist", "revert"]);
    let unversioned = group(repo, "Unversioned");
    let scratch = group(unversioned, "scratch.txt");
    assert_text_menu(
        scratch,
        &["open-file", "add", "ignore", "delete-unversioned"],
    );
    assert_eq!(scratch["menu"][3]["title"], "Delete");
    let scratch_dir = group(unversioned, "scratch-dir");
    assert_text_menu(
        scratch_dir,
        &["open-file", "add", "ignore", "delete-unversioned"],
    );

    // A menu action queued for a file that was already scheduled is a no-op.
    plugin.row_action(scheduled, "delete");
    plugin.notify("winc/pageOpened", json!({"page":"changes"}));
    let render_without_confirmation = |plugin: &Plugin| {
        plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/showConfirm", "{frame}");
            assert_ne!(frame["method"], "winc/notify", "{frame}");
            frame["method"] == "winc/render" && frame["params"]["page"] == "changes"
        })
    };
    render_without_confirmation(&plugin);

    fs::remove_file(&vanished).unwrap();
    plugin.row_action(group(unversioned, "vanished.txt"), "delete-unversioned");
    let refreshed = render_without_confirmation(&plugin);
    assert!(
        !page_node(&refreshed, "changes-tree")
            .to_string()
            .contains("vanished.txt")
    );

    plugin.checked(scratch, true);
    plugin.settled("changes");
    let delete = |plugin: &mut Plugin, row: &Value| {
        plugin.row_action(row, "delete-unversioned");
        let request = plugin.next("winc/showConfirm");
        assert_eq!(
            request["params"]["title"],
            "Permanently delete this unversioned item?"
        );
        assert_eq!(request["params"]["confirm"], "Delete");
        assert_eq!(request["params"]["destructive"], true);
        request
    };
    let ask = delete(&mut plugin, scratch);
    assert!(ask["params"]["detail"].as_str().unwrap().contains("scratch.txt\n\nThis item will be permanently deleted from disk without moving it to the Trash."));
    plugin.answer(&ask, json!({"confirmed":false}));
    let cancelled = plugin.open_changes();
    assert_eq!(fs::read_to_string(&file).unwrap(), "discard me\n");
    assert_eq!(page_node(&cancelled, "commit")["text"], "Commit (1)");

    let ask = delete(&mut plugin, scratch);
    plugin.answer(&ask, json!({"confirmed":true}));
    let refreshed = plugin.settled("changes");
    assert!(!file.exists());
    assert!(
        !page_node(&refreshed, "changes-tree")
            .to_string()
            .contains("scratch.txt")
    );
    assert_eq!(page_node(&refreshed, "commit")["text"], "Commit (0)");

    let ask = delete(&mut plugin, scratch_dir);
    assert!(ask["params"]["detail"].as_str().unwrap().contains("scratch-dir\n\nThis folder and all its contents will be permanently deleted from disk without moving them to the Trash."));
    assert!(folder.join("nested.txt").is_file());
    plugin.answer(&ask, json!({"confirmed":true}));
    let refreshed = plugin.settled("changes");
    assert!(!folder.exists());
    assert!(
        !page_node(&refreshed, "changes-tree")
            .to_string()
            .contains("scratch-dir")
    );

    let ask = delete(&mut plugin, group(unversioned, "staged.txt"));
    svn(&copy, "svn", &["add", "staged.txt"]);
    plugin.answer(&ask, json!({"confirmed":true}));
    let refreshed = plugin.settled("changes");
    assert_eq!(fs::read_to_string(staged_while_open).unwrap(), "keep me\n");
    assert_eq!(
        group(group(first_repo(&refreshed), "Changes"), "staged.txt")["mark"],
        "added"
    );
    plugin.finish();
}

#[test]
#[cfg(any(unix, windows))]
fn deleting_an_unversioned_symlink_preserves_the_external_directory() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "outside the working copy\n").unwrap();
    let link = copy.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_dir(&outside, &link) {
        if error.raw_os_error() == Some(1314) {
            // Windows requires Developer Mode or permission to create symlinks.
            return;
        }
        panic!("create directory symlink: {error}");
    }

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let initial = plugin.open_changes();
    let row = group(group(first_repo(&initial), "Unversioned"), "link");
    plugin.row_action(row, "delete-unversioned");
    let ask = plugin.next("winc/showPick");
    assert_eq!(ask["params"]["items"][0]["label"], "Cancel");
    assert_eq!(ask["params"]["items"][1]["label"], "Delete");
    assert!(
        ask["params"]["items"][1]["detail"]
            .as_str()
            .unwrap()
            .contains("This item will be permanently deleted from disk")
    );
    plugin.answer(&ask, json!({"index":1}));
    let refreshed = plugin.settled("changes");
    assert_eq!(
        link.symlink_metadata().unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(
        !page_node(&refreshed, "changes-tree")
            .to_string()
            .contains("Unversioned")
    );
    assert_eq!(
        fs::read_to_string(outside.join("keep.txt")).unwrap(),
        "outside the working copy\n"
    );
    plugin.finish();
}

#[test]
fn unversioned_deletion_protects_nested_and_new_working_copies() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let url = repo_url(&temp.path().join("repo"));
    fs::create_dir(copy.join("container")).unwrap();
    svn(&copy, "svn", &["checkout", &url, "container/nested"]);
    fs::create_dir(copy.join("scratch")).unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let initial = plugin.open_changes();
    let unversioned = group(first_repo(&initial), "Unversioned");
    plugin.row_action(group(unversioned, "container"), "delete-unversioned");
    plugin.until(|frame| {
        assert_ne!(frame["method"], "winc/showPick", "{frame}");
        frame["method"] == "winc/render" && frame["params"]["page"] == "changes"
    });
    assert!(copy.join("container/nested/.svn/wc.db").is_file());

    plugin.row_action(group(unversioned, "scratch"), "delete-unversioned");
    let ask = plugin.next("winc/showPick");
    svn(&copy, "svn", &["checkout", &url, "scratch"]);
    plugin.answer(&ask, json!({"index":1}));
    let refreshed = plugin.settled("changes");
    assert!(copy.join("scratch/.svn/wc.db").is_file());
    assert_eq!(
        group(group(first_repo(&refreshed), "Unversioned"), "scratch")["mark"],
        "untracked"
    );
    plugin.finish();
}

#[test]
#[cfg(unix)]
fn unversioned_deletion_keeps_the_plugin_responsive_during_revalidation() {
    use std::os::unix::fs::PermissionsExt;

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let file = copy.join("scratch.txt");
    fs::write(&file, "unversioned\n").unwrap();
    let hold = copy.join(".hold-status");
    fs::write(&hold, "").unwrap();
    let wrapper = temp.path().join("held-svn");
    fs::write(
        &wrapper,
        "#!/bin/sh\nif [ \"$1\" = status ] && [ \"$4\" = immediates ]; then\n  while [ -f .hold-status ]; do sleep 0.05; done\nfi\nexec svn \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"svnPath":wrapper}}),
    );
    let initial = plugin.open_changes();
    let row = group(group(first_repo(&initial), "Unversioned"), "scratch.txt");
    plugin.row_action(row, "delete-unversioned");
    confirm(&mut plugin);
    plugin.status("Deleting unversioned item (copy)…");
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    plugin.render("output");
    assert!(file.is_file());
    fs::remove_file(hold).unwrap();
    plugin.settled("changes");
    assert!(!file.exists());
    plugin.finish();
}

#[test]
fn recent_commit_messages_preview_the_body_and_restore_the_original_text() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let state = temp.path().join("state");
    fs::create_dir(&state).unwrap();
    let multiline = "\r\n  修复保存逻辑  \r\n\r\n  保留原来的换行\r\n  补充测试  \r\n";
    let single = "Update documentation";
    fs::write(
        state.join("repositories.json"),
        json!({copy.to_str().unwrap(): {"messages":[multiline,single]}}).to_string(),
    )
    .unwrap();

    let mut plugin = Plugin::start(&copy, &state);
    let changes = plugin.open_changes();
    assert_eq!(page_node(&changes, "messages")["disabled"], false);
    plugin.click("changes", "messages");
    let picker = plugin.next("winc/showPick");
    assert_eq!(
        picker["params"],
        json!({"title":"Recent commit messages","items":[
            {"label":"修复保存逻辑","detail":"保留原来的换行 · 补充测试"},
            {"label":single}
        ]})
    );
    plugin.answer(&picker, json!({"index":0}));
    assert_eq!(
        plugin.next("winc/setInput")["params"],
        json!({"page":"changes","id":"message","value":multiline})
    );
    plugin.finish();
}

#[test]
fn commit_auto_adds_only_checked_items_and_rejects_a_new_conflict() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let edit = copy.join("edit.txt");
    fs::write(&edit, "base\n").unwrap();
    svn(&copy, "svn", &["add", "edit.txt"]);
    svn(&copy, "svn", &["commit", "-m", "base"]);
    let peer = temp.path().join("peer");
    svn(
        temp.path(),
        "svn",
        &[
            "checkout",
            &repo_url(&temp.path().join("repo")),
            peer.to_str().unwrap(),
        ],
    );
    fs::write(&edit, "changed\n").unwrap();
    fs::write(copy.join("include.txt"), "include\n").unwrap();
    fs::write(copy.join("keep.txt"), "keep local\n").unwrap();
    fs::create_dir(copy.join("new-dir")).unwrap();
    fs::write(copy.join("new-dir/nested.txt"), "nested\n").unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let first = plugin.open_changes();
    let repo = first_repo(&first);
    let new = group(repo, "Unversioned");
    assert_eq!(new["checked"], false);
    assert!(
        new["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["checked"] == false)
    );
    plugin.checked(new, true);
    let all = plugin.settled("changes");
    assert_eq!(page_node(&all, "commit")["text"], "Commit (3)");
    let new = group(first_repo(&all), "Unversioned");
    let keep = new["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "keep.txt")
        .unwrap();
    plugin.checked(keep, false);
    plugin.settled("changes");
    plugin.checked(&group(repo, "Changes")["items"][0], true);
    let selected = plugin.settled("changes");
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (3)");
    plugin.notify(
        "winc/input",
        json!({"page":"changes","id":"message","value":"auto add selected"}),
    );

    // The editor has not seen a file watch notification yet. The preflight must read fresh SVN status.
    fs::write(peer.join("edit.txt"), "remote\n").unwrap();
    svn(&peer, "svn", &["commit", "-m", "remote first"]);
    svn(&copy, "svn", &["update", "--non-interactive"]);
    plugin.click("changes", "commit");
    confirm(&mut plugin);
    let blocked = plugin
        .until(|frame| frame["method"] == "winc/notify" && frame["params"]["level"] == "error");
    assert!(
        blocked["params"]["message"]
            .as_str()
            .unwrap()
            .contains("Resolve selected conflicts")
    );
    let status = svn(&copy, "svn", &["status"]);
    assert!(
        status
            .lines()
            .any(|line| line.starts_with('?') && line.ends_with("include.txt"))
    );
    assert!(!svn(&copy, "svn", &["log", "-r", "HEAD"]).contains("auto add selected"));

    // Resolving the conflict keeps the previous selection, including its untracked items.
    fs::write(&edit, "resolved\n").unwrap();
    svn(
        &copy,
        "svn",
        &["resolve", "--accept", "working", "edit.txt"],
    );
    plugin.click("changes", "refresh");
    plugin.settled("changes");
    plugin.click("changes", "commit");
    confirm(&mut plugin);
    let committed = plugin.until(|frame| {
        frame["method"] == "winc/notify" && frame["params"]["message"] == "Committed to SVN"
    });
    assert_eq!(committed["params"]["level"], "info");
    assert!(svn(&copy, "svn", &["log", "-v", "-r", "HEAD"]).contains("/new-dir/nested.txt"));
    assert!(svn(&copy, "svn", &["log", "-v", "-r", "HEAD"]).contains("/include.txt"));
    assert_eq!(
        svn(&copy, "svn", &["cat", "-r", "BASE", "edit.txt"]),
        "resolved\n"
    );
    let status = svn(&copy, "svn", &["status"]);
    assert!(
        status
            .lines()
            .any(|line| line.starts_with('?') && line.ends_with("keep.txt"))
    );
    plugin.finish();
}

#[test]
fn commit_schedules_only_selected_missing_paths() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let url = repo_url(&temp.path().join("repo"));
    fs::create_dir(copy.join("tree")).unwrap();
    for file in [
        "missing.txt",
        "edit.txt",
        "tree/remove.txt",
        "tree/keep.txt",
    ] {
        fs::write(copy.join(file), format!("base {file}\n")).unwrap();
    }
    svn(&copy, "svn", &["add", "missing.txt", "edit.txt", "tree"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    fs::remove_file(copy.join("missing.txt")).unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let submit = |plugin: &mut Plugin, message: &str| {
        plugin.notify(
            "winc/submit",
            json!({"page":"changes","id":"message","value":message}),
        );
        confirm(plugin);
        assert_eq!(
            plugin.next("winc/notify")["params"],
            json!({"message":"Committed to SVN","level":"info"}),
            "{message}"
        );
    };
    let initial = plugin.open_changes();
    let repo = first_repo(&initial);
    assert_eq!(repo["items"].as_array().unwrap().len(), 1);
    let missing = group(group(repo, "Changes"), "missing.txt");
    assert_eq!(missing["mark"], "deleted");
    assert_eq!(missing["checked"], false);
    assert_text_menu(
        missing,
        &["diff", "file-history", "changelist", "revert", "delete"],
    );
    assert_eq!(page_node(&initial, "commit")["text"], "Commit (0)");
    plugin.row_action(missing, "changelist");
    let prompt = plugin.next("winc/showInput");
    plugin.answer(&prompt, json!({"value":"review"}));
    let moved = plugin.settled("changes");
    let review = group(first_repo(&moved), "review");
    assert_text_menu(
        group(review, "missing.txt"),
        &[
            "diff",
            "file-history",
            "changelist",
            "unchangelist",
            "revert",
            "delete",
        ],
    );
    plugin.checked(review, true);
    let selected = plugin.settled("changes");
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (1)");
    plugin.click("changes", "refresh");
    let refreshed = plugin.settled("changes");
    let missing = group(group(first_repo(&refreshed), "review"), "missing.txt");
    assert_eq!(missing["checked"], true);

    plugin.click("changes", "generate-message");
    let request = plugin.next("winc/generateCommitMessage");
    let context = request["params"]["changes"].as_str().unwrap();
    assert!(context.contains("deleted missing.txt"), "{context}");
    assert!(
        context.contains("--- missing.txt\n+++ /dev/null\n-base missing.txt"),
        "{context}"
    );
    let status = svn(&copy, "svn", &["status", "--xml", "missing.txt"]);
    assert!(status.contains("item=\"missing\""), "{status}");
    assert!(status.contains("name=\"review\""), "{status}");
    plugin.answer(&request, json!({"message":"Remove missing file"}));
    plugin.settled("changes");
    submit(&mut plugin, "Remove missing file");
    let contents = svn(temp.path(), "svn", &["list", "-R", &url]);
    assert!(!contents.lines().any(|name| name == "missing.txt"));
    assert!(svn(&copy, "svn", &["status"]).trim().is_empty());

    fs::remove_dir_all(copy.join("tree")).unwrap();
    fs::write(copy.join("edit.txt"), "modified\n").unwrap();
    plugin.click("changes", "refresh");
    let refreshed = plugin.settled("changes");
    let repo = first_repo(&refreshed);
    assert_eq!(repo["items"].as_array().unwrap().len(), 1);
    let changes = group(repo, "Changes");
    assert_eq!(changes["count"], 4);
    let edit = group(changes, "edit.txt");
    assert_text_menu(
        edit,
        &[
            "diff",
            "open-file",
            "file-history",
            "changelist",
            "revert",
            "delete",
        ],
    );
    for name in ["tree", "keep.txt", "remove.txt"] {
        assert_eq!(group(changes, name)["checked"], false);
    }
    plugin.checked(changes, true);
    let selected = plugin.settled("changes");
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (4)");
    plugin.checked(changes, false);
    plugin.settled("changes");

    plugin.click("changes", "path-layout");
    let tree = plugin.settled("changes");
    let changes = group(first_repo(&tree), "Changes");
    let folder = group(changes, "tree");
    assert_eq!(folder["checked"], false);
    plugin.checked(folder, true);
    let selected = plugin.settled("changes");
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (2)");
    plugin.checked(group(folder, "keep.txt"), false);
    let selected = plugin.settled("changes");
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (1)");
    submit(&mut plugin, "Remove only the selected child");
    let contents = svn(temp.path(), "svn", &["list", "-R", &url]);
    assert!(!contents.lines().any(|name| name == "tree/remove.txt"));
    assert!(contents.lines().any(|name| name == "tree/keep.txt"));
    assert!(svn(&copy, "svn", &["status", "tree/keep.txt"]).starts_with('!'));
    assert_eq!(
        svn(&copy, "svn", &["cat", "-r", "BASE", "edit.txt"]),
        "base edit.txt\n"
    );

    // Committing a child doesn't advance the parent directory's base revision.
    svn(&copy, "svn", &["update", "tree"]);
    fs::remove_dir_all(copy.join("tree")).unwrap();
    plugin.click("changes", "refresh");
    let refreshed = plugin.settled("changes");
    let repo = first_repo(&refreshed);
    plugin.checked(repo, true);
    let all = plugin.settled("changes");
    assert_eq!(page_node(&all, "commit")["text"], "Commit (3)");
    let changes = group(first_repo(&all), "Changes");
    let edit = group(changes, "edit.txt");
    plugin.checked(edit, false);
    let only_missing = plugin.settled("changes");
    assert_eq!(page_node(&only_missing, "commit")["text"], "Commit (2)");
    plugin.checked(edit, true);
    let selected = plugin.settled("changes");
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (3)");
    submit(
        &mut plugin,
        "Remove missing directory and edit another file",
    );
    assert_eq!(
        svn(temp.path(), "svn", &["list", "-R", &url]).trim(),
        "edit.txt"
    );
    assert_eq!(
        svn(&copy, "svn", &["cat", "-r", "BASE", "edit.txt"]),
        "modified\n"
    );
    assert!(svn(&copy, "svn", &["status"]).trim().is_empty());
    plugin.finish();
}

#[test]
fn removal_checkboxes_follow_descendants_across_changelists_and_preserve_unchecked_files() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let url = repo_url(&temp.path().join("repo"));
    let retained = "missing/keep/inner/retained.txt";
    let scheduled = "deleted/nested/scheduled.txt";
    for path in [
        retained,
        scheduled,
        "missing/submit.txt",
        "missing/conflict.txt",
    ] {
        let file = copy.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "base\n").unwrap();
    }
    svn(&copy, "svn", &["add", "missing", "deleted"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    svn(temp.path(), "svn", &["checkout", &url, "peer"]);
    let peer = temp.path().join("peer");
    svn(&peer, "svn", &["delete", "missing/conflict.txt"]);
    svn(&peer, "svn", &["commit", "-m", "remove conflict victim"]);
    fs::write(copy.join("missing/conflict.txt"), "local edit\n").unwrap();
    svn(&copy, "svn", &["update"]);
    svn(&copy, "svn", &["changelist", "review", retained, scheduled]);

    let untracked = copy.join("deleted/local.txt");
    fs::write(&untracked, "keep unversioned\n").unwrap();
    svn(&copy, "svn", &["delete", "--keep-local", "deleted"]);
    fs::remove_dir_all(copy.join("missing")).unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let initial = plugin.open_changes();
    let repo = first_repo(&initial);
    let changes = group(repo, "Changes");
    let deleted = group(changes, "deleted");
    let missing = group(changes, "missing");
    let review = group(repo, "review");
    let deleted_child = group(review, "scheduled.txt");
    let missing_child = group(review, "retained.txt");

    plugin.checked(deleted, true);
    let selected = plugin.settled("changes");
    let repo = first_repo(&selected);
    assert_eq!(group(group(repo, "Changes"), "deleted")["checked"], true);
    assert_eq!(
        group(group(repo, "review"), "scheduled.txt")["checked"],
        true
    );
    assert_eq!(
        group(group(repo, "Unversioned"), "local.txt")["checked"],
        false
    );
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (2)");

    plugin.checked(deleted_child, false);
    let cleared = plugin.settled("changes");
    assert_eq!(
        group(group(first_repo(&cleared), "Changes"), "deleted")["checked"],
        false
    );
    assert_eq!(page_node(&cleared, "commit")["text"], "Commit (0)");

    plugin.checked(missing, true);
    let selected = plugin.settled("changes");
    let repo = first_repo(&selected);
    for name in ["missing", "keep", "inner", "submit.txt"] {
        assert_eq!(group(group(repo, "Changes"), name)["checked"], true);
    }
    assert_eq!(
        group(group(repo, "review"), "retained.txt")["checked"],
        true
    );
    let conflict = group(group(repo, "Conflicts"), "conflict.txt");
    assert_eq!(conflict["mark"], "conflict");
    assert!(conflict.get("checked").is_none());
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (5)");

    let assert_only_sibling = |frame: &Value| {
        let repo = first_repo(frame);
        let changes = group(repo, "Changes");
        for name in ["missing", "keep", "inner"] {
            assert_eq!(group(changes, name)["checked"], false);
        }
        assert_eq!(group(changes, "submit.txt")["checked"], true);
        assert_eq!(
            group(group(repo, "review"), "retained.txt")["checked"],
            false
        );
        assert_eq!(page_node(frame, "commit")["text"], "Commit (1)");
    };
    plugin.checked(missing_child, false);
    assert_only_sibling(&plugin.settled("changes"));

    plugin.checked(missing, true);
    plugin.settled("changes");
    plugin.click("changes", "path-layout");
    let tree = plugin.settled("changes");
    let folder = group(group(first_repo(&tree), "review"), "missing/keep/inner");
    assert_eq!(folder["checked"], true);
    plugin.checked(folder, false);
    let cleared = plugin.settled("changes");
    assert_eq!(page_node(&cleared, "commit")["text"], "Commit (1)");
    plugin.click("changes", "path-layout");
    assert_only_sibling(&plugin.settled("changes"));

    plugin.notify(
        "winc/submit",
        json!({"page":"changes","id":"message","value":"Remove just the selected sibling"}),
    );
    confirm(&mut plugin);
    assert_eq!(
        plugin.next("winc/notify")["params"]["message"],
        "Committed to SVN"
    );
    let contents = svn(temp.path(), "svn", &["list", "-R", &url]);
    assert!(!contents.lines().any(|name| name == "missing/submit.txt"));
    assert!(contents.lines().any(|name| name == retained));
    assert!(contents.lines().any(|name| name == scheduled));
    assert!(untracked.is_file());
    let status = svn(&copy, "svn", &["status", "--xml", "missing/conflict.txt"]);
    assert!(status.contains("tree-conflicted=\"true\""), "{status}");
    plugin.finish();
}

#[test]
fn changes_group_and_folder_revert_missing_and_other_nonconflicting_paths() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    let url = repo_url(&temp.path().join("repo"));
    create_copy(temp.path(), "repo", &copy);
    for folder in ["src", "gone"] {
        fs::create_dir(copy.join(folder)).unwrap();
    }
    for file in [
        "src/missing.txt",
        "src/conflict.txt",
        "src/modified.txt",
        "src/scheduled.txt",
        "gone/nested.txt",
    ] {
        fs::write(copy.join(file), format!("base {file}\n")).unwrap();
    }
    svn(&copy, "svn", &["add", "src", "gone"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    svn(temp.path(), "svn", &["checkout", &url, "peer"]);
    let peer = temp.path().join("peer");
    svn(&peer, "svn", &["delete", "src/conflict.txt"]);
    svn(
        &peer,
        "svn",
        &["commit", "-m", "delete conflict victim remotely"],
    );
    fs::write(copy.join("src/conflict.txt"), "local edit\n").unwrap();
    svn(&copy, "svn", &["update", "--non-interactive"]);
    fs::remove_file(copy.join("src/conflict.txt")).unwrap();
    let status = svn(&copy, "svn", &["status", "--xml", "src/conflict.txt"]);
    assert!(
        status.contains("item=\"missing\"") && status.contains("tree-conflicted=\"true\""),
        "{status}"
    );
    fs::remove_file(copy.join("src/missing.txt")).unwrap();
    fs::remove_dir_all(copy.join("gone")).unwrap();
    fs::write(copy.join("src/modified.txt"), "modified\n").unwrap();
    svn(&copy, "svn", &["delete", "src/scheduled.txt"]);

    let mut plugin = Plugin::start_with_capabilities(
        &copy,
        &temp.path().join("state"),
        "zh-CN",
        json!({"requests":["winc/showConfirm"]}),
    );
    let flat = plugin.open_changes();
    let repo = first_repo(&flat);
    let conflict = group(group(repo, "冲突"), "conflict.txt");
    assert_eq!(conflict["mark"], "conflict");
    assert!(conflict.get("checked").is_none());
    assert_eq!(repo["items"].as_array().unwrap().len(), 2);
    let changes = group(repo, "已修改");
    assert_eq!(changes["count"], 5);
    assert_eq!(group(changes, "scheduled.txt")["mark"], "deleted");
    plugin.checked(conflict, true);
    let rejected = plugin.settled("changes");
    assert_eq!(page_node(&rejected, "commit")["text"], "提交 (0)");
    assert!(
        group(group(first_repo(&rejected), "冲突"), "conflict.txt")
            .get("checked")
            .is_none()
    );

    plugin.click("changes", "path-layout");
    let tree = plugin.settled("changes");
    let changes = group(first_repo(&tree), "已修改");
    let folder = group(changes, "src");
    assert_text_menu(
        folder,
        &["folder-history", "changelist-group", "revert-group"],
    );
    plugin.row_action(folder, "revert-group");
    let prompt = plugin.next("winc/showConfirm");
    assert_eq!(prompt["params"]["title"], "还原此目录改动？");
    assert!(
        prompt["params"]["detail"]
            .as_str()
            .unwrap()
            .contains("\n已修改 (3)\n")
    );
    plugin.answer(&prompt, json!({"confirmed":true}));
    assert_eq!(
        plugin.next("winc/notify")["params"]["message"],
        "已还原改动"
    );
    assert_eq!(
        fs::read_to_string(copy.join("src/missing.txt")).unwrap(),
        "base src/missing.txt\n"
    );
    assert!(!copy.join("gone").exists());

    plugin.click("changes", "refresh");
    let tree = plugin.settled("changes");
    let changes = group(first_repo(&tree), "已修改");
    assert_eq!(changes["count"], 2);
    assert_text_menu(changes, &["changelist-group", "revert-group"]);
    plugin.row_action(changes, "revert-group");
    let prompt = plugin.next("winc/showConfirm");
    assert_eq!(prompt["params"]["title"], "还原此分组的改动？");
    plugin.answer(&prompt, json!({"confirmed":true}));
    assert_eq!(
        plugin.next("winc/notify")["params"]["message"],
        "已还原改动"
    );
    assert_eq!(
        fs::read_to_string(copy.join("gone/nested.txt")).unwrap(),
        "base gone/nested.txt\n"
    );
    assert_eq!(
        fs::read_to_string(copy.join("src/modified.txt")).unwrap(),
        "base src/modified.txt\n"
    );
    assert_eq!(
        fs::read_to_string(copy.join("src/scheduled.txt")).unwrap(),
        "base src/scheduled.txt\n"
    );
    assert!(!copy.join("src/conflict.txt").exists());
    assert!(
        svn(&copy, "svn", &["status", "--xml", "src/conflict.txt"])
            .contains("tree-conflicted=\"true\"")
    );
    plugin.finish();
}

#[test]
fn incoming_status_and_native_diff_are_read_only_until_update() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    for file in ["edit.txt", "remove.txt"] {
        fs::write(copy.join(file), "before\n").unwrap();
    }
    svn(&copy, "svn", &["add", "edit.txt", "remove.txt"]);
    svn(&copy, "svn", &["commit", "-m", "base"]);
    let peer = temp.path().join("peer");
    svn(
        temp.path(),
        "svn",
        &[
            "checkout",
            &repo_url(&temp.path().join("repo")),
            peer.to_str().unwrap(),
        ],
    );
    fs::write(peer.join("edit.txt"), "from HEAD\n").unwrap();
    fs::write(peer.join("new @文件.txt"), "new file\n").unwrap();
    svn(&peer, "svn", &["add", "new @文件.txt@"]);
    svn(&peer, "svn", &["delete", "remove.txt"]);
    svn(&peer, "svn", &["commit", "-m", "incoming changes"]);
    fs::write(copy.join("edit.txt"), "local edits\n").unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"changes","width":200,"height":400}),
    );
    let first = plugin.settled("changes");
    assert!(
        first_repo(&first)["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["text"] != "Incoming")
    );
    assert_eq!(first_repo(&first)["detail"], "");
    assert!(find_node(&first["params"]["nodes"], "changes-context").is_none());
    assert_eq!(
        page_node(&first, "incoming-check")["tooltip"],
        "Check incoming"
    );
    plugin.row_action(first_repo(&first), "branch-switch");
    let switch = plugin.next("winc/showPick");
    assert_eq!(switch["params"]["title"], "Switch branch / tag");
    plugin.answer(&switch, json!({"index":null}));
    plugin.click("changes", "incoming-check");
    let running =
        plugin.until(|frame| find_node(&frame["params"]["nodes"], "cancel-job").is_some());
    assert_eq!(page_node(&running, "cancel-job")["icon"], "winc:stop");
    let pending = plugin.status("copy · r0 ↓3 (1)");
    assert!(
        pending["params"]["tooltip"]
            .as_str()
            .unwrap()
            .contains("1 change · 0 conflicts · ↓3")
    );
    notice_text(&plugin, "Found 3 incoming changes");
    let refreshed = plugin.settled("changes");
    assert_eq!(first_repo(&refreshed)["detail"], "↓ 3");
    assert_eq!(first_repo(&refreshed)["count"], 1);
    let pending_button = page_node(&refreshed, "incoming-check");
    assert_eq!(pending_button["text"], "Check incoming");
    assert_eq!(pending_button["icon"], "winc:download");
    assert_eq!(pending_button["primary"], true);
    assert_eq!(pending_button["compact"], true);
    assert_eq!(pending_button["tooltip"], "Update · ↓ 3");
    plugin.notify(
        "winc/pageResized",
        json!({"page":"changes","width":264,"height":400}),
    );
    let wide = plugin.settled("changes");
    assert_eq!(page_node(&wide, "incoming-check"), pending_button);
    assert_eq!(
        page_node(&wide, "changes-toolbar")["children"][2]["id"],
        "incoming-check"
    );
    plugin.notify(
        "winc/pageResized",
        json!({"page":"changes","width":200,"height":400}),
    );
    plugin.settled("changes");
    let incoming = group(first_repo(&refreshed), "Incoming");
    assert!(incoming.get("checked").is_none());
    plugin.click("changes", "toggle-fold-all");
    let collapsed = plugin.settled("changes");
    assert_eq!(group(first_repo(&collapsed), "Incoming")["expanded"], false);
    plugin.click("changes", "toggle-fold-all");
    let expanded = plugin.settled("changes");
    assert_eq!(group(first_repo(&expanded), "Incoming")["expanded"], true);
    let files = incoming["items"].as_array().unwrap();
    for (name, mark, remote) in [
        ("edit.txt", "modified", "from HEAD\n"),
        ("remove.txt", "deleted", ""),
        ("new @文件.txt", "added", "new file\n"),
    ] {
        let file = files.iter().find(|row| row["text"] == name).unwrap();
        assert_eq!(file["mark"], mark);
        assert!(file.get("checked").is_none());
        plugin.notify(
            "winc/click",
            json!({"page":"changes","id":"changes-tree","item":file["id"]}),
        );
        let diff = plugin.next("winc/showDiff");
        assert_eq!(diff["params"]["right"]["text"], remote);
        if mark == "added" {
            assert_eq!(
                diff["params"]["left"],
                json!({"title":format!("Working copy · {name}"),"text":""})
            );
            assert_eq!(
                diff["params"]["right"]["title"],
                format!("Remote HEAD · {name}")
            );
        } else {
            assert_eq!(diff["params"]["left"]["title"], "Working copy");
            assert_eq!(diff["params"]["right"]["title"], "Remote HEAD");
            assert!(
                diff["params"]["left"]["path"]
                    .as_str()
                    .unwrap()
                    .ends_with(name)
            );
        }
        plugin.answer(&diff, json!({}));
        if mark != "deleted" {
            plugin.settled("changes");
        }
    }
    assert_eq!(
        fs::read_to_string(copy.join("edit.txt")).unwrap(),
        "local edits\n"
    );
    assert!(!copy.join("new @文件.txt").exists());
    plugin.click("changes", "incoming-check");
    let updated = plugin.until(|frame| {
        find_node(&frame["params"]["nodes"], "incoming-check").is_some_and(|button| {
            button["tooltip"] == "Check incoming" && button["disabled"] == false
        })
    });
    notice_text(&plugin, "Updated the working copy");
    assert!(
        first_repo(&updated)["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["text"] != "Incoming")
    );
    assert_eq!(
        fs::read_to_string(copy.join("new @文件.txt")).unwrap(),
        "new file\n"
    );
    plugin.click("changes", "incoming-check");
    notice_text(&plugin, "Up to date");
    plugin.finish();
}

#[test]
fn grouped_actions_and_ignore_editor_update_the_working_copy() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    for file in ["one", "two"] {
        fs::write(copy.join(file), "base\n").unwrap();
    }
    svn(&copy, "svn", &["add", "one", "two"]);
    svn(
        &copy,
        "svn",
        &["propset", "svn:ignore", "*.bak\nold.tmp\n", "."],
    );
    svn(&copy, "svn", &["commit", "-m", "base and ignore rules"]);
    svn(&copy, "svn", &["changelist", "chosen", "one"]);
    for file in ["one", "two", "new", "extra"] {
        fs::write(copy.join(file), "edited\n").unwrap();
    }

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let first = plugin.open_changes();
    plugin.row_action(group(first_repo(&first), "chosen"), "revert-group");
    confirm(&mut plugin);
    plugin.settled("changes");
    notice_text(&plugin, "Changes reverted");
    assert_eq!(fs::read_to_string(copy.join("one")).unwrap(), "base\n");
    assert_eq!(fs::read_to_string(copy.join("two")).unwrap(), "edited\n");
    plugin.row_action(group(first_repo(&first), "Unversioned"), "add-group");
    let added = plugin.until(|frame| {
        frame["method"] == "winc/render"
            && frame["params"]["page"] == "changes"
            && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
            && !frame["params"]["nodes"].to_string().contains("Unversioned")
    });
    assert!(
        svn(&copy, "svn", &["status"])
            .lines()
            .any(|line| line.starts_with('A') && line.ends_with("extra"))
    );

    plugin.row_action(first_repo(&added), "edit-ignore");
    let edit = plugin.next("winc/showPick");
    assert_eq!(
        edit["params"]["items"],
        json!([
            {"label":"Add rule…"}, {"label":"Remove rule  *.bak"}, {"label":"Remove rule  old.tmp"}
        ])
    );
    svn(
        &copy,
        "svn",
        &[
            "propset",
            "svn:ignore",
            "external.log\nold.tmp\n*.bak\n",
            ".",
        ],
    );
    plugin.answer(&edit, json!({"index":2}));
    let deleted = plugin.settled("changes");
    assert_eq!(
        svn(&copy, "svn", &["propget", "svn:ignore", "."]).trim(),
        "external.log\n*.bak"
    );

    plugin.row_action(first_repo(&deleted), "edit-ignore");
    pick_label(&mut plugin, "Add rule…");
    let pattern = plugin.next("winc/showInput");
    assert_input_prompt(&pattern, "Ignore rule", "e.g. *.log or build");
    svn(
        &copy,
        "svn",
        &[
            "propset",
            "svn:ignore",
            "external.log\n*.bak\nexternal.tmp\n",
            ".",
        ],
    );
    plugin.answer(&pattern, json!({"value":"*.cache"}));
    let edited = plugin.settled("changes");
    assert_eq!(
        svn(&copy, "svn", &["propget", "svn:ignore", "."]).trim(),
        "external.log\n*.bak\nexternal.tmp\n*.cache"
    );

    plugin.row_action(first_repo(&edited), "revert-repo");
    let revert = plugin.next("winc/showPick");
    plugin.answer(&revert, json!({"index":0}));
    plugin.row_action(first_repo(&edited), "revert-repo");
    confirm(&mut plugin);
    let clean = plugin.until(|frame| {
        frame["method"] == "winc/render"
            && frame["params"]["page"] == "changes"
            && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
            && frame["params"]["nodes"].to_string().contains("Unversioned")
    });
    notice_text(&plugin, "Changes reverted");
    assert!(
        group(first_repo(&clean), "Unversioned")["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["text"] == "new")
    );
    assert_eq!(fs::read_to_string(copy.join("two")).unwrap(), "base\n");
    assert_eq!(
        svn(&copy, "svn", &["propget", "svn:ignore", "."]).trim(),
        "*.bak\nold.tmp"
    );
    plugin.finish();
}

#[test]
fn ignore_editor_exits_after_cancellation_or_invalid_input() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    svn(
        &copy,
        "svn",
        &["propset", "svn:ignore", "existing.log\n", "."],
    );
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let render = plugin.open_changes();
    let repo = first_repo(&render);

    let assert_exited = |plugin: &mut Plugin| {
        plugin.notify("winc/pageOpened", json!({"page":"changes"}));
        plugin.until(|frame| {
            assert!(
                !matches!(
                    frame["method"].as_str(),
                    Some("winc/showPick" | "winc/showInput" | "winc/notify")
                ),
                "{frame}"
            );
            frame["method"] == "winc/render" && frame["params"]["page"] == "changes"
        });
    };

    plugin.row_action(repo, "edit-ignore");
    let edit = plugin.next("winc/showPick");
    plugin.answer(&edit, json!({"index":null}));
    assert_exited(&mut plugin);

    for value in [None, Some("  "), Some("first\nsecond"), Some("nul\0byte")] {
        plugin.row_action(repo, "edit-ignore");
        pick_label(&mut plugin, "Add rule…");
        let input = plugin.next("winc/showInput");
        plugin.answer(&input, json!({"value":value}));
        if value.is_some() {
            let notice = plugin.next("winc/notify");
            assert_eq!(
                notice["params"],
                json!({
                    "level":"error","message":"Enter a non-empty, single-line ignore rule"
                })
            );
        }
        assert_exited(&mut plugin);
    }
    assert_eq!(
        svn(&copy, "svn", &["propget", "svn:ignore", "."]).trim(),
        "existing.log"
    );
    plugin.finish();
}

#[test]
fn ignore_editor_reports_expired_dialog_grants_in_the_user_language() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    for (locale, timeout, legacy) in [
        (
            "en-US",
            "The operation timed out. Please try again.",
            "winc/showInput is only allowed once within 5 seconds after a click",
        ),
        (
            "zh-CN",
            "操作已超时，请重试",
            "winc/showInput 只在点击插件、运行动作或打开其页面之后的 5 秒内有效，且只能用一次",
        ),
    ] {
        let mut plugin = Plugin::start_localized(&copy, &temp.path().join(locale), locale);
        let render = plugin.open_changes();
        let repo = first_repo(&render);
        for (enter_rule, error, level, message) in [
            (
                false,
                json!({"code":-32004,"message":"winc/showPick grant expired"}),
                "info",
                timeout,
            ),
            (
                true,
                json!({"code":-32004,"message":"winc/showInput grant expired"}),
                "info",
                timeout,
            ),
            (true, json!({"message":legacy}), "info", timeout),
            (
                true,
                json!({"code":-32008,"message":"Another dialog is open"}),
                "error",
                "Another dialog is open",
            ),
        ] {
            plugin.row_action(repo, "edit-ignore");
            let mut request = plugin.next("winc/showPick");
            if enter_rule {
                plugin.answer(&request, json!({"index":0}));
                request = plugin.next("winc/showInput");
            }
            protocol::write(
                &mut plugin.input,
                &json!({"jsonrpc":"2.0","id":request["id"],"error":error}),
            )
            .unwrap();
            let notice = plugin.next("winc/notify");
            assert_eq!(notice["params"], json!({"level":level,"message":message}));
        }
        plugin.finish();
    }
}

fn svn_changelist_members(copy: &std::path::Path, name: &str) -> Vec<std::path::PathBuf> {
    let status = svn(copy, "svn", &["status", "--xml"]);
    let xml = roxmltree::Document::parse(&status).unwrap();
    let mut members: Vec<_> = xml
        .descendants()
        .filter(|node| node.has_tag_name("changelist") && node.attribute("name") == Some(name))
        .flat_map(|node| node.children())
        .filter(|node| node.has_tag_name("entry"))
        .map(|node| std::path::PathBuf::from(node.attribute("path").unwrap()))
        .collect();
    members.sort();
    members
}

#[test]
fn file_changelists_offer_quick_destinations_and_create_the_first_list_directly() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    for file in ["one.txt", "two.txt", "three.txt"] {
        fs::write(copy.join(file), "base\n").unwrap();
    }
    svn(&copy, "svn", &["add", "one.txt", "two.txt", "three.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    for file in ["one.txt", "two.txt", "three.txt"] {
        fs::write(copy.join(file), "draft\n").unwrap();
    }

    let mut plugin = Plugin::start_localized(&copy, &temp.path().join("state"), "zh-CN");
    let initial = plugin.open_changes();
    let row = group(group(first_repo(&initial), "已修改"), "one.txt");
    assert_eq!(
        row["menu"][3],
        json!({"id":"changelist","title":"移动到变更列表…"})
    );
    let first_input = |plugin: &mut Plugin| {
        plugin.row_action(row, "changelist");
        let input = plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/showPick", "{frame}");
            frame["method"] == "winc/showInput"
        });
        assert_eq!(input["params"]["title"], "新建变更列表");
        assert_input_prompt(&input, "名称", "输入变更列表名称");
        assert_eq!(input["params"]["value"], "");
        input
    };
    let cancelled = first_input(&mut plugin);
    plugin.answer(&cancelled, json!({"value":null}));
    for (value, expected) in [
        ("  ", "请输入非空的单行变更列表名称，名称不能包含控制字符"),
        (
            "line\nbreak",
            "请输入非空的单行变更列表名称，名称不能包含控制字符",
        ),
        (
            "with\tcontrol",
            "请输入非空的单行变更列表名称，名称不能包含控制字符",
        ),
        (" -flag ", "变更列表名称不能以连字符（-）开头"),
    ] {
        let input = first_input(&mut plugin);
        plugin.answer(&input, json!({"value":value}));
        let notice = plugin.next("winc/notify");
        assert_eq!(
            notice["params"],
            json!({"message":expected,"level":"error"})
        );
    }
    let input = first_input(&mut plugin);
    plugin.answer(&input, json!({"value":" beta "}));
    let with_beta = plugin.settled("changes");
    assert_eq!(
        svn_changelist_members(&copy, "beta"),
        [std::path::PathBuf::from("one.txt")]
    );

    let targets = |plugin: &Plugin, expected: &[&str]| {
        let pick = plugin.next("winc/showPick");
        assert_eq!(pick["params"]["title"], "移动到变更列表");
        let labels = pick["params"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["label"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(labels, expected);
        pick
    };
    let two = group(group(first_repo(&with_beta), "已修改"), "two.txt");
    plugin.row_action(two, "changelist");
    let pick = targets(&plugin, &["beta", "新建变更列表…"]);
    plugin.answer(&pick, json!({"index":0}));
    let with_two = plugin.settled("changes");
    assert_eq!(svn_changelist_members(&copy, "beta").len(), 2);

    let two = group(group(first_repo(&with_two), "beta"), "two.txt");
    plugin.row_action(two, "changelist");
    let pick = targets(&plugin, &["修改（默认）", "新建变更列表…"]);
    plugin.answer(&pick, json!({"index":1}));
    let input = plugin.next("winc/showInput");
    assert_eq!(input["params"]["title"], "新建变更列表");
    plugin.answer(&input, json!({"value":"alpha"}));
    let with_alpha = plugin.settled("changes");
    assert_eq!(
        svn_changelist_members(&copy, "alpha"),
        [std::path::PathBuf::from("two.txt")]
    );

    let repo = first_repo(&with_alpha);
    plugin.row_action(group(group(repo, "已修改"), "three.txt"), "changelist");
    let pick = targets(&plugin, &["alpha", "beta", "新建变更列表…"]);
    plugin.answer(&pick, json!({"index":null}));
    plugin.row_action(group(group(repo, "beta"), "one.txt"), "changelist");
    let pick = targets(&plugin, &["修改（默认）", "alpha", "新建变更列表…"]);
    plugin.answer(&pick, json!({"index":0}));
    let back_to_default = plugin.settled("changes");
    assert_eq!(
        group(group(first_repo(&back_to_default), "已修改"), "one.txt")["text"],
        "one.txt"
    );
    assert!(svn_changelist_members(&copy, "beta").is_empty());

    let two = group(group(first_repo(&back_to_default), "alpha"), "two.txt");
    plugin.row_action(two, "unchangelist");
    plugin.settled("changes");
    assert!(svn_changelist_members(&copy, "alpha").is_empty());
    assert_eq!(fs::read_to_string(copy.join("two.txt")).unwrap(), "draft\n");
    plugin.finish();
}

#[test]
fn bulk_changelist_moves_rename_and_delete_keep_local_changes() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let changed = "src/folder/changed.txt";
    let deleted = "src/folder/deleted.txt";
    let sibling = "src/sibling.txt";
    let keep = "keep.txt";
    let clean = "clean.txt";
    let archived = "archived.txt";
    let property_dir = "src/folder/present-dir";
    let deleted_dir = "src/folder/gone-dir";
    for dir in [property_dir, deleted_dir] {
        fs::create_dir_all(copy.join(dir)).unwrap();
    }
    for file in [changed, deleted, sibling, keep, clean, archived] {
        fs::write(copy.join(file), "base\n").unwrap();
    }
    svn(&copy, "svn", &["add", "src", keep, clean, archived]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    for file in [changed, sibling, keep] {
        fs::write(copy.join(file), "draft\n").unwrap();
    }
    svn(&copy, "svn", &["delete", deleted, deleted_dir]);
    svn(
        &copy,
        "svn",
        &["propset", "fixture:folder", "draft", property_dir],
    );
    svn(&copy, "svn", &["changelist", "keep", keep]);
    svn(&copy, "svn", &["changelist", "archive", archived]);

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.open_changes();
    plugin.click("changes", "path-layout");
    let tree = plugin.settled("changes");
    let folder =
        |frame: &Value| group(group(group(first_repo(frame), "Changes"), "src"), "folder").clone();
    let file_folder = folder(&tree);
    let deleted_file = group(&file_folder, "deleted.txt");
    plugin.notify(
        "winc/click",
        json!({"page":"changes","id":"changes-tree","item":deleted_file["id"]}),
    );
    let diff = plugin.next("winc/showDiff");
    assert_eq!(
        diff["params"]["left"],
        json!({"title":"BASE · deleted.txt","text":"base\n"})
    );
    assert_eq!(
        diff["params"]["right"],
        json!({"title":"Working copy · deleted.txt","text":""})
    );
    plugin.answer(&diff, json!({}));

    plugin.row_action(&file_folder, "changelist-group");
    let pick = plugin.next("winc/showPick");
    assert_eq!(
        pick["params"]["items"],
        json!([
            {"label":"archive"}, {"label":"keep"}, {"label":"New changelist…"}
        ])
    );
    plugin.answer(&pick, json!({"index":2}));
    enter(&mut plugin, "review", "Name", "Enter a changelist name");
    let folder_moved = plugin.settled("changes");
    assert_eq!(
        svn_changelist_members(&copy, "review"),
        [changed, deleted].map(std::path::PathBuf::from)
    );

    plugin.row_action(&folder(&folder_moved), "changelist-group");
    let notice = plugin.until(|frame| {
        assert!(
            !matches!(
                frame["method"].as_str(),
                Some("winc/showPick" | "winc/showInput")
            ),
            "{frame}"
        );
        frame["method"] == "winc/notify"
    });
    assert_eq!(
        notice["params"],
        json!({"message":"Changelists only support files","level":"info"})
    );

    plugin.row_action(
        group(first_repo(&folder_moved), "Changes"),
        "changelist-group",
    );
    pick_label(&mut plugin, "review");
    let group_moved = plugin.settled("changes");
    let review = group(first_repo(&group_moved), "review");
    let expected_files = [changed, deleted, sibling].map(std::path::PathBuf::from);
    assert_eq!(svn_changelist_members(&copy, "review"), expected_files);
    svn(&copy, "svn", &["changelist", "review", clean]);
    let expected_files = [clean, changed, deleted, sibling].map(std::path::PathBuf::from);

    for value in [
        None,
        Some("review"),
        Some("keep"),
        Some("archive"),
        Some(" approved "),
    ] {
        plugin.row_action(review, "rename-changelist");
        let input = plugin.next("winc/showInput");
        assert_eq!(input["params"]["title"], "Rename changelist");
        assert_eq!(input["params"]["value"], "review");
        plugin.answer(&input, json!({"value":value}));
        match value {
            Some("keep" | "archive") => {
                let notice = plugin.next("winc/notify");
                assert_eq!(
                    notice["params"],
                    json!({"message":"A changelist with that name already exists","level":"error"})
                );
            }
            Some(" approved ") => break,
            _ => {
                plugin.notify("winc/pageOpened", json!({"page":"changes"}));
                plugin.until(|frame| {
                    assert!(
                        find_node(&frame["params"]["nodes"], "cancel-job").is_none(),
                        "{frame}"
                    );
                    assert_ne!(frame["method"], "winc/notify", "{frame}");
                    frame["method"] == "winc/render" && frame["params"]["page"] == "changes"
                });
            }
        }
        assert_eq!(svn_changelist_members(&copy, "review"), expected_files);
    }
    let renamed = plugin.settled("changes");
    assert!(svn_changelist_members(&copy, "review").is_empty());
    assert_eq!(svn_changelist_members(&copy, "approved"), expected_files);

    plugin.row_action(group(first_repo(&renamed), "approved"), "delete-changelist");
    let removed = plugin.until(|frame| {
        assert!(
            !matches!(
                frame["method"].as_str(),
                Some("winc/showConfirm" | "winc/showPick" | "winc/showInput" | "winc/notify")
            ),
            "{frame}"
        );
        frame["method"] == "winc/render"
            && frame["params"]["page"] == "changes"
            && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
    });
    assert_eq!(group(first_repo(&removed), "Changes")["count"], 5);
    assert!(svn_changelist_members(&copy, "approved").is_empty());
    assert_eq!(
        svn_changelist_members(&copy, "keep"),
        [std::path::PathBuf::from(keep)]
    );
    assert_eq!(
        svn_changelist_members(&copy, "archive"),
        [std::path::PathBuf::from(archived)]
    );
    assert_eq!(fs::read_to_string(copy.join(clean)).unwrap(), "base\n");
    for file in [changed, sibling, keep] {
        assert_eq!(fs::read_to_string(copy.join(file)).unwrap(), "draft\n");
    }
    assert!(!copy.join(deleted).exists());
    assert!(!copy.join(deleted_dir).exists());
    assert_eq!(
        svn(&copy, "svn", &["propget", "fixture:folder", property_dir]).trim(),
        "draft"
    );
    plugin.finish();
}

#[test]
fn slow_network_update_and_log_can_be_cancelled_while_document_events_continue() {
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    if !available() || Command::new("svnserve").arg("--version").output().is_err() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    svn(temp.path(), "svnadmin", &["create", "repo"]);
    let seed = temp.path().join("seed");
    svn(
        temp.path(),
        "svn",
        &[
            "checkout",
            &repo_url(&temp.path().join("repo")),
            seed.to_str().unwrap(),
        ],
    );
    fs::write(seed.join("demo.txt"), "base\n").unwrap();
    svn(&seed, "svn", &["add", "demo.txt"]);
    svn(&seed, "svn", &["commit", "-m", "base"]);

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let port = address.port().to_string();
    let mut server = Command::new("svnserve")
        .current_dir(temp.path())
        .args([
            "-d",
            "--foreground",
            "--listen-host",
            "127.0.0.1",
            "--listen-port",
            &port,
            "--root",
            ".",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while TcpStream::connect(address).is_err() {
        assert!(Instant::now() < deadline, "svnserve did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    svn(
        temp.path(),
        "svn",
        &["checkout", &format!("svn://{address}/repo"), "copy"],
    );
    server.kill().unwrap();
    server.wait().unwrap();
    let copy = temp.path().join("copy");
    let listener = TcpListener::bind(address).unwrap();
    listener.set_nonblocking(true).unwrap();
    let accept_stalled = |operation: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "{operation} did not connect to the stalled endpoint"
                    );
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(error) => panic!("{error}"),
            }
        }
    };
    let endpoint = copy.join("demo.txt");
    fs::write(&endpoint, "edited\n").unwrap();
    let mut plugin = Plugin::start_localized(&copy, &temp.path().join("state"), "zh-CN");
    let idle_changes = plugin.open_changes();
    plugin.notify(
        "winc/documentOpened",
        json!({"document":7,"revision":1,"path":endpoint,"text":"edited\n"}),
    );
    plugin.next("winc/setLineMarks");

    plugin.click("changes", "update");
    let busy_badge = plugin.next("winc/setBadge");
    assert_eq!(
        busy_badge["params"],
        json!({"page":"changes","badge":1,"tooltip":null})
    );
    plugin.status("正在更新…");
    let status = plugin.status("正在更新 (copy)…");
    assert_eq!(status["params"]["icon"], "icons/svn.svg");
    assert!(
        status["params"]["tooltip"]
            .as_str()
            .unwrap()
            .contains("点击取消当前 SVN 任务")
    );
    let running = plugin.render("changes");
    assert_eq!(page_node(&running, "cancel-job")["disabled"], false);
    assert_eq!(page_node(&running, "cancel-job")["icon"], "winc:stop");
    assert_eq!(
        page_node(&running, "cancel-job")["tooltip"],
        "取消：正在更新 (copy)"
    );
    assert_eq!(
        page_node(&idle_changes, "changes-toolbar")["children"][6]["id"],
        "refresh"
    );
    assert_eq!(
        page_node(&running, "changes-toolbar")["children"][6]["id"],
        "cancel-job"
    );
    assert_eq!(
        running["params"]["nodes"].as_array().unwrap().len(),
        idle_changes["params"]["nodes"].as_array().unwrap().len()
    );
    assert!(find_node(&running["params"]["nodes"], "svn-task").is_none());
    let connection = accept_stalled("update");
    plugin.notify(
        "winc/selectionChanged",
        json!({
            "document":7,"revision":1,
            "selections":[{"start":{"line":1,"column":1},"end":{"line":1,"column":1}}]
        }),
    );
    let inline_connection = accept_stalled("inline blame during update");
    assert_eq!(page_node(&running, "toggle-fold-all")["disabled"], false);
    plugin.click("changes", "toggle-fold-all");
    let collapsed = plugin.render("changes");
    assert_eq!(first_repo(&collapsed)["expanded"], false);
    assert_eq!(
        page_node(&collapsed, "toggle-fold-all")["tooltip"],
        "全部展开"
    );
    assert_eq!(page_node(&collapsed, "cancel-job")["disabled"], false);
    assert_eq!(page_node(&running, "path-layout")["disabled"], false);
    plugin.click("changes", "path-layout");
    let toggled = plugin.render("changes");
    assert_eq!(page_node(&toggled, "path-layout")["icon"], "winc:list");
    assert_eq!(
        page_node(&toggled, "path-layout")["tooltip"],
        "切换到平铺列表"
    );
    assert_eq!(page_node(&toggled, "cancel-job")["disabled"], false);
    plugin.notify(
        "winc/documentChanged",
        json!({"document":7,"revision":2,"text":"new in editor\n","modified":true}),
    );
    let update = plugin.next("winc/setLineMarks");
    assert_eq!(update["params"]["revision"], 2);
    plugin.notify(
        "winc/submit",
        json!({"page":"changes","id":"message","value":"still editing"}),
    );
    let busy = plugin.next("winc/notify");
    assert_eq!(busy["params"]["message"], "已有 SVN 操作正在运行");
    plugin.click("changes", "update");
    let busy = plugin.next("winc/notify");
    assert_eq!(busy["params"]["message"], "已有 SVN 操作正在运行");
    plugin.notify("winc/filesChanged", json!({"files":[{"path":endpoint}]}));
    plugin.notify("winc/selectionChanged", json!({"document":null}));
    drop(inline_connection);
    plugin.click("changes", "cancel-job");
    plugin.status("正在取消 (copy)…");
    let resumed = plugin.status("copy · r1 (1)");
    assert!(
        resumed["params"]["tooltip"]
            .as_str()
            .unwrap()
            .contains("管理 SVN 工作副本")
    );
    let ready = plugin.settled("changes");
    let cancelled = plugin.until(|frame| {
        frame["method"] == "winc/notify" && frame["params"]["message"] == "SVN 操作已取消"
    });
    assert_eq!(cancelled["params"]["level"], "info");
    assert_eq!(page_node(&ready, "message")["value"], "still editing");
    assert_eq!(page_node(&ready, "refresh")["icon"], "winc:refresh");
    assert_eq!(fs::read_to_string(endpoint).unwrap(), "edited\n");
    // Keep the blocked socket open until the worker reports cancellation.
    drop(connection);

    plugin.click("changes", "history");
    let open = plugin.next("winc/runCommand");
    plugin.answer(&open, json!({"ran":true}));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":700,"height":400}),
    );
    plugin.status("正在加载日志 (copy)…");
    let running = plugin.render("history");
    assert_eq!(
        page_node(&running, "cancel-job")["tooltip"],
        "取消：正在加载日志 (copy)"
    );
    assert!(find_node(&running["params"]["nodes"], "svn-task").is_none());
    let nodes = running["params"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["id"], "log-header");
    assert_eq!(nodes[1]["id"], "log-loading-state");
    assert_eq!(nodes[1]["grow"], true);
    assert_eq!(nodes[1]["center"], true);
    assert!(find_node(&running["params"]["nodes"], "log-detail").is_none());
    assert_eq!(
        page_node(&running, "log-loading")["children"][0],
        json!({"type":"progress","kind":"spinner"})
    );
    let log_connection = accept_stalled("log");
    plugin.click("history", "cancel-job");
    plugin.status("copy · r1 (1)");
    plugin.until(|frame| {
        frame["method"] == "winc/notify" && frame["params"]["message"] == "SVN 操作已取消"
    });
    let idle_log = plugin.settled("history");
    assert!(find_node(&idle_log["params"]["nodes"], "log-loading-state").is_none());
    assert_eq!(page_node(&idle_log, "log-refresh")["icon"], "winc:refresh");
    assert!(find_node(&idle_log["params"]["nodes"], "log-loading").is_none());
    assert_eq!(
        page_node(&idle_log, "log-empty-state"),
        &json!({"type":"box","id":"log-empty-state","grow":true,"center":true,"gap":4,"children":[
            {"type":"text","muted":true,"text":"暂无修订"}
        ]})
    );
    for id in ["log-columns", "log-list", "log-detail"] {
        assert!(find_node(&idle_log["params"]["nodes"], id).is_none());
    }
    drop(log_connection);

    plugin.click("history", "log-refresh");
    plugin.status("正在加载日志 (copy)…");
    let status_connection = accept_stalled("log refresh");
    plugin.notify("winc/statusClicked", json!({"id":"svn"}));
    plugin.status("copy · r1 (1)");
    plugin.until(|frame| {
        frame["method"] == "winc/notify" && frame["params"]["message"] == "SVN 操作已取消"
    });
    plugin.settled("history");
    drop(status_connection);

    plugin.click("changes", "manage");
    let menu = plugin.next("winc/showPick");
    plugin.answer(&menu, json!({"index":4}));
    let cleanup = plugin.until(|frame| {
        frame["method"] == "winc/notify" && frame["params"]["message"] == "已清理工作副本"
    });
    assert_eq!(cleanup["params"]["level"], "info");

    svn(&copy, "svn", &["revert", "demo.txt"]);
    plugin.notify("winc/filesChanged", json!({"rescan":true}));
    plugin.until(|frame| quiet_group(frame).is_some());
    plugin.notify(
        "winc/documentChanged",
        json!({"document":7,"revision":3,"text":"newer editor draft\n","modified":true}),
    );
    plugin
        .until(|frame| frame["method"] == "winc/setLineMarks" && frame["params"]["revision"] == 3);
    plugin.click("changes", "refresh");
    let quiet = plugin.settled("changes");
    let children = page_node(&quiet, "changes-scroll")["children"]
        .as_array()
        .unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["id"], "changes-tree");
    let group = quiet_group(&quiet).unwrap();
    assert_eq!(group["text"], "没有更改的仓库");
    assert_eq!(group["expanded"], true);
    let deadline = Instant::now() + Duration::from_millis(400);
    while let Ok(frame) = plugin
        .messages
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        assert!(
            !matches!(
                frame["method"].as_str(),
                Some("winc/notify" | "winc/showPick" | "winc/showInput")
            ),
            "{frame}"
        );
        assert!(find_node(&frame["params"]["nodes"], "svn-task").is_none());
        assert!(find_node(&frame["params"]["nodes"], "cancel-job").is_none());
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "opening or refreshing the clean sidebar contacted the server"
    );
    plugin.finish();
}

fn pick_label(plugin: &mut Plugin, label: &str) {
    let pick = plugin.next("winc/showPick");
    let index = pick["params"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .position(|row| row["label"] == label)
        .unwrap_or_else(|| panic!("missing {label}: {pick}"));
    plugin.answer(&pick, json!({"index":index}));
}

fn assert_input_prompt(input: &Value, label: &str, placeholder: &str) {
    assert_eq!(input["params"]["label"], label);
    assert_eq!(input["params"]["placeholder"], placeholder);
}

fn enter(plugin: &mut Plugin, value: &str, label: &str, placeholder: &str) {
    let input = plugin.next("winc/showInput");
    assert_input_prompt(&input, label, placeholder);
    plugin.answer(&input, json!({"value":value}));
}

fn notice_text(plugin: &Plugin, prefix: &str) {
    plugin.until(|frame| {
        frame["method"] == "winc/notify"
            && frame["params"]["message"]
                .as_str()
                .is_some_and(|message| message.starts_with(prefix))
    });
}

fn layout_repo(dir: &std::path::Path) -> (String, std::path::PathBuf) {
    svn(dir, "svnadmin", &["create", "repo"]);
    let url = repo_url(&dir.join("repo"));
    svn(
        dir,
        "svn",
        &[
            "mkdir",
            &format!("{url}/trunk"),
            &format!("{url}/branches"),
            &format!("{url}/tags"),
            "-m",
            "layout",
        ],
    );
    svn(dir, "svn", &["checkout", &format!("{url}/trunk"), "copy"]);
    (url, dir.join("copy"))
}

#[test]
fn history_exports_selected_svn_revisions_as_a_directory_zip() {
    use std::{collections::BTreeMap, io::Read, path::Path};

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let api = workspace.join("api");
    let admin = workspace.join("admin");
    fs::create_dir(&workspace).unwrap();
    for (repo, copy) in [("repo-a", &api), ("repo-b", &admin)] {
        svn(temp.path(), "svnadmin", &["create", repo]);
        let url = format!(
            "{}/ghhy/{}",
            repo_url(&temp.path().join(repo)),
            copy.file_name().unwrap().to_str().unwrap()
        );
        svn(
            temp.path(),
            "svn",
            &["mkdir", "--parents", &url, "-m", "layout"],
        );
        svn(
            &workspace,
            "svn",
            &["checkout", &url, copy.to_str().unwrap()],
        );
        fs::create_dir(copy.join("src")).unwrap();
        fs::write(copy.join("src/中文.txt"), "first revision\n").unwrap();
        svn(copy, "svn", &["add", "src"]);
    }
    for name in ["old-z.txt", "old-a.txt", "kept.txt"] {
        fs::write(api.join(name), "seed\n").unwrap();
        svn(&api, "svn", &["add", name]);
    }
    for dir in ["retired", "replaced"] {
        fs::create_dir(api.join(dir)).unwrap();
        fs::write(api.join(dir).join("old.txt"), "seed\n").unwrap();
        svn(&api, "svn", &["add", dir]);
    }
    svn(&api, "svn", &["commit", "-m", "api seed"]);
    svn(&admin, "svn", &["commit", "-m", "admin seed"]);

    let binary = vec![0; (8 << 20) + 17];
    fs::write(api.join("src/blob.bin"), &binary).unwrap();
    for name in [
        "src/中文.txt",
        "kept.txt",
        "retired/old.txt",
        "replaced/old.txt",
    ] {
        fs::write(api.join(name), "selected r3\n").unwrap();
    }
    svn(&api, "svn", &["add", "src/blob.bin"]);
    svn(
        &api,
        "svn",
        &[
            "propset",
            "svn:mime-type",
            "application/octet-stream",
            "src/blob.bin",
        ],
    );
    svn(&api, "svn", &["commit", "-m", "api second"]);
    fs::write(api.join("kept.txt"), "unselected r4\n").unwrap();
    svn(&api, "svn", &["commit", "-m", "api third"]);

    fs::write(api.join("src/中文.txt"), "selected r5\n").unwrap();
    svn(&api, "svn", &["update"]);
    svn(
        &api,
        "svn",
        &["rm", "old-z.txt", "old-a.txt", "retired", "replaced"],
    );
    fs::create_dir(api.join("empty")).unwrap();
    fs::create_dir(api.join("replaced")).unwrap();
    fs::write(api.join("replaced/new.txt"), "replacement\n").unwrap();
    svn(&api, "svn", &["add", "empty", "replaced"]);
    svn(&api, "svn", &["commit", "-m", "api fourth"]);
    fs::write(api.join("src/中文.txt"), "uncommitted working copy\n").unwrap();

    let second_date = "2024-03-14T12:24:36.000000Z";
    let fourth_date = "2024-04-15T18:26:38.000000Z";
    let admin_date = "2024-02-13T10:22:34.000000Z";
    let date_file = temp.path().join("svn-date");
    for (repo, rev, date) in [
        ("repo-a", "3", second_date),
        ("repo-a", "5", fourth_date),
        ("repo-b", "2", admin_date),
    ] {
        fs::write(&date_file, date).unwrap();
        svn(
            temp.path(),
            "svnadmin",
            &[
                "setrevprop",
                repo,
                "-r",
                rev,
                "svn:date",
                date_file.to_str().unwrap(),
            ],
        );
    }

    let exports = temp.path().join("导出");
    fs::create_dir(&exports).unwrap();
    let mut plugin = Plugin::start_localized(&workspace, &temp.path().join("state"), "zh-CN");
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":1000,"height":480}),
    );
    let log = plugin.settled("history");
    let id = |subject: &str| {
        page_node(&log, "log-entries")["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["text"].as_str().unwrap().ends_with(subject))
            .unwrap()["id"]
            .clone()
    };
    let select = |plugin: &mut Plugin, selected: Vec<Value>| {
        plugin.notify(
            "winc/change",
            json!({
                "page":"history","id":"log-entries","property":"selectedItems","value":selected
            }),
        );
        let log = plugin.settled("history");
        let button = page_node(&log, "log-export-zip");
        assert_eq!(button["icon"], "winc:download");
        assert_eq!(button["tooltip"], "按目录结构导出 ZIP");
        assert_eq!(button["disabled"], false);
        log
    };
    let choose = |plugin: &mut Plugin, name: &str| {
        plugin.click("history", "log-export-zip");
        let save = plugin.next("winc/saveFile");
        assert_eq!(save["params"]["defaultName"], name);
        assert_eq!(save["params"]["extensions"], json!(["zip"]));
        save
    };
    let unzip = |path: &Path| {
        let mut zip = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
        let mut entries = BTreeMap::new();
        for index in 0..zip.len() {
            let mut file = zip.by_index(index).unwrap();
            assert!(file.enclosed_name().is_some());
            assert!(!file.is_dir());
            assert_eq!(file.compression(), zip::CompressionMethod::Deflated);
            let modified = file.last_modified().unwrap();
            assert_ne!(modified, zip::DateTime::default());
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            assert!(
                entries
                    .insert(file.name().unwrap().into_owned(), (bytes, modified))
                    .is_none()
            );
        }
        entries
    };

    let expected_time = |date: &str| {
        chrono::DateTime::parse_from_rfc3339(date)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    };
    let assert_local_file = |rows: &Value| {
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["text"] == "中文.txt")
            .unwrap();
        assert_eq!(row["detail"], "src");
    };
    let details = select(&mut plugin, vec![id("api second")]);
    assert_local_file(&page_node(&details, "log-changes")["items"]);
    let expired = choose(&mut plugin, "api-r3.zip");
    protocol::write(
        &mut plugin.input,
        &json!({"jsonrpc":"2.0","id":expired["id"],
        "error":{"code":-32004,"message":"winc/saveFile grant expired"}}),
    )
    .unwrap();
    let notice = plugin.next("winc/notify");
    assert_eq!(
        notice["params"],
        json!({"level":"info","message":"操作已超时，请重试"})
    );
    plugin.settled("history");
    let cancelled = choose(&mut plugin, "api-r3.zip");
    plugin.answer(&cancelled, Value::Null);
    plugin.settled("history");
    assert_eq!(fs::read_dir(&exports).unwrap().count(), 0);

    let single_path = exports.join("single.zip");
    let single = choose(&mut plugin, "api-r3.zip");
    assert!(single["params"].get("defaultDir").is_none());
    plugin.answer(&single, json!(single_path));
    let notice = plugin.next("winc/notify");
    assert_eq!(notice["params"]["level"], "info");
    assert_eq!(
        notice["params"]["message"],
        format!(
            "已导出 5 个文件，删除清单 0 项。\n{}",
            single_path.display()
        )
    );
    plugin.settled("history");
    let single = unzip(&single_path);
    assert_eq!(single.len(), 5);
    assert_eq!(single["src/中文.txt"].0, b"selected r3\n");
    assert_eq!(
        single["src/中文.txt"].1.to_string(),
        expected_time(second_date)
    );
    assert_eq!(single["src/blob.bin"].0, binary);
    assert!(!single.contains_key("DELETED_FILES.txt"));

    let details = select(&mut plugin, vec![id("api fourth"), id("api second")]);
    assert_local_file(&page_node(&details, "log-review-files")["items"]);
    let aggregate_path = exports.join("aggregate.zip");
    let aggregate = choose(&mut plugin, "api-r3-r5.zip");
    assert_eq!(aggregate["params"]["defaultDir"], json!(exports));
    plugin.answer(&aggregate, json!(aggregate_path));
    let notice = plugin.next("winc/notify");
    assert_eq!(
        notice["params"]["message"],
        format!(
            "已导出 4 个文件，删除清单 4 项。\n{}",
            aggregate_path.display()
        )
    );
    plugin.settled("history");
    let combined = unzip(&aggregate_path);
    assert_eq!(combined.len(), 5);
    assert_eq!(combined["src/中文.txt"].0, b"selected r5\n");
    assert_eq!(
        combined["src/中文.txt"].1.to_string(),
        expected_time(fourth_date)
    );
    assert_eq!(combined["kept.txt"].0, b"selected r3\n");
    assert_eq!(
        combined["kept.txt"].1.to_string(),
        expected_time(second_date)
    );
    assert_eq!(combined["replaced/new.txt"].0, b"replacement\n");
    let (deleted, modified) = &combined["DELETED_FILES.txt"];
    assert_eq!(
        deleted,
        b"old-a.txt\nold-z.txt\nreplaced/old.txt\nretired/old.txt\n"
    );
    let modified =
        chrono::NaiveDateTime::parse_from_str(&modified.to_string(), "%Y-%m-%d %H:%M:%S").unwrap();
    assert!(
        (chrono::Local::now().naive_local() - modified)
            .abs()
            .num_seconds()
            <= 60
    );
    assert!(!combined.contains_key("empty"));

    let details = select(&mut plugin, vec![id("api fourth"), id("admin seed")]);
    let repos = page_node(&details, "log-review-files")["items"]
        .as_array()
        .unwrap();
    for name in ["api", "admin"] {
        let repo = repos.iter().find(|row| row["text"] == name).unwrap();
        assert_local_file(&repo["items"]);
    }
    let cross_path = exports.join("cross.zip");
    let cross = choose(&mut plugin, "svn-export-2revs.zip");
    plugin.answer(&cross, json!(cross_path));
    assert_eq!(plugin.next("winc/notify")["params"]["level"], "info");
    plugin.settled("history");
    let cross = unzip(&cross_path);
    assert_eq!(cross.len(), 4);
    assert_eq!(cross["api/src/中文.txt"].0, b"selected r5\n");
    assert_eq!(cross["admin/src/中文.txt"].0, b"first revision\n");
    assert_eq!(
        cross["admin/src/中文.txt"].1.to_string(),
        expected_time(admin_date)
    );
    assert_eq!(
        cross["DELETED_FILES.txt"].0,
        b"api/old-a.txt\napi/old-z.txt\n"
    );

    // A failed export must leave the existing destination intact.
    let original = fs::read(&cross_path).unwrap();
    fs::rename(temp.path().join("repo-b"), temp.path().join("unavailable")).unwrap();
    let failed = choose(&mut plugin, "svn-export-2revs.zip");
    plugin.answer(&failed, json!(cross_path));
    assert_eq!(plugin.next("winc/notify")["params"]["level"], "error");
    assert_eq!(fs::read(&cross_path).unwrap(), original);
    plugin.finish();
}

#[test]
fn history_local_filter_shows_one_search_link_and_normal_log_can_load_more() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let url = repo_url(&temp.path().join("repo"));
    for revision in 1..=41 {
        let path = format!("{url}/dir-{revision}");
        svn(
            temp.path(),
            "svn",
            &[
                "mkdir",
                &path,
                "--username",
                "log-fixture-author",
                "-m",
                "Create directory",
            ],
        );
    }
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":1500,"height":480}),
    );
    let assert_pagination = |rendered: &Value, container, count| {
        let list = page_node(rendered, container)["children"]
            .as_array()
            .unwrap();
        assert_eq!(
            list[1],
            json!({"type":"box","center":true,"children":[
                {"type":"text","id":"log-pagination","muted":true,"spans":[
                    count, {"text":"Load more","link":"log-more"}
                ]}
            ]})
        );
    };
    let assert_search = |rendered: &Value, container, count, label| {
        let list = page_node(rendered, container)["children"]
            .as_array()
            .unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1]["center"], true);
        assert_eq!(list[1]["children"][0]["id"], "log-remote-search");
        assert_eq!(list[1]["children"][0]["muted"], true);
        assert_eq!(
            list[1]["children"][0]["spans"],
            json!([count, {"text":label,"link":"log-search-remote"}])
        );
        assert!(find_node(&rendered["params"]["nodes"], "log-pagination").is_none());
        assert!(!rendered.to_string().contains(r#""link":"log-more""#));
    };
    let loading = plugin.render("history");
    assert_eq!(
        page_node(&loading, "log-loading")["children"][0],
        json!({"type":"progress","kind":"spinner"})
    );
    assert!(find_node(&loading["params"]["nodes"], "log-pagination").is_none());
    let first = plugin.settled("history");
    assert_eq!(page_node(&first, "log-columns")["direction"], "row");
    assert_eq!(page_node(&first, "log-detail")["style"], "card");
    assert_pagination(&first, "log-list", "Showing 40 · ");
    assert_eq!(
        page_node(&first, "log-filter")["placeholder"],
        "Filter by message, author, or revision"
    );
    plugin.notify(
        "winc/input",
        json!({"page":"history","id":"log-filter","value":"FIXTURE-AUTHOR"}),
    );
    let by_author = plugin.settled("history");
    assert_eq!(
        page_node(&by_author, "log-entries"),
        page_node(&first, "log-entries")
    );
    assert_search(
        &by_author,
        "log-list",
        "40 of 40 loaded · ",
        "Search repository",
    );
    plugin.click("history", "log-refresh");
    let refreshing = plugin.render("history");
    assert_eq!(
        page_node(&refreshing, "log-entries"),
        page_node(&first, "log-entries")
    );
    assert!(find_node(&refreshing["params"]["nodes"], "log-loading").is_none());
    plugin.settled("history");
    plugin.notify(
        "winc/pageResized",
        json!({"page":"history","width":540,"height":480}),
    );
    let stacked = plugin.settled("history");
    assert!(find_node(&stacked["params"]["nodes"], "log-columns").is_none());
    assert_search(
        &stacked,
        "log-list",
        "40 of 40 loaded · ",
        "Search repository",
    );
    plugin.notify(
        "winc/input",
        json!({"page":"history","id":"log-filter","value":"r41"}),
    );
    let partial = plugin.settled("history");
    assert_search(&partial, "log-list", "1 of 40 loaded · ", "Go to r41");
    plugin.notify(
        "winc/input",
        json!({"page":"history","id":"log-filter","value":"r1"}),
    );
    let filtered = plugin.settled("history");
    let assert_empty = |rendered: &Value| {
        let empty = page_node(rendered, "log-empty-state");
        assert_eq!(empty["grow"], true);
        assert_eq!(empty["center"], true);
        assert_eq!(empty["children"][0]["text"], "No matching revisions");
        for id in ["log-columns", "log-list", "log-detail"] {
            assert!(find_node(&rendered["params"]["nodes"], id).is_none());
        }
    };
    assert_empty(&filtered);
    assert_search(
        &filtered,
        "log-empty-state",
        "0 of 40 loaded · ",
        "Go to r1",
    );
    plugin.notify(
        "winc/input",
        json!({"page":"history","id":"log-filter","value":""}),
    );
    assert_pagination(&plugin.settled("history"), "log-list", "Showing 40 · ");
    plugin.click("history", "log-more");
    let loading = plugin.render("history");
    assert_eq!(
        page_node(&loading, "log-loading-more")["children"],
        json!([
            {"type":"progress","kind":"spinner"},
            {"type":"text","muted":true,"text":"Showing 40 · Loading more…"}
        ])
    );
    assert!(find_node(&loading["params"]["nodes"], "log-pagination").is_none());
    let last = plugin.settled("history");
    let rows = page_node(&last, "log-entries")["items"].as_array().unwrap();
    assert_eq!(rows.len(), 41);
    assert_eq!(rows[40]["text"], "r1 · Create directory");
    assert!(find_node(&last["params"]["nodes"], "log-pagination").is_none());
    plugin.finish();
}

#[test]
fn history_searches_earlier_revisions_and_jumps_across_repositories() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("work");
    let alpha = workspace.join("alpha");
    let beta = workspace.join("beta");
    create_copy(temp.path(), "repo-alpha", &alpha);
    create_copy(temp.path(), "repo-beta", &beta);
    create_copy(temp.path(), "repo-empty", &workspace.join("empty"));
    let url = repo_url(&temp.path().join("repo-alpha"));
    fs::write(alpha.join("--legacy.txt"), "first\n").unwrap();
    svn(&alpha, "svn", &["add", "--", "--legacy.txt"]);
    svn(&alpha, "svn", &["commit", "-m", "Ancient-entry seed"]);
    fs::write(alpha.join("--legacy.txt"), "second\n").unwrap();
    svn(&alpha, "svn", &["commit", "-m", "Update text"]);
    for revision in 3..=15 {
        let path = format!("{url}/dir-{revision}");
        let message = format!("Alpha {revision}");
        svn(temp.path(), "svn", &["mkdir", &path, "-m", &message]);
    }
    let beta_url = repo_url(&temp.path().join("repo-beta"));
    for revision in 1..=2 {
        let path = format!("{beta_url}/dir-{revision}");
        let message = if revision == 2 {
            "Alpha in beta"
        } else {
            "Beta entry"
        };
        svn(temp.path(), "svn", &["mkdir", &path, "-m", message]);
    }

    let mut plugin = Plugin::start_initialized(
        &workspace,
        &temp.path().join("state"),
        json!({"locale":"en-US","settings":{"logPageSize":10}}),
    );
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","tab":7,"width":1200,"height":500}),
    );
    let first = plugin.settled("history");
    let assert_normal_page = |frame: &Value| {
        assert!(find_node(&frame["params"]["nodes"], "log-search-banner").is_none());
        assert!(find_node(&frame["params"]["nodes"], "log-search-footer").is_none());
        assert_eq!(
            page_node(frame, "log-entries")["items"]
                .as_array()
                .unwrap()
                .len(),
            10
        );
        assert!(find_node(&frame["params"]["nodes"], "log-pagination").is_some());
    };
    assert_normal_page(&first);
    let change_filter = |plugin: &mut Plugin, value: &str| {
        plugin.notify(
            "winc/input",
            json!({"page":"history","tab":7,"id":"log-filter","value":value}),
        );
        plugin.settled("history")
    };
    let submit_search = |plugin: &mut Plugin, value: &str| {
        plugin.notify(
            "winc/submit",
            json!({"page":"history","tab":7,"id":"log-filter","value":value}),
        );
    };
    let settled_search = |plugin: &Plugin, query: &str, shown: usize, has_more: bool| {
        let result = plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/notify", "{frame}");
            frame["method"] == "winc/render"
                && frame["params"]["page"] == "history"
                && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
        });
        assert_eq!(page_node(&result, "log-filter")["value"], query);
        let container = if shown == 0 {
            "log-empty-state"
        } else {
            "log-list"
        };
        let children = page_node(&result, container)["children"]
            .as_array()
            .unwrap();
        let footer = children.last().unwrap();
        assert_eq!(footer["center"], true);
        assert_eq!(footer["children"][0]["id"], "log-search-footer");
        let link = json!({"text":"Back to log","link":"log-clear-search"});
        let spans = if shown == 0 {
            json!([link])
        } else if has_more {
            json!([format!("{shown} found · "), {"text":"Load more","link":"log-more"}, " · ", link])
        } else {
            json!([format!("{shown} found · "), link])
        };
        assert_eq!(footer["children"][0]["spans"], spans);
        for id in ["log-pagination", "log-remote-search", "log-search-banner"] {
            assert!(
                find_node(&result["params"]["nodes"], id).is_none(),
                "{result}"
            );
        }
        result
    };
    let log_commands = |plugin: &mut Plugin| {
        plugin.notify("winc/pageOpened", json!({"page":"output"}));
        let commands = plugin.render("output")["params"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|node| node["text"].as_str())
            .filter(|text| text.starts_with("$ svn log "))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        plugin.notify("winc/pageClosed", json!({"page":"output"}));
        commands
    };

    let empty = change_filter(&mut plugin, "Ancient-entry");
    assert_eq!(
        page_node(&empty, "log-empty-state")["children"][0]["text"],
        "No matching revisions"
    );
    assert_eq!(
        page_node(&empty, "log-remote-search")["spans"],
        json!(["0 of 10 loaded · ", {"text":"Search repository","link":"log-search-remote"}])
    );
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    assert!(!output.contains("--search="), "{output}");
    plugin.notify("winc/pageClosed", json!({"page":"output"}));
    change_filter(&mut plugin, "");
    let original_pick = &page_node(&first, "log-entries")["items"][1]["id"];
    plugin.notify("winc/change", json!({"page":"history","tab":7,"id":"log-entries","property":"selected","value":original_pick}));
    let original = plugin.settled("history");
    assert_eq!(
        page_node(&original, "log-entries")["selected"],
        *original_pick
    );

    submit_search(&mut plugin, "  Ancient-entry  ");
    let match_by_message = settled_search(&plugin, "Ancient-entry", 1, false);
    let entry = page_node(&match_by_message, "log-entries");
    assert_eq!(entry["items"].as_array().unwrap().len(), 1);
    assert_eq!(entry["items"][0]["text"], "r1 · Ancient-entry seed");
    assert_eq!(entry["selected"], entry["items"][0]["id"]);
    group(page_node(&match_by_message, "log-changes"), "--legacy.txt");
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    assert_eq!(
        output
            .matches("$ svn log --xml --quiet --limit 1 -r HEAD:1")
            .count(),
        3,
        "{output}"
    );
    let search = "$ svn log --xml --verbose --search=Ancient-entry -r ";
    assert_eq!(output.matches(search).count(), 2, "{output}");
    for range in ["15:1", "2:1"] {
        assert!(output.contains(&format!("{search}{range}")), "{output}");
    }
    plugin.notify("winc/pageClosed", json!({"page":"output"}));

    change_filter(&mut plugin, "--legacy.txt");
    plugin.click("history", "log-search-remote");
    let match_by_path = settled_search(&plugin, "--legacy.txt", 2, false);
    let rows = page_node(&match_by_path, "log-entries");
    assert_eq!(rows["items"].as_array().unwrap().len(), 2);
    assert_eq!(rows["items"][0]["text"], "r2 · Update text");
    let older = &rows["items"][1];
    plugin.notify("winc/change", json!({"page":"history","tab":7,"id":"log-entries","property":"selected","value":older["id"]}));
    let picked = plugin.settled("history");
    assert_eq!(page_node(&picked, "log-entries")["selected"], older["id"]);
    group(page_node(&picked, "log-changes"), "--legacy.txt");
    plugin.click("history", "log-refresh");
    assert_eq!(
        page_node(
            &settled_search(&plugin, "--legacy.txt", 2, false),
            "log-entries"
        )["items"],
        rows["items"]
    );

    let revision = change_filter(&mut plugin, "r11");
    assert_eq!(
        page_node(&revision, "log-remote-search")["spans"],
        json!([{"text":"Go to r11","link":"log-search-remote"}])
    );
    plugin.click("history", "log-search-remote");
    let jump = settled_search(&plugin, "r11", 1, false);
    let items = page_node(&jump, "log-entries")["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["text"], "r11 · Alpha 11");
    assert!(items[0]["detail"].as_str().unwrap().ends_with(" · alpha"));
    assert_eq!(page_node(&jump, "log-detail")["children"][0]["text"], "r11");
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    assert!(output.contains("E160006"), "{output}");
    assert!(output.contains("--search=--legacy.txt"), "{output}");
    plugin.notify("winc/pageClosed", json!({"page":"output"}));

    let before = log_commands(&mut plugin);
    let cleared = change_filter(&mut plugin, "  ");
    assert_normal_page(&cleared);
    assert_eq!(page_node(&cleared, "log-filter")["value"], "");
    assert_eq!(
        page_node(&cleared, "log-entries"),
        page_node(&original, "log-entries")
    );
    assert_eq!(
        page_node(&cleared, "log-pagination"),
        page_node(&original, "log-pagination")
    );
    assert_eq!(log_commands(&mut plugin), before);

    submit_search(&mut plugin, "Alpha");
    let first_search_page = settled_search(&plugin, "Alpha", 10, true);
    let first_search_items = page_node(&first_search_page, "log-entries")["items"]
        .as_array()
        .unwrap();
    assert_eq!(first_search_items.len(), 10);
    assert_eq!(first_search_items[0]["text"], "r2 · Alpha in beta");
    assert_eq!(first_search_items[9]["text"], "r7 · Alpha 7");
    let before = log_commands(&mut plugin);
    plugin.click("history", "log-more");
    let loading = plugin.until(|frame| {
        frame["method"] == "winc/render"
            && find_node(&frame["params"]["nodes"], "log-loading-more").is_some()
    });
    let progress = page_node(&loading, "log-loading-more");
    assert_eq!(progress["children"][0]["kind"], "spinner");
    assert_eq!(progress["children"][1]["text"], "10 found · Loading more…");
    let second_search_page = settled_search(&plugin, "Alpha", 14, false);
    let search_items = page_node(&second_search_page, "log-entries")["items"]
        .as_array()
        .unwrap();
    assert_eq!(&search_items[..10], first_search_items);
    for (item, revision) in search_items[10..].iter().zip((3..=6).rev()) {
        assert_eq!(item["text"], format!("r{revision} · Alpha {revision}"));
    }
    assert_eq!(log_commands(&mut plugin), before);

    plugin.click("history", "log-clear-search");
    let set = plugin.next("winc/setInput");
    assert_eq!(set["params"]["value"], "");
    let restored = plugin.settled("history");
    assert_eq!(
        page_node(&restored, "log-entries"),
        page_node(&original, "log-entries")
    );
    assert_normal_page(&restored);
    assert_eq!(log_commands(&mut plugin), before);

    plugin.click("history", "log-more");
    let full = plugin.settled("history");
    let full_entries = page_node(&full, "log-entries");
    assert_eq!(full_entries["items"].as_array().unwrap().len(), 17);
    assert!(find_node(&full["params"]["nodes"], "log-pagination").is_none());
    submit_search(&mut plugin, "absent-search-fixture");
    let empty = settled_search(&plugin, "absent-search-fixture", 0, false);
    assert_eq!(
        page_node(&empty, "log-empty-state")["children"][0]["text"],
        "No matching revisions"
    );
    let before = log_commands(&mut plugin);
    plugin.click("history", "log-clear-search");
    let set = plugin.next("winc/setInput");
    assert_eq!(
        set["params"],
        json!({"page":"history","tab":7,"id":"log-filter","value":""})
    );
    let restored = plugin.settled("history");
    assert_eq!(page_node(&restored, "log-filter")["value"], "");
    assert_eq!(page_node(&restored, "log-entries"), full_entries);
    assert!(find_node(&restored["params"]["nodes"], "log-search-footer").is_none());
    assert_eq!(log_commands(&mut plugin), before);

    submit_search(&mut plugin, "R11");
    settled_search(&plugin, "R11", 1, false);
    submit_search(&mut plugin, "  ");
    let restored = plugin.settled("history");
    assert_eq!(page_node(&restored, "log-entries"), full_entries);
    submit_search(&mut plugin, "r11");
    settled_search(&plugin, "r11", 1, false);
    change_filter(&mut plugin, "Alpha");
    plugin.click("history", "log-refresh");
    let refreshed = plugin.settled("history");
    assert!(find_node(&refreshed["params"]["nodes"], "log-search-footer").is_none());
    assert!(find_node(&refreshed["params"]["nodes"], "log-pagination").is_none());
    assert_eq!(
        page_node(&refreshed, "log-remote-search")["spans"],
        json!(["9 of 10 loaded · ", {"text":"Search repository","link":"log-search-remote"}])
    );
    assert_eq!(page_node(&refreshed, "log-filter")["value"], "Alpha");
    let refreshed = change_filter(&mut plugin, "");
    submit_search(&mut plugin, "r11");
    settled_search(&plugin, "r11", 1, false);
    let restored = change_filter(&mut plugin, "");
    assert_normal_page(&restored);
    assert_eq!(
        page_node(&restored, "log-entries"),
        page_node(&refreshed, "log-entries")
    );
    plugin.finish();
}

#[test]
fn history_pagination_uses_the_configured_page_size_on_open_and_refresh() {
    if !available() {
        return;
    }
    const REVISIONS: usize = 17;
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let url = repo_url(&temp.path().join("repo"));
    for revision in 1..=REVISIONS {
        let path = format!("{url}/dir-{revision}");
        svn(
            temp.path(),
            "svn",
            &["mkdir", &path, "-m", "Create directory"],
        );
    }

    let mut plugin = Plugin::start_initialized(
        &copy,
        &temp.path().join("state"),
        json!({"locale":"en-US","settings":{"logPageSize":10}}),
    );
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":1200,"height":480}),
    );
    let assert_page = |frame: &Value, count| {
        let rows = page_node(frame, "log-entries")["items"].as_array().unwrap();
        assert_eq!(rows.len(), count);
        for (row, revision) in rows.iter().zip((1..=REVISIONS).rev()) {
            assert_eq!(row["text"], format!("r{revision} · Create directory"));
        }
        let pagination = find_node(&frame["params"]["nodes"], "log-pagination");
        if count < REVISIONS {
            assert_eq!(
                pagination.unwrap()["spans"],
                json!([
                    format!("Showing {count} · "), {"text":"Load more","link":"log-more"}
                ])
            );
        } else {
            assert!(pagination.is_none());
        }
    };
    assert_page(&plugin.settled("history"), 10);
    plugin.click("history", "log-more");
    assert_page(&plugin.settled("history"), REVISIONS);

    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"logPageSize":12}}),
    );
    assert_page(&plugin.settled("history"), REVISIONS);
    plugin.click("history", "log-refresh");
    assert_page(&plugin.settled("history"), 12);
    plugin.click("history", "log-more");
    assert_page(&plugin.settled("history"), REVISIONS);

    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    for size in [10, 12] {
        assert_eq!(
            output
                .matches(&format!("$ svn log --xml --verbose --limit {size} -r"))
                .count(),
            2,
            "{output}"
        );
    }
    plugin.finish();
}

#[test]
#[cfg(unix)]
fn history_loads_multiple_repositories_in_parallel_and_pages_the_merged_log() {
    use std::{
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("work");
    for (repository, revisions) in [("beta", 4), ("alpha", 13), ("offline", 0)] {
        let name = format!("repo-{repository}");
        create_copy(temp.path(), &name, &workspace.join(repository));
        let url = repo_url(&temp.path().join(name));
        for revision in 1..=revisions {
            let path = format!("{url}/dir-{revision}");
            let message = format!("{repository} {revision}");
            svn(temp.path(), "svn", &["mkdir", &path, "-m", &message]);
        }
    }
    let alpha = repo_url(&temp.path().join("repo-alpha"));
    svn(&workspace, "svn", &["checkout", &alpha, "alpha-mirror"]);

    let wrapper = temp.path().join("gated-svn");
    fs::write(
        &wrapper,
        "#!/bin/sh\nif { [ \"$1\" = info ] || [ \"$1\" = log ]; } && [ -f \"../hold-$1\" ]; then\n  : > \"../started-$1-${PWD##*/}\"\n  while [ -f \"../hold-$1\" ]; do sleep 0.02; done\nfi\nexec svn \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let mut plugin = Plugin::start_initialized(
        &workspace,
        &temp.path().join("state"),
        json!({"locale":"en-US","settings":{"svnPath":wrapper,"logPageSize":10}}),
    );
    plugin.open_changes();
    fs::rename(
        temp.path().join("repo-offline"),
        temp.path().join("unavailable"),
    )
    .unwrap();
    for command in ["info", "log"] {
        fs::write(workspace.join(format!("hold-{command}")), "").unwrap();
    }
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    for command in ["info", "log"] {
        let deadline = Instant::now() + Duration::from_secs(5);
        for repository in ["alpha", "alpha-mirror", "beta", "offline"] {
            let marker = workspace.join(format!("started-{command}-{repository}"));
            while !marker.is_file() {
                assert!(
                    Instant::now() < deadline,
                    "svn {command} for {repository} did not start while its peers were blocked"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        fs::remove_file(workspace.join(format!("hold-{command}"))).unwrap();
    }

    let error = plugin.next("winc/notify");
    assert_eq!(error["params"]["level"], "error");
    let first = plugin.settled("history");
    let expected: Vec<_> = [("alpha", 13), ("beta", 4)]
        .into_iter()
        .flat_map(|(repository, end)| {
            (1..=end)
                .rev()
                .map(move |revision| format!("r{revision} · {repository} {revision}"))
        })
        .collect();
    let assert_entries = |frame: &Value, expected: &[String]| {
        let rows = page_node(frame, "log-entries")["items"].as_array().unwrap();
        let titles: Vec<_> = rows
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect();
        assert_eq!(titles, expected);
    };
    assert_entries(&first, &expected[..10]);
    assert!(find_node(&first["params"]["nodes"], "log-pagination").is_some());
    plugin.click("history", "log-more");
    let last = plugin.settled("history");
    assert_entries(&last, &expected);
    assert!(find_node(&last["params"]["nodes"], "log-pagination").is_none());

    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output").to_string();
    assert_eq!(
        output
            .matches("$ svn log --xml --verbose --limit 10 -r 3:1")
            .count(),
        2,
        "{output}"
    );
    plugin.finish();
}

#[test]
fn ai_commit_message_uses_selected_context_and_discards_stale_replies() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (_, copy) = layout_repo(temp.path());
    let tracked = [
        "readme.txt",
        "large1.txt",
        "large2.txt",
        "large3.txt",
        "large4.txt",
        "large5.txt",
    ];
    for name in tracked {
        fs::write(copy.join(name), "base\n").unwrap();
    }
    svn(&copy, "svn", &["add", "--force", "."]);
    svn(
        &copy,
        "svn",
        &["commit", "-m", "docs: seed the repository\n\nOld body"],
    );
    svn(&copy, "svn", &["update"]);
    fs::write(copy.join("readme.txt"), "selected summary\n").unwrap();
    for name in &tracked[1..] {
        fs::write(copy.join(name), "long patch line\n".repeat(6000)).unwrap();
    }
    fs::write(copy.join("binary.bin"), b"\0BINARY-PAYLOAD").unwrap();
    fs::write(copy.join("new.txt"), "brand-new selected text\n").unwrap();
    fs::write(copy.join("skipped.txt"), "not selected\n").unwrap();

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let page = plugin.open_changes();
    let button = page_node(&page, "generate-message");
    assert_eq!(button["icon"], "winc:generate");
    assert_eq!(button["disabled"], true);
    assert_eq!(button["tooltip"], "Generate commit message");
    let repo = first_repo(&page);
    plugin.checked(group(repo, "Changes"), true);
    let new = group(repo, "Unversioned")["items"].as_array().unwrap();
    for file in new.iter().filter(|file| file["text"] != "skipped.txt") {
        plugin.checked(file, true);
    }
    let selected = plugin.until(|frame| {
        find_node(&frame["params"]["nodes"], "commit")
            .is_some_and(|item| item["text"] == "Commit (8)")
    });
    assert_eq!(page_node(&selected, "commit")["disabled"], false);

    const GENERATE: &str = "winc/generateCommitMessage";
    let old_draft = "docs: previous draft";
    plugin.notify(
        "winc/input",
        json!({"page":"changes","id":"message","value":old_draft}),
    );
    plugin.click("changes", "generate-message");
    let collecting = plugin.until(|frame| {
        find_node(&frame["params"]["nodes"], "cancel-job").is_some()
            && find_node(&frame["params"]["nodes"], "generate-message")
                .is_some_and(|button| button["icon"] == "winc:stop")
    });
    assert_eq!(page_node(&collecting, "commit")["disabled"], true);
    let request = plugin.next(GENERATE);
    let params = &request["params"];
    assert_eq!(params["branch"], "trunk");
    assert_eq!(params["recentCommits"][0], "docs: seed the repository");
    let changes = params["changes"].as_str().unwrap();
    assert!(changes.contains("copy (trunk) · 8 selected"));
    assert!(changes.contains("+selected summary"));
    assert!(changes.contains("+brand-new selected text"));
    assert!(changes.contains("binary.bin (binary)"));
    assert!(!changes.contains("BINARY-PAYLOAD"));
    assert!(!changes.contains("skipped.txt"));
    let (_, patches) = changes.split_once("Selected patches:\n").unwrap();
    assert!(patches.len() <= 64 << 10);
    assert!(patches.contains("[Patch truncated]"));
    let waiting = plugin.settled("changes");
    let stop = page_node(&waiting, "generate-message");
    assert_eq!(stop["icon"], "winc:stop");
    assert_eq!(stop["tooltip"], "Stop generating commit message");
    assert_eq!(stop["disabled"], false);
    assert_eq!(page_node(&waiting, "commit")["disabled"], true);
    let blocked = |plugin: &Plugin| {
        let frame = plugin.until(|frame| {
            assert!(
                !matches!(
                    frame["method"].as_str(),
                    Some("winc/showConfirm" | "winc/showPick" | "$/cancelRequest")
                ),
                "commit altered the active generation: {frame}"
            );
            frame["method"] == "winc/notify"
        });
        assert_eq!(
            frame["params"],
            json!({
                "message":"AI is generating the commit message. Wait for it to finish or stop generation before committing.",
                "level":"error"
            })
        );
    };
    plugin.notify(
        "winc/submit",
        json!({"page":"changes","id":"message","value":old_draft}),
    );
    blocked(&plugin);
    let generated = "docs: describe the selected changes\n\nExplain the context";
    plugin.answer(&request, json!({"message":generated}));
    assert_eq!(plugin.next("winc/setInput")["params"]["value"], generated);
    let completed = plugin.settled("changes");
    assert_eq!(page_node(&completed, "message")["value"], generated);
    assert_eq!(page_node(&completed, "commit")["disabled"], false);

    // svn diff is local, so a missing remote repository degrades only the log context.
    fs::rename(temp.path().join("repo"), temp.path().join("unavailable")).unwrap();
    plugin.click("changes", "generate-message");
    let request = plugin.next(GENERATE);
    assert_eq!(request["params"]["recentCommits"], json!([]));
    assert!(
        request["params"]["changes"]
            .as_str()
            .unwrap()
            .contains("+selected summary")
    );
    plugin.click("changes", "generate-message");
    assert_eq!(
        plugin.next("$/cancelRequest")["params"]["id"],
        request["id"]
    );
    let stopped = plugin.until(|frame| {
        find_node(&frame["params"]["nodes"], "generate-message")
            .is_some_and(|button| button["icon"] == "winc:generate")
    });
    assert_eq!(page_node(&stopped, "commit")["disabled"], false);
    plugin.answer(&request, json!({"message":"cancelled answer"}));

    let check_draft = |plugin: &mut Plugin, draft: &str| {
        plugin.notify(
            "winc/input",
            json!({"page":"changes","id":"message","value":draft}),
        );
        plugin.click("changes", "path-layout");
        plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/setInput", "{frame}");
            assert_ne!(frame["method"], "winc/notify", "{frame}");
            find_node(&frame["params"]["nodes"], "message")
                .is_some_and(|input| input["value"] == draft)
        });
    };
    check_draft(&mut plugin, "manual draft");

    plugin.click("changes", "generate-message");
    let request = plugin.next(GENERATE);
    protocol::write(
        &mut plugin.input,
        &json!({"jsonrpc":"2.0","id":request["id"],
        "error":{"code":-32004,"message":"winc/generateCommitMessage grant expired"}}),
    )
    .unwrap();
    let notice = plugin.next("winc/notify");
    assert_eq!(
        notice["params"],
        json!({"level":"info","message":"The operation timed out. Please try again."})
    );
    check_draft(&mut plugin, "still my draft");

    plugin.click("changes", "generate-message");
    let request = plugin.next(GENERATE);
    protocol::write(&mut plugin.input, &json!({
        "jsonrpc":"2.0","id":request["id"],"error":{"code":-32015,"message":"host already notified"}
    })).unwrap();
    check_draft(&mut plugin, "still my draft");

    plugin.click("changes", "generate-message");
    let request = plugin.next(GENERATE);
    plugin.click("changes", "commit");
    blocked(&plugin);
    plugin.click("changes", "generate-message");
    assert_eq!(
        plugin.next("$/cancelRequest")["params"]["id"],
        request["id"]
    );
    plugin.answer(
        &request,
        json!({"message":"answer after stopping generation"}),
    );
    check_draft(&mut plugin, "commit was blocked");

    plugin.click("changes", "generate-message");
    let request = plugin.next(GENERATE);
    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    plugin.notify("winc/workspaceChanged", json!({"path":plain}));
    assert_eq!(
        plugin.next("$/cancelRequest")["params"]["id"],
        request["id"]
    );
    plugin.answer(&request, json!({"message":"answer from the old workspace"}));
    plugin.notify("winc/pageOpened", json!({"page":"changes"}));
    plugin.until(|frame| {
        assert_ne!(frame["method"], "winc/setInput", "{frame}");
        frame["method"] == "winc/render" && frame["params"]["page"] == "changes"
    });
    plugin.finish();
}

#[test]
fn sidebar_directory_layout_folds_paths_and_restores_preference() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (_, copy) = layout_repo(temp.path());
    let parent = "src/a/b";
    fs::create_dir_all(copy.join(parent)).unwrap();
    for file in [
        "src/a/b/one.txt",
        "src/a/b/two.txt",
        "src/a/b/listed.txt",
        "other.txt",
    ] {
        fs::write(copy.join(file), "base\n").unwrap();
    }
    svn(&copy, "svn", &["add", "src", "other.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    svn(
        &copy,
        "svn",
        &["changelist", "review", "src/a/b/listed.txt"],
    );
    for file in [
        "src/a/b/one.txt",
        "src/a/b/two.txt",
        "src/a/b/listed.txt",
        "src/a/b/new.txt",
        "other.txt",
    ] {
        fs::write(copy.join(file), "draft\n").unwrap();
    }
    let state = temp.path().join("state");
    let mut plugin = Plugin::start(&copy, &state);
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"changes","width":200,"height":400}),
    );
    let flat = plugin.settled("changes");
    let toolbar = page_node(&flat, "changes-toolbar");
    assert_eq!(toolbar["direction"], "row");
    assert_eq!(toolbar["gap"], 1);
    assert_eq!(toolbar["children"].as_array().unwrap().len(), 7);
    let toggle = page_node(&flat, "path-layout");
    assert_eq!(toggle["icon"], "winc:folder");
    assert_eq!(toggle["tooltip"], "Switch to directory tree");
    assert_eq!(page_node(&flat, "repository")["options"][1], "copy");
    assert_eq!(first_repo(&flat)["detail"], "trunk");
    assert!(find_node(&flat["params"]["nodes"], "changes-context").is_none());
    let repo = first_repo(&flat);
    assert_text_menu(
        repo,
        &[
            "update",
            "check-incoming",
            "branch-switch",
            "branch-copy",
            "branch-merge",
            "cleanup",
            "edit-ignore",
            "revert-repo",
            "remove-repo",
        ],
    );
    assert_text_menu(
        group(group(repo, "Changes"), "one.txt"),
        &[
            "diff",
            "open-file",
            "file-history",
            "changelist",
            "revert",
            "delete",
        ],
    );
    assert_text_menu(
        group(group(repo, "review"), "listed.txt"),
        &[
            "diff",
            "open-file",
            "file-history",
            "changelist",
            "unchangelist",
            "revert",
            "delete",
        ],
    );
    assert_text_menu(
        group(group(repo, "Unversioned"), "new.txt"),
        &["open-file", "add", "ignore", "delete-unversioned"],
    );

    plugin.notify(
        "winc/pageResized",
        json!({"page":"changes","width":130,"height":400}),
    );
    let narrow = plugin.settled("changes");
    let tools = &page_node(&narrow, "changes-toolbar")["children"];
    assert!(find_node(tools, "update").is_none());
    assert!(find_node(tools, "history").is_none());
    assert_eq!(page_node(&narrow, "path-layout")["disabled"], false);
    plugin.click("changes", "manage");
    let menu = plugin.next("winc/showPick");
    let labels = menu["params"]["items"].as_array().unwrap();
    assert!(labels.iter().any(|item| item["label"] == "Update"));
    assert!(labels.iter().any(|item| item["label"] == "SVN log"));
    assert!(
        labels
            .iter()
            .any(|item| item["label"] == "Add working copy…")
    );
    assert!(
        !labels
            .iter()
            .any(|item| item["label"] == "Switch to directory tree")
    );
    plugin.answer(&menu, json!({"index":null}));

    plugin.notify(
        "winc/pageResized",
        json!({"page":"changes","width":280,"height":400}),
    );
    let wide = plugin.settled("changes");
    assert_eq!(page_node(&wide, "changes-toolbar")["gap"], 1);
    assert_eq!(page_node(&wide, "repository")["value"], 1);
    plugin.click("changes", "path-layout");
    let tree = plugin.settled("changes");
    let toggle = page_node(&tree, "path-layout");
    assert_eq!(toggle["icon"], "winc:list");
    assert_eq!(toggle["tooltip"], "Switch to flat list");
    let modified = group(first_repo(&tree), "Changes");
    let directory = group(modified, parent);
    assert_eq!(directory["count"], 2);
    assert_eq!(directory["expanded"], true);
    assert_eq!(directory["icon"], "winc:folder");
    assert_eq!(directory["checked"], false);
    let original_file = directory["items"][0]["id"].clone();
    assert_ne!(
        directory["id"],
        group(group(first_repo(&tree), "review"), parent)["id"]
    );
    let expanded = |plugin: &mut Plugin, row: &Value, open: bool| {
        plugin.notify("winc/change", json!({
            "page":"changes","id":"changes-tree","item":row["id"],"property":"expanded","value":open
        }));
    };
    expanded(&mut plugin, directory, false);
    let bulk = |plugin: &mut Plugin, open: bool| {
        plugin.click("changes", "toggle-fold-all");
        let reset = plugin.next("winc/update");
        assert_eq!(reset["params"]["id"], "changes-tree");
        assert_eq!(reset["params"]["node"]["searchable"], false);
        let neutral = &reset["params"]["node"]["items"][0];
        assert!(neutral.get("expanded").is_none());
        let folder = group(group(neutral, "Changes"), parent);
        assert!(folder.get("expanded").is_none());
        let render = plugin.settled("changes");
        assert_eq!(page_node(&render, "changes-tree")["searchable"], true);
        let repo = first_repo(&render);
        assert_eq!(repo["expanded"], open);
        assert_eq!(group(repo, "Changes")["expanded"], open);
        assert_eq!(group(group(repo, "Changes"), parent)["expanded"], open);
        assert_eq!(group(group(repo, "review"), parent)["expanded"], open);
        assert_eq!(
            group(group(group(repo, "Changes"), parent), "one.txt")["id"],
            original_file
        );
        assert_eq!(
            page_node(&render, "toggle-fold-all")["tooltip"],
            if open { "Collapse all" } else { "Expand all" }
        );
    };
    bulk(&mut plugin, false);
    // Given false at the host, but locally opened before the plugin's next render.
    expanded(&mut plugin, first_repo(&tree), true);
    let toolbar = plugin.next("winc/update");
    assert_eq!(toolbar["params"]["id"], "changes-toolbar");
    assert_eq!(
        find_node(&toolbar["params"]["node"]["children"], "toggle-fold-all").unwrap()["icon"],
        "icons/collapse-all.svg"
    );
    bulk(&mut plugin, false);
    bulk(&mut plugin, true);
    plugin.checked(directory, true);
    let selected = plugin.settled("changes");
    assert_eq!(page_node(&selected, "commit")["text"], "Commit (2)");
    let repo = first_repo(&selected);
    let chosen = group(group(repo, "Changes"), parent);
    assert_eq!(chosen["checked"], true);
    assert!(
        chosen["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["checked"] == true)
    );
    assert_eq!(group(group(repo, "Changes"), "other.txt")["checked"], false);
    assert_eq!(group(group(repo, "review"), parent)["checked"], false);
    assert_eq!(group(group(repo, "Unversioned"), parent)["checked"], false);
    plugin.checked(chosen, false);
    assert_eq!(
        page_node(&plugin.settled("changes"), "commit")["text"],
        "Commit (0)"
    );
    plugin.checked(group(group(repo, "Unversioned"), parent), true);
    assert_eq!(
        page_node(&plugin.settled("changes"), "commit")["text"],
        "Commit (1)"
    );

    plugin.click("changes", "path-layout");
    let flat = plugin.settled("changes");
    assert_eq!(page_node(&flat, "commit")["text"], "Commit (1)");
    assert_eq!(
        group(group(first_repo(&flat), "Changes"), "one.txt")["id"],
        original_file
    );
    plugin.click("changes", "path-layout");
    plugin.settled("changes");
    plugin.finish();

    let mut reopened = Plugin::start(&copy, &state);
    let saved = reopened.open_changes();
    assert_eq!(
        group(group(first_repo(&saved), "Changes"), parent)["count"],
        2
    );
    reopened.click("changes", "path-layout");
    reopened.settled("changes");
    reopened.finish();
    let mut reopened = Plugin::start(&copy, &state);
    let saved = reopened.open_changes();
    assert_eq!(
        group(group(first_repo(&saved), "Changes"), "one.txt")["id"],
        original_file
    );
    reopened.finish();
}

#[test]
fn sidebar_folder_actions_keep_revert_and_add_within_the_group_and_path() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (_, copy) = layout_repo(temp.path());
    let folder = "src/config";
    let regular = "src/config/app.txt";
    let review = "src/config/review.txt";
    let sibling = "src/config-sibling/other.txt";
    let added = "src/config/new.txt";
    let nested = "src/config/new-folder/child.txt";
    let untracked = "src/config-sibling/keep.txt";
    fs::create_dir_all(copy.join(folder)).unwrap();
    fs::create_dir_all(copy.join("src/config-sibling")).unwrap();
    for file in [regular, review, sibling] {
        fs::write(copy.join(file), "base\n").unwrap();
    }
    svn(&copy, "svn", &["add", "src"]);
    svn(&copy, "svn", &["propset", "fixture:folder", "base", folder]);
    svn(&copy, "svn", &["commit", "-m", "seed folders"]);
    svn(&copy, "svn", &["changelist", "review", review]);
    svn(
        &copy,
        "svn",
        &["propset", "fixture:folder", "draft", folder],
    );
    fs::create_dir(copy.join("src/config/new-folder")).unwrap();
    for file in [regular, review, sibling, added, nested, untracked] {
        fs::write(copy.join(file), "draft\n").unwrap();
    }

    let mut plugin = Plugin::start_with_capabilities(
        &copy,
        &temp.path().join("state"),
        "en-US",
        json!({"requests":["winc/showConfirm"]}),
    );
    plugin.open_changes();
    plugin.click("changes", "path-layout");
    let tree = plugin.settled("changes");
    let repo = first_repo(&tree);
    let changed = group(group(group(repo, "Changes"), "src"), "config");
    let listed = group(group(repo, "review"), folder);
    let unversioned = group(group(group(repo, "Unversioned"), "src"), "config");
    for row in [changed, listed] {
        assert_eq!(
            row["menu"],
            json!([
                {"id":"folder-history","title":"View folder history"},
                {"id":"changelist-group","title":"Move folder changes to changelist…"},
                {"id":"revert-group","title":"Revert changes in this folder"}
            ])
        );
    }
    assert_eq!(
        unversioned["menu"],
        json!([{"id":"add-group","title":"Add folder items to SVN"}])
    );

    let file_path = group(changed, "app.txt")["tooltip"].as_str().unwrap();
    let folder_path = std::path::Path::new(file_path).parent().unwrap();
    for confirm in [false, true] {
        plugin.row_action(changed, "revert-group");
        let prompt = plugin.next("winc/showConfirm");
        assert_eq!(fs::read_to_string(copy.join(regular)).unwrap(), "draft\n");
        assert_eq!(prompt["params"]["title"], "Revert changes in this folder?");
        assert_eq!(prompt["params"]["confirm"], "Revert");
        assert_eq!(prompt["params"]["destructive"], true);
        assert_eq!(
            prompt["params"]["detail"],
            format!(
                "{}\nChanges (2)\n\nLocal changes in the listed scope will be discarded.",
                folder_path.display()
            )
        );
        plugin.answer(&prompt, json!({"confirmed":confirm}));
    }
    notice_text(&plugin, "Changes reverted");
    assert_eq!(fs::read_to_string(copy.join(regular)).unwrap(), "base\n");
    assert_eq!(
        svn(&copy, "svn", &["propget", "fixture:folder", folder]).trim(),
        "base"
    );
    for file in [review, sibling, added, nested, untracked] {
        assert_eq!(fs::read_to_string(copy.join(file)).unwrap(), "draft\n");
    }

    plugin.row_action(listed, "folder-history");
    let open = plugin.next("winc/runCommand");
    assert_eq!(open["params"]["command"], "page:winc.svn.history");
    plugin.answer(&open, json!({"ran":true}));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":560,"height":300}),
    );
    let log = plugin.settled("history");
    assert_eq!(
        page_node(&log, "log-header")["children"][0]["children"][5]["text"],
        folder
    );
    assert_eq!(
        page_node(&log, "log-entries")["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    plugin.row_action(listed, "revert-group");
    let prompt = plugin.next("winc/showConfirm");
    assert!(
        prompt["params"]["detail"]
            .as_str()
            .unwrap()
            .contains("\nreview (1)\n")
    );
    plugin.answer(&prompt, json!({"confirmed":true}));
    notice_text(&plugin, "Changes reverted");
    assert_eq!(fs::read_to_string(copy.join(review)).unwrap(), "base\n");
    assert_eq!(fs::read_to_string(copy.join(sibling)).unwrap(), "draft\n");

    plugin.row_action(unversioned, "add-group");
    let tree = plugin.until(|frame| {
        frame["method"] == "winc/render"
            && frame["params"]["page"] == "changes"
            && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
            && frame["params"]["nodes"].to_string().contains("child.txt")
    });
    let status = svn(&copy, "svn", &["status"]).replace('\\', "/");
    for file in [added, nested] {
        assert!(
            status
                .lines()
                .any(|line| line.starts_with('A') && line.ends_with(file))
        );
    }
    assert!(
        status
            .lines()
            .any(|line| line.starts_with('?') && line.ends_with(untracked))
    );
    let changed = group(group(group(first_repo(&tree), "Changes"), "src"), "config");
    plugin.row_action(changed, "revert-group");
    let prompt = plugin.next("winc/showConfirm");
    assert!(
        prompt["params"]["detail"]
            .as_str()
            .unwrap()
            .contains("\nChanges (3)\n")
    );
    plugin.answer(&prompt, json!({"confirmed":true}));
    notice_text(&plugin, "Changes reverted");
    let status = svn(&copy, "svn", &["status"]).replace('\\', "/");
    assert!(!status.lines().any(|line| line.starts_with('A')));
    assert_eq!(fs::read_to_string(copy.join(nested)).unwrap(), "draft\n");
    assert_eq!(fs::read_to_string(copy.join(sibling)).unwrap(), "draft\n");
    plugin.finish();
}

#[test]
fn sidebar_folder_history_works_for_conflicts_and_remote_only_directories() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (url, copy) = layout_repo(temp.path());
    let peer = temp.path().join("peer");
    let conflict = "src/conflict/entry.txt";
    fs::create_dir_all(copy.join("src/conflict")).unwrap();
    fs::write(copy.join(conflict), "base\n").unwrap();
    svn(&copy, "svn", &["add", "src"]);
    svn(&copy, "svn", &["commit", "-m", "seed existing folder"]);
    svn(
        temp.path(),
        "svn",
        &["checkout", &format!("{url}/trunk"), "peer"],
    );
    fs::write(copy.join(conflict), "local\n").unwrap();
    fs::write(peer.join(conflict), "remote\n").unwrap();
    svn(&peer, "svn", &["commit", "-m", "change existing folder"]);
    svn(&copy, "svn", &["update", "--accept", "postpone"]);

    let remote = "src/new @配置";
    fs::create_dir_all(peer.join(remote).join("sub")).unwrap();
    fs::write(peer.join(remote).join("sub/file.txt"), "remote only\n").unwrap();
    svn(&peer, "svn", &["add", &format!("{remote}@")]);
    svn(&peer, "svn", &["commit", "-m", "add remote-only folder"]);
    assert!(!copy.join(remote).exists());

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.open_changes();
    plugin.click("changes", "path-layout");
    let tree = plugin.settled("changes");
    plugin.row_action(first_repo(&tree), "check-incoming");
    notice_text(&plugin, "Found ");
    let tree = plugin.settled("changes");
    let repo = first_repo(&tree);
    let conflict_folder = group(group(repo, "Conflicts"), "src/conflict");
    let incoming_folder = group(group(group(repo, "Incoming"), "src"), "new @配置");
    assert_text_menu(
        group(conflict_folder, "entry.txt"),
        &[
            "open-file",
            "merge",
            "resolve-local",
            "resolve-remote",
            "resolve-working",
            "file-history",
            "revert",
        ],
    );
    for (row, path, expected) in [
        (conflict_folder, "src/conflict", "change existing folder"),
        (incoming_folder, remote, "add remote-only folder"),
    ] {
        assert!(row.get("checked").is_none());
        assert_eq!(
            row["menu"],
            json!([{"id":"folder-history","title":"View folder history"}])
        );
        plugin.checked(row, true);
        assert_eq!(
            page_node(&plugin.settled("changes"), "commit")["text"],
            "Commit (0)"
        );
        plugin.row_action(row, "folder-history");
        let open = plugin.next("winc/runCommand");
        assert_eq!(open["params"]["command"], "page:winc.svn.history");
        plugin.answer(&open, json!({"ran":true}));
        plugin.notify(
            "winc/pageOpened",
            json!({"page":"history","width":560,"height":300}),
        );
        let log = plugin.settled("history");
        assert_eq!(
            page_node(&log, "log-header")["children"][0]["children"][5]["text"],
            path
        );
        assert!(
            page_node(&log, "log-entries")["items"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
    }
    plugin.finish();
}

#[test]
fn history_layout_follows_global_sidebar_until_overridden_across_projects_and_restarts() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    for (copy, repository) in [(&first, "repo-1"), (&second, "repo-2")] {
        create_copy(temp.path(), repository, copy);
        fs::create_dir(copy.join("src")).unwrap();
        fs::write(copy.join("src/file.txt"), "base").unwrap();
        svn(copy, "svn", &["add", "src"]);
        svn(copy, "svn", &["commit", "-m", "initial"]);
        fs::write(copy.join("src/file.txt"), "change").unwrap();
        svn(copy, "svn", &["commit", "-m", "change"]);
    }
    let state = temp.path().join("state");
    fs::create_dir(&state).unwrap();
    let file = state.join("repositories.json");
    let legacy = json!({"directoryTree":true,"messages":["previous"],"manual":[],"hidden":[]});
    fs::write(&file, json!({first.to_str().unwrap():legacy}).to_string()).unwrap();

    let open_log = |plugin: &mut Plugin, icon: &str| {
        plugin.notify("winc/pageOpened", json!({"page":"history"}));
        let log = plugin.settled("history");
        assert_eq!(page_node(&log, "log-path-layout")["icon"], icon);
    };
    let mut plugin = Plugin::start(&first, &state);
    assert_eq!(
        page_node(&plugin.open_changes(), "path-layout")["icon"],
        "winc:folder"
    );
    open_log(&mut plugin, "winc:folder");
    plugin.click("changes", "path-layout");
    let inherited = plugin.settled("history");
    assert_eq!(
        page_node(&inherited, "log-path-layout")["icon"],
        "winc:list"
    );
    assert_eq!(
        group(
            group(page_node(&inherited, "log-changes"), "src"),
            "file.txt"
        )["detail"],
        ""
    );
    plugin.settled("changes");

    plugin.notify("winc/workspaceChanged", json!({"path":second}));
    plugin.hidden_workspace_pages();
    let changes = plugin.settled("changes");
    assert_eq!(page_node(&changes, "path-layout")["icon"], "winc:list");
    open_log(&mut plugin, "winc:list");
    plugin.click("history", "log-path-layout");
    let flat = plugin.settled("history");
    assert_eq!(page_node(&flat, "log-path-layout")["icon"], "winc:folder");
    assert_eq!(
        group(page_node(&flat, "log-changes"), "file.txt")["detail"],
        "src"
    );
    plugin.notify("winc/workspaceChanged", json!({"path":first}));
    plugin.hidden_workspace_pages();
    assert_eq!(
        page_node(&plugin.settled("changes"), "path-layout")["icon"],
        "winc:list"
    );
    open_log(&mut plugin, "winc:folder");
    plugin.finish();

    let mut reopened = Plugin::start(&second, &state);
    assert_eq!(
        page_node(&reopened.open_changes(), "path-layout")["icon"],
        "winc:list"
    );
    open_log(&mut reopened, "winc:folder");
    for icon in ["winc:folder", "winc:list"] {
        reopened.click("changes", "path-layout");
        reopened.until(|frame| {
            frame["params"]["page"] == "changes"
                && find_node(&frame["params"]["nodes"], "path-layout")
                    .is_some_and(|button| button["icon"] == icon)
        });
    }
    reopened.click("history", "log-refresh");
    assert_eq!(
        page_node(&reopened.settled("history"), "log-path-layout")["icon"],
        "winc:folder"
    );
    reopened.finish();

    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(
        saved["_global"],
        json!({"directoryTree":true,"logDirectoryTree":false})
    );
    assert_eq!(saved[first.to_str().unwrap()], legacy);
}

#[test]
fn clean_sidebar_shows_only_the_expanded_repository_group_in_the_scroll_area() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (_, copy) = layout_repo(temp.path());
    let tracked = copy.join("tracked.txt");
    fs::write(&tracked, "committed content\n").unwrap();
    svn(&copy, "svn", &["add", "tracked.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    svn(&copy, "svn", &["update"]);

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let clean = plugin.open_changes();
    assert_eq!(page_node(&clean, "path-layout")["disabled"], false);
    assert_eq!(page_node(&clean, "toggle-fold-all")["disabled"], false);
    assert_eq!(
        page_node(&clean, "toggle-fold-all")["tooltip"],
        "Collapse all"
    );
    assert_eq!(
        page_node(&clean, "incoming-check")["tooltip"],
        "Check incoming"
    );
    assert_eq!(page_node(&clean, "history")["tooltip"], "View log");

    plugin.click("changes", "path-layout");
    let toggled = plugin.settled("changes");
    assert_eq!(page_node(&toggled, "path-layout")["icon"], "winc:list");
    for frame in [&clean, &toggled] {
        let children = page_node(frame, "changes-scroll")["children"]
            .as_array()
            .unwrap();
        assert_eq!(children.len(), 1);
        let tree = &children[0];
        assert_eq!(tree["id"], "changes-tree");
        assert!(!tree.to_string().contains("No local changes"));
        assert_eq!(tree["items"].as_array().unwrap().len(), 1);
        let group = quiet_group(frame).unwrap();
        assert_eq!(group["text"], "Repositories without changes");
        assert_eq!(group["count"], 1);
        assert_eq!(group["expanded"], true);
        let repos = group["items"].as_array().unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0]["text"], "copy");
        assert_eq!(repos[0]["detail"], "trunk");
        assert!(repos[0].get("count").is_none());
        for id in [
            "clean-actions",
            "clean-incoming",
            "clean-history",
            "recent-commits-card",
            "recent-commits",
        ] {
            assert!(find_node(&frame["params"]["nodes"], id).is_none());
        }
    }
    plugin.finish();
}

#[test]
fn quiet_repository_group_follows_changes_and_keeps_a_manual_fold_until_workspace_switch() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let alpha = workspace.join("alpha");
    let beta = workspace.join("beta");
    create_copy(temp.path(), "repo-alpha", &alpha);
    create_copy(temp.path(), "repo-beta", &beta);
    let mut plugin = Plugin::start(&workspace, &temp.path().join("state"));

    let assert_group = |frame: &Value, dirty: bool, expanded| {
        let tree = page_node(frame, "changes-tree");
        assert_eq!(
            tree["items"].as_array().unwrap().len(),
            if dirty { 2 } else { 1 }
        );
        if dirty {
            assert_eq!(tree["items"][0]["text"], "alpha");
        }
        let quiet = quiet_group(frame).unwrap();
        assert_eq!(quiet["expanded"], expanded);
        assert_eq!(quiet["count"], if dirty { 1 } else { 2 });
        assert_eq!(quiet["items"][if dirty { 0 } else { 1 }]["text"], "beta");
    };
    assert_group(&plugin.open_changes(), false, true);
    let draft = alpha.join("draft.txt");
    for manual in [false, true] {
        if manual {
            plugin.notify(
                "winc/change",
                json!({"page":"changes","id":"changes-tree",
                "item":"quiet-repositories","property":"expanded","value":false}),
            );
            plugin.click("changes", "path-layout");
            assert_group(&plugin.settled("changes"), false, false);
        }
        fs::write(&draft, "local change\n").unwrap();
        plugin.notify("winc/filesChanged", json!({"files":[{"path":draft}]}));
        assert_group(&plugin.settled("changes"), true, false);
        fs::remove_file(&draft).unwrap();
        plugin.notify("winc/filesChanged", json!({"files":[{"path":draft}]}));
        assert_group(&plugin.settled("changes"), false, !manual);
    }

    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    plugin.notify("winc/workspaceChanged", json!({"path":plain}));
    let empty = plugin.settled("changes");
    assert_eq!(
        page_node(&empty, "changes-scroll")["children"],
        json!([{"type":"text","text":"No SVN working copies","muted":true}])
    );
    plugin.notify("winc/workspaceChanged", json!({"path":workspace}));
    assert_group(&plugin.settled("changes"), false, true);
    plugin.finish();
}

fn branch_pick_without_card(plugin: &Plugin, title: &str, expect_clear: bool) -> Value {
    let mut rendered_changes = false;
    let pick = plugin.until(|frame| {
        assert!(
            find_node(&frame["params"]["nodes"], "svn-branch-step").is_none(),
            "{frame}"
        );
        rendered_changes |=
            frame["method"] == "winc/render" && frame["params"]["page"] == "changes";
        frame["method"] == "winc/showPick"
    });
    assert!(
        !expect_clear || rendered_changes,
        "clear the card before requesting a picker"
    );
    assert_eq!(pick["params"]["title"], title);
    pick
}

#[test]
fn branch_copy_switch_and_tag_work_on_a_real_repository() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (url, copy) = layout_repo(temp.path());
    fs::write(copy.join("tracked.txt"), "committed trunk\n").unwrap();
    svn(&copy, "svn", &["add", "tracked.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    svn(&copy, "svn", &["update"]);
    fs::write(copy.join("tracked.txt"), "local draft\n").unwrap();
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let status = plugin.next("winc/setStatus");
    assert_eq!(status["params"]["text"], "copy · trunk (1)");
    let rendered = plugin.open_changes();
    assert_eq!(first_repo(&rendered)["detail"], "trunk");

    plugin.row_action(first_repo(&rendered), "branch-copy");
    pick_label(&mut plugin, "Branch under branches/");
    enter(
        &mut plugin,
        "feature @测试",
        "Branch name",
        "e.g. feature-login",
    );
    enter(
        &mut plugin,
        "create feature branch",
        "Commit message",
        "Briefly explain why you are creating it",
    );
    pick_label(&mut plugin, "Switch now");
    let dirty = plugin.next("winc/showPick");
    assert!(
        dirty["params"]["title"]
            .as_str()
            .unwrap()
            .contains("Local changes exist")
    );
    plugin.answer(&dirty, json!({"index":1}));
    notice_text(&plugin, "Working copy switched");
    assert!(
        svn(&copy, "svn", &["info", "--show-item", "url", "."])
            .contains("/branches/feature%20@%E6%B5%8B%E8%AF%95")
    );
    assert_eq!(
        fs::read_to_string(copy.join("tracked.txt")).unwrap(),
        "local draft\n"
    );
    assert_eq!(
        svn(&copy, "svn", &["cat", "-r", "BASE", "tracked.txt"]),
        "committed trunk\n"
    );

    // Use the More menu on a single working copy and decline the optional switch.
    plugin.click("changes", "manage");
    pick_label(&mut plugin, "Create branch / tag");
    pick_label(&mut plugin, "Tag under tags/");
    enter(&mut plugin, "v1", "Tag name", "e.g. v1.2.0");
    enter(
        &mut plugin,
        "tag release v1",
        "Commit message",
        "Briefly explain why you are creating it",
    );
    pick_label(&mut plugin, "Keep current working copy");
    let branch = plugin.settled("changes");
    assert_eq!(first_repo(&branch)["detail"], "branches/feature @测试");
    assert_eq!(
        svn(
            &copy,
            "svn",
            &["cat", &format!("{url}/tags/v1/tracked.txt")]
        ),
        "committed trunk\n"
    );

    plugin.row_action(first_repo(&branch), "branch-switch");
    let candidates = branch_pick_without_card(&plugin, "Switch branch / tag", false);
    let labels = candidates["params"]["items"].as_array().unwrap();
    assert!(
        labels
            .iter()
            .any(|row| row["label"] == "Enter URL manually…")
    );
    let tag = labels
        .iter()
        .position(|row| row["label"] == "tags/v1")
        .unwrap();
    plugin.answer(&candidates, json!({"index":tag}));
    // First decline the dirty switch, then exercise the typed URL path.
    let dirty = plugin.next("winc/showPick");
    plugin.answer(&dirty, json!({"index":0}));
    let old = plugin.settled("changes");
    assert_eq!(first_repo(&old)["detail"], "branches/feature @测试");
    plugin.notify("winc/pageOpened", json!({"page":"history"}));
    let log = plugin.settled("history");
    assert!(
        page_node(&log, "log-entries")["items"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("create feature branch")
    );
    plugin.click("changes", "manage");
    pick_label(&mut plugin, "Switch branch / tag");
    pick_label(&mut plugin, "Enter URL manually…");
    enter(
        &mut plugin,
        &format!("{url}/tags/v1"),
        "Repository URL",
        "e.g. https://svn.example.com/repo/trunk",
    );
    confirm(&mut plugin);
    notice_text(&plugin, "Working copy switched");
    let log = plugin.settled("history");
    assert!(
        page_node(&log, "log-entries")["items"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with("tag release v1")
    );
    assert!(
        svn(&copy, "svn", &["info", "--show-item", "url", "."])
            .trim()
            .ends_with("/tags/v1")
    );
    assert_eq!(
        fs::read_to_string(copy.join("tracked.txt")).unwrap(),
        "local draft\n"
    );
    plugin.finish();
}

#[test]
fn branch_picker_denied_by_host_offers_to_continue_from_the_sidebar() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let initial = plugin.open_changes();
    plugin.row_action(first_repo(&initial), "branch-copy");
    let pick = branch_pick_without_card(&plugin, "Create branch / tag", false);
    protocol::write(
        &mut plugin.input,
        &json!({"jsonrpc":"2.0","id":pick["id"],
        "error":{"code":-32004,"message":"winc/showPick interaction expired"}}),
    )
    .unwrap();

    let fallback = plugin.render("changes");
    assert_eq!(page_node(&fallback, "branch-continue")["text"], "Choose…");
    let notice = plugin.next("winc/notify");
    assert_eq!(
        notice["params"],
        json!({"level":"info",
        "message":"Continue the branch operation from the SVN sidebar"})
    );
    plugin.until(|frame| {
        assert_ne!(frame["method"], "winc/notify", "{frame}");
        frame["method"] == "winc/render" && frame["params"]["page"] == "changes"
    });

    plugin.click("changes", "branch-continue");
    let retry = branch_pick_without_card(&plugin, "Create branch / tag", true);
    assert_eq!(retry["params"]["items"], pick["params"]["items"]);
    plugin.answer(&retry, json!({"index":null}));
    plugin.finish();
}

#[cfg(unix)]
#[test]
fn slow_branch_listing_waits_in_the_sidebar_and_can_be_resumed_from_more() {
    use std::os::unix::fs::PermissionsExt;

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let slow_svn = temp.path().join("slow-svn");
    fs::write(
        &slow_svn,
        "#!/bin/sh\nif [ \"$1\" = ls ]; then sleep 4; fi\nexec svn \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&slow_svn, fs::Permissions::from_mode(0o755)).unwrap();
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"svnPath":slow_svn}}),
    );
    let initial = plugin.open_changes();
    plugin.row_action(first_repo(&initial), "branch-switch");
    let delayed = plugin.until(|frame| {
        assert_ne!(
            frame["method"], "winc/showPick",
            "the expired grant must leave a card"
        );
        find_node(&frame["params"]["nodes"], "svn-branch-step").is_some()
    });
    assert_eq!(page_node(&delayed, "branch-continue")["text"], "Choose…");
    notice_text(
        &plugin,
        "Continue the branch operation from the SVN sidebar",
    );

    plugin.click("changes", "manage");
    pick_label(&mut plugin, "Continue branch operation…");
    let resumed = branch_pick_without_card(&plugin, "Switch branch / tag", true);
    protocol::write(
        &mut plugin.input,
        &json!({"jsonrpc":"2.0","id":resumed["id"],
        "error":{"code":-32000,"message":"Picker unavailable"}}),
    )
    .unwrap();
    let restored = plugin.render("changes");
    assert_eq!(
        page_node(&restored, "svn-branch-step"),
        page_node(&delayed, "svn-branch-step")
    );
    notice_text(&plugin, "Picker unavailable");

    plugin.click("changes", "branch-continue");
    let retry = branch_pick_without_card(&plugin, "Switch branch / tag", true);
    plugin.answer(&retry, json!({"index":null}));
    let cancelled = plugin.settled("changes");
    assert!(find_node(&cancelled["params"]["nodes"], "svn-branch-step").is_none());
    plugin.finish();
}

#[allow(
    clippy::disallowed_methods,
    reason = "compare existing fixture paths without a host crate dependency"
)]
fn canonical_fixture_path(path: impl AsRef<std::path::Path>) -> std::path::PathBuf {
    fs::canonicalize(path).unwrap()
}

#[test]
#[cfg(unix)]
fn history_working_file_actions_fetch_once_and_guard_unsaved_buffers() {
    use std::{
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let file = copy.join("file.txt");
    let other = copy.join("other.txt");
    fs::write(&file, "before\n").unwrap();
    fs::write(&other, "original\n").unwrap();
    svn(&copy, "svn", &["add", "file.txt", "other.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    fs::write(&file, "historical\n").unwrap();
    svn(&copy, "svn", &["delete", "other.txt"]);
    svn(&copy, "svn", &["commit", "-m", "revision"]);
    fs::write(&file, "working\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    let file = canonical_fixture_path(file);
    let hold = temp.path().join("hold-cat");
    let started = temp.path().join("cat-started");
    let wrapper = temp.path().join("hold-svn");
    fs::write(
        &wrapper,
        "#!/bin/sh\nif [ \"$1\" = cat ] && [ \"$3\" != BASE ] && [ -f ../hold-cat ]; then\n  touch ../cat-started\n  while [ -f ../hold-cat ]; do sleep 0.02; done\nfi\nexec svn \"$@\"\n",
    ).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let mut plugin = Plugin::start_initialized(
        &copy,
        &temp.path().join("state"),
        json!({"locale":"en-US","settings":{"svnPath":wrapper},"capabilities":{"requests":["winc/showConfirm"]}}),
    );
    plugin.open_changes();
    let open_page = || json!({"page":"history","width":800,"height":500});
    plugin.notify("winc/pageOpened", open_page());
    let history = plugin.settled("history");
    let changes = page_node(&history, "log-changes");
    let row = group(changes, "file.txt");
    let deleted = group(changes, "other.txt");
    let open_menu = |row: &Value| -> Value {
        row["menu"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "log-open-local")
            .unwrap()
            .clone()
    };
    assert_eq!(
        open_menu(row),
        json!({"id":"log-open-local","title":"Open working file","disabled":false})
    );
    assert_eq!(open_menu(deleted)["disabled"], true);
    let action = |plugin: &mut Plugin, row: &Value, action: &str| {
        plugin.notify(
            "winc/treeAction",
            json!({"page":"history","id":"log-changes","item":row["id"],"action":action}),
        );
    };
    action(&mut plugin, row, "log-open-local");
    assert_eq!(plugin.next("winc/openFile")["params"]["path"], json!(file));
    action(&mut plugin, deleted, "log-open-local");
    notice_text(&plugin, "No working file at this repository path");

    let wait_for_cat = || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.is_file() {
            assert!(Instant::now() < deadline, "svn cat did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    fs::write(&hold, "").unwrap();
    action(&mut plugin, row, "log-local");
    plugin.status("Reading revisions (copy)…");
    wait_for_cat();
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    plugin.render("output");
    plugin.notify("winc/pageClosed", json!({"page":"output"}));
    fs::remove_file(&hold).unwrap();
    let diff = plugin.next("winc/showDiff");
    assert_no_revision_diff_id(&diff);
    assert_eq!(diff["params"]["left"]["text"], "historical\n");
    assert_eq!(diff["params"]["right"]["path"], json!(file));
    protocol::write(&mut plugin.input, &json!({"jsonrpc":"2.0","id":diff["id"],"error":{"code":-32004,"message":"expired showDiff"}})).unwrap();
    notice_text(&plugin, "Contents ready.");
    action(&mut plugin, row, "log-local");
    let retry = plugin.next("winc/showDiff");
    assert_eq!(retry["params"], diff["params"]);
    plugin.answer(&retry, json!({}));

    let check_cats = |plugin: &mut Plugin, expected| {
        plugin.notify("winc/pageOpened", json!({"page":"output"}));
        let output = plugin.render("output");
        assert_eq!(
            revision_cat_lines(&output)
                .into_iter()
                .filter(|line| line.contains("/file.txt@2"))
                .count(),
            expected,
            "{output}"
        );
        plugin.notify("winc/pageClosed", json!({"page":"output"}));
    };
    let restore = |plugin: &mut Plugin| {
        action(plugin, row, "log-restore");
        let dialog = plugin.next("winc/showConfirm");
        assert_eq!(dialog["params"]["destructive"], true);
        plugin.answer(&dialog, json!({"confirmed":true}));
    };
    restore(&mut plugin);
    plugin.next("winc/setFileMarks");
    assert_eq!(fs::read_to_string(&file).unwrap(), "historical\n");
    check_cats(&mut plugin, 1);

    plugin.notify("winc/pageClosed", json!({"page":"history"}));
    plugin.notify("winc/pageOpened", open_page());
    plugin.settled("history");
    fs::write(&file, "new working file\n").unwrap();
    fs::remove_file(&started).unwrap();
    fs::write(&hold, "").unwrap();
    restore(&mut plugin);
    plugin.status("Reading revisions (copy)…");
    wait_for_cat();
    plugin.notify(
        "winc/documentOpened",
        json!({"document":88,"path":file,"text":"unsaved edit","modified":true}),
    );
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    plugin.render("output");
    plugin.notify("winc/pageClosed", json!({"page":"output"}));
    fs::remove_file(&hold).unwrap();
    notice_text(&plugin, "Save the editor buffer before restoring");
    assert_eq!(fs::read_to_string(&file).unwrap(), "new working file\n");

    plugin.notify("winc/documentClosed", json!({"document":88}));
    restore(&mut plugin);
    plugin.next("winc/setFileMarks");
    assert_eq!(fs::read_to_string(&file).unwrap(), "historical\n");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o640
    );
    action(&mut plugin, row, "log-local");
    let cached = plugin.until(|frame| {
        assert!(
            !frame["params"]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("Reading revisions")),
            "{frame}"
        );
        frame["method"] == "winc/showDiff"
    });
    assert_eq!(cached["params"], diff["params"]);
    plugin.answer(&cached, json!({}));
    check_cats(&mut plugin, 2);
    plugin.finish();
}

#[test]
fn reverse_merge_applies_a_revision_to_the_working_copy_without_committing() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let url = repo_url(&temp.path().join("repo"));
    let file = copy.join("one.txt");
    let other = copy.join("two.txt");
    for path in [&file, &other] {
        fs::write(path, "before\n").unwrap();
    }
    svn(&copy, "svn", &["add", "one.txt", "two.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    for path in [&file, &other] {
        fs::write(path, "after\n").unwrap();
    }
    svn(
        &copy,
        "svn",
        &["commit", "-m", "Update both files\n\nDetails"],
    );

    let mut plugin = Plugin::start_with_capabilities(
        &copy,
        &temp.path().join("state"),
        "en-US",
        json!({"requests":["winc/showConfirm"]}),
    );
    plugin.open_changes();
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    let log = plugin.settled("history");
    let ask = |plugin: &mut Plugin, log: &Value, path: &std::path::Path| {
        let row = group(page_node(log, "log-entries"), "r2 · Update both files");
        assert!(
            row["menu"].as_array().unwrap().iter().any(|item| item
                == &json!({"id":"log-reverse-merge","title":"Reverse-merge this revision"}))
        );
        plugin.notify("winc/treeAction", json!({"page":"history","id":"log-entries","item":row["id"],"action":"log-reverse-merge"}));
        let dialog = plugin.next("winc/showConfirm");
        assert_eq!(dialog["params"]["title"], "Reverse-merge this revision?");
        assert_eq!(dialog["params"]["destructive"], true);
        let detail = dialog["params"]["detail"].as_str().unwrap();
        let mut lines = detail.lines();
        assert_eq!(
            canonical_fixture_path(lines.next().unwrap()),
            canonical_fixture_path(path)
        );
        assert_eq!(lines.next(), Some("r2 · Update both files"));
        assert!(!detail.contains("Details"));
        assert!(detail.contains("Resolve any conflicts in the SVN sidebar."));
        dialog
    };
    let dialog = ask(&mut plugin, &log, &copy);
    plugin.answer(&dialog, json!({"confirmed":false}));
    let dialog = ask(&mut plugin, &log, &copy);
    plugin.answer(&dialog, json!({"confirmed":true}));
    let error = plugin.next("winc/notify");
    assert_eq!(
        error["params"],
        json!({"level":"error","message":"Working copy has mixed revisions; update first"})
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "after\n");

    svn(&copy, "svn", &["update"]);
    let dialog = ask(&mut plugin, &log, &copy);
    plugin.answer(&dialog, json!({"confirmed":true}));
    notice_text(&plugin, "Revision reverse-merged.");
    assert_eq!(fs::read_to_string(&file).unwrap(), "before\n");
    assert_eq!(fs::read_to_string(&other).unwrap(), "before\n");
    svn(&copy, "svn", &["revert", "-R", "."]);

    plugin.notify(
        "winc/action",
        json!({"action":"file-history","context":{"target":"file","path":file}}),
    );
    let open = plugin.next("winc/runCommand");
    plugin.answer(&open, json!({"ran":true}));
    let file_log = plugin.until(|frame| {
        frame["method"] == "winc/render"
            && frame["params"]["page"] == "history"
            && find_node(&frame["params"]["nodes"], "log-clear-path").is_some()
            && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
    });
    let dialog = ask(&mut plugin, &file_log, &file);
    plugin.answer(&dialog, json!({"confirmed":true}));
    notice_text(&plugin, "Revision reverse-merged.");
    assert_eq!(fs::read_to_string(&file).unwrap(), "before\n");
    assert_eq!(fs::read_to_string(&other).unwrap(), "after\n");
    assert_eq!(
        svn(
            &copy,
            "svn",
            &["cat", "-r", "HEAD", &format!("{url}/one.txt")]
        ),
        "after\n"
    );
    assert_eq!(
        svn(&copy, "svn", &["info", "--show-item", "revision", &url]).trim(),
        "2"
    );

    svn(&copy, "svn", &["revert", "one.txt"]);
    fs::write(&file, "local edit\n").unwrap();
    let dialog = ask(&mut plugin, &file_log, &file);
    plugin.answer(&dialog, json!({"confirmed":true}));
    notice_text(
        &plugin,
        "Revision reverse-merged with conflicts. Resolve them in the SVN sidebar.",
    );
    let status = svn(&copy, "svn", &["status", "--xml", "one.txt"]);
    assert!(status.contains("item=\"conflicted\""), "{status}");
    plugin.finish();
}

#[test]
fn merge_preview_preserves_the_working_copy_and_conflict_opens_native_merge() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (url, copy) = layout_repo(temp.path());
    let file = copy.join("same.txt");
    fs::write(&file, "base\n").unwrap();
    svn(&copy, "svn", &["add", "same.txt"]);
    svn(&copy, "svn", &["commit", "-m", "seed"]);
    let source = format!("{url}/branches/feature");
    svn(
        &copy,
        "svn",
        &["copy", &format!("{url}/trunk"), &source, "-m", "branch"],
    );
    svn(&copy, "svn", &["switch", &source]);
    fs::write(&file, "branch content\n").unwrap();
    svn(&copy, "svn", &["commit", "-m", "branch edit"]);
    let revision = svn(
        &copy,
        "svn",
        &["info", "--show-item", "last-changed-revision", "same.txt"],
    );
    svn(&copy, "svn", &["switch", &format!("{url}/trunk")]);
    fs::write(&file, "trunk content\n").unwrap();
    svn(&copy, "svn", &["commit", "-m", "trunk edit"]);
    svn(&copy, "svn", &["update"]);
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let rendered = plugin.open_changes();
    plugin.row_action(first_repo(&rendered), "branch-merge");
    pick_label(&mut plugin, "branches/feature");
    pick_label(&mut plugin, "Specify revisions…");
    let revision: u64 = revision.trim().parse().unwrap();
    let range = format!("{revision}-{}", revision + 1);
    enter(&mut plugin, &range, "Revisions", "e.g. 123,125 or 120-125");
    let confirm_merge = branch_pick_without_card(&plugin, "Apply SVN merge?", false);
    assert!(
        confirm_merge["params"]["items"][1]["label"]
            .as_str()
            .unwrap()
            .contains("1 conflict"),
        "{confirm_merge}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "trunk content\n");
    assert!(svn(&copy, "svn", &["status"]).trim().is_empty());
    plugin.answer(&confirm_merge, json!({"index":2}));
    let open = plugin.next("winc/runCommand");
    assert_eq!(open["params"]["command"], "page:winc.svn.output");
    plugin.answer(&open, json!({"ran":true}));
    let preview = plugin.render("changes");
    let card = page_node(&preview, "svn-branch-step");
    assert_eq!(card["style"], "card");
    assert_eq!(card["children"][0]["text"], "copy · Merge preview ready");
    assert_eq!(card["children"][1]["muted"], true);
    assert!(
        card["children"][1]["text"]
            .as_str()
            .unwrap()
            .contains("1 conflict")
    );
    assert_eq!(
        page_node(&preview, "branch-continue")["text"],
        "Review merge…"
    );
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output");
    let serialized = output["params"]["nodes"].to_string();
    assert!(
        serialized.contains(&format!("--dry-run -c {range}")) && serialized.contains("same.txt"),
        "{serialized}"
    );
    let after_opening_output = plugin.render("changes");
    assert_eq!(page_node(&after_opening_output, "svn-branch-step"), card);

    plugin.click("changes", "branch-continue");
    let resumed = branch_pick_without_card(&plugin, "Apply SVN merge?", true);
    plugin.answer(&resumed, json!({"index":1}));
    notice_text(&plugin, "Changes merged.");
    assert!(
        svn(&copy, "svn", &["status"])
            .lines()
            .any(|line| line.starts_with('C') && line.ends_with("same.txt"))
    );
    plugin.notify("winc/pageOpened", json!({"page":"changes"}));
    let conflicted = plugin.settled("changes");
    let row = &group(first_repo(&conflicted), "Conflicts")["items"][0];
    plugin.notify(
        "winc/click",
        json!({"page":"changes","id":"changes-tree","item":row["id"]}),
    );
    let merge = plugin.next("winc/openMerge");
    let text = |key: &str| fs::read_to_string(merge["params"][key].as_str().unwrap()).unwrap();
    assert_eq!(text("ours"), "trunk content\n");
    assert_eq!(text("theirs"), "branch content\n");
    plugin.answer(&merge, json!({"document":45}));
    fs::write(&file, "resolved by user\n").unwrap();
    plugin.notify("winc/mergeResolved", json!({"document":45,"path": file}));
    plugin.next("winc/setFileMarks");
    assert!(
        !svn(&copy, "svn", &["status"])
            .lines()
            .any(|line| line.starts_with('C'))
    );
    plugin.finish();
}

#[test]
fn merging_all_eligible_revisions_uses_the_previewed_source_revision() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (url, copy) = layout_repo(temp.path());
    let source = format!("{url}/branches/feature");
    svn(
        &copy,
        "svn",
        &["copy", &format!("{url}/trunk"), &source, "-m", "branch"],
    );
    svn(temp.path(), "svn", &["checkout", &source, "feature"]);
    let feature = temp.path().join("feature");
    fs::write(feature.join("reviewed.txt"), "ready to merge\n").unwrap();
    svn(&feature, "svn", &["add", "reviewed.txt"]);
    svn(&feature, "svn", &["commit", "-m", "reviewed change"]);
    svn(&copy, "svn", &["update"]);

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    let rendered = plugin.open_changes();
    plugin.row_action(first_repo(&rendered), "branch-merge");
    pick_label(&mut plugin, "branches/feature");
    pick_label(&mut plugin, "All eligible revisions");
    let preview = plugin.next("winc/showPick");
    assert!(
        preview["params"]["items"][1]["label"]
            .as_str()
            .unwrap()
            .contains("1 affected path"),
        "{preview}"
    );
    assert!(!copy.join("reviewed.txt").exists());

    fs::write(feature.join("later.txt"), "arrived after preview\n").unwrap();
    svn(&feature, "svn", &["add", "later.txt"]);
    svn(&feature, "svn", &["commit", "-m", "later change"]);
    plugin.answer(&preview, json!({"index":1}));
    notice_text(&plugin, "Changes merged.");
    assert_eq!(
        fs::read_to_string(copy.join("reviewed.txt")).unwrap(),
        "ready to merge\n"
    );
    assert!(!copy.join("later.txt").exists());
    assert!(
        svn(&copy, "svn", &["propget", "svn:mergeinfo", "."]).contains("/branches/feature:2-3")
    );
    plugin.finish();
}

#[test]
fn history_directories_comparison_and_patch_use_real_revision_content() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (_, copy) = layout_repo(temp.path());
    let folder_path = "src/api/welfare/equipment";
    let source_path = format!("{folder_path}/source @.txt");
    let new_path = format!("{folder_path}/new.txt");
    fs::create_dir_all(copy.join(folder_path)).unwrap();
    fs::write(copy.join(&source_path), "before\n").unwrap();
    fs::write(copy.join("remove.txt"), "removed\n").unwrap();
    svn(&copy, "svn", &["add", "src", "remove.txt"]);
    svn(&copy, "svn", &["commit", "-m", "base files"]);
    fs::write(copy.join(&source_path), "after\n").unwrap();
    fs::write(copy.join(&new_path), "added\n").unwrap();
    fs::write(
        copy.join("zz-patch.txt"),
        format!("{}end of patch\n", "paged patch line 测试\n".repeat(3_000)),
    )
    .unwrap();
    svn(&copy, "svn", &["add", &new_path, "zz-patch.txt"]);
    svn(&copy, "svn", &["delete", "remove.txt"]);
    svn(&copy, "svn", &["commit", "-m", "review changes"]);

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.open_changes();
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    let log = plugin.settled("history");
    let entries = &page_node(&log, "log-entries")["items"];
    let base = entries
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "r2 · base files")
        .unwrap()
        .clone();
    let head = entries
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["text"] == "r3 · review changes")
        .unwrap()
        .clone();
    assert_text_menu(&head, &["log-base", "log-patch", "log-reverse-merge"]);
    let action = |plugin: &mut Plugin, id: &str, row: &Value, action: &str| {
        plugin.notify(
            "winc/treeAction",
            json!({"page":"history","id":id,"item":row["id"],"action":action}),
        )
    };
    assert_eq!(page_node(&log, "log-entries")["selected"], head["id"]);
    let toolbar = page_node(&log, "log-files-header");
    assert_eq!(toolbar["children"][0]["text"], "Changed files (4)");
    assert_eq!(toolbar["children"][1]["id"], "log-path-layout");
    assert_eq!(toolbar["children"][1]["icon"], "winc:folder");
    assert_eq!(toolbar["children"][2]["id"], "log-detail-patch");
    let flat_src = group(page_node(&log, "log-changes"), "source @.txt");
    assert_eq!(flat_src["detail"], folder_path);
    assert_eq!(flat_src["tooltip"], format!("/trunk/{source_path}"));
    plugin.click("history", "log-path-layout");
    let tree = plugin.settled("history");
    assert_eq!(page_node(&tree, "log-path-layout")["icon"], "winc:list");
    assert_eq!(
        page_node(&tree, "log-files-header")["children"][0]["text"],
        "Changed files (4)"
    );
    let folder = group(page_node(&tree, "log-changes"), folder_path);
    assert_eq!(folder["tooltip"], format!("/trunk/{folder_path}"));
    let entry = folder["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["file"] == "source @.txt")
        .unwrap();
    assert_eq!(entry["mark"], "modified");
    assert!(entry["menu"].is_array());
    assert_eq!(entry["id"], flat_src["id"]);
    plugin.notify(
        "winc/click",
        json!({"page":"history","id":"log-changes","item":entry["id"]}),
    );
    let diff = plugin.next("winc/showDiff");
    assert_eq!(diff["params"]["title"], "source @.txt · r2 ↔ r3");
    assert_eq!(diff["params"]["left"]["title"], "r2 · source @.txt");
    assert_eq!(diff["params"]["right"]["title"], "r3 · source @.txt");
    assert_eq!(diff["params"]["right"]["text"], "after\n");
    plugin.answer(&diff, json!({}));
    action(&mut plugin, "log-changes", entry, "log-local");
    let diff = plugin.next("winc/showDiff");
    assert_eq!(diff["params"]["title"], "source @.txt · r3 ↔ Working copy");
    assert_eq!(diff["params"]["left"]["text"], "after\n");
    plugin.answer(&diff, json!({}));
    plugin.click("history", "log-path-layout");
    let flat = plugin.settled("history");
    assert_eq!(page_node(&flat, "log-path-layout")["icon"], "winc:folder");
    assert_eq!(
        group(page_node(&flat, "log-changes"), "source @.txt")["id"],
        entry["id"]
    );

    action(&mut plugin, "log-entries", &base, "log-base");
    let marked = plugin.settled("history");
    let target = page_node(&marked, "log-entries")["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == head["id"])
        .unwrap();
    assert_text_menu(
        target,
        &["log-base", "log-compare", "log-patch", "log-reverse-merge"],
    );
    assert_eq!(target["menu"][1]["title"], "Compare with base r2");
    action(&mut plugin, "log-entries", &head, "log-compare");
    let compare = plugin.settled("history");
    let comparison = page_node(&compare, "log-comparison");
    assert_eq!(comparison["searchable"], true);
    assert_eq!(
        page_node(&compare, "log-path-layout")["icon"],
        "winc:folder"
    );
    let flat_comparison = group(comparison, "source @.txt");
    assert_eq!(flat_comparison["detail"], folder_path);
    let editor_compare = plugin.move_log("history", "history-tab", 23, 1000);
    assert_eq!(page_node(&editor_compare, "log-comparison"), comparison);
    assert_eq!(
        page_node(&editor_compare, "log-move-view")["icon"],
        "icons/to-dock.svg"
    );
    plugin.notify(
        "winc/treeAction",
        json!({"page":"history-tab","tab":23,"id":"log-comparison",
        "item":flat_comparison["id"],"action":"log-compared-diff"}),
    );
    let editor_diff = plugin.next("winc/showDiff");
    assert_no_revision_diff_id(&editor_diff);
    assert_eq!(editor_diff["params"]["title"], "source @.txt · r2 ↔ r3");
    assert_eq!(editor_diff["params"]["right"]["text"], "after\n");
    plugin.answer(&editor_diff, json!({}));
    let dock_compare = plugin.move_log("history-tab", "history", 24, 800);
    assert_eq!(page_node(&dock_compare, "log-comparison"), comparison);
    plugin.click("history", "log-path-layout");
    let compare_tree = plugin.settled("history");
    let compare_items = page_node(&compare_tree, "log-comparison");
    let folder = group(compare_items, folder_path);
    assert_eq!(folder["tooltip"], folder_path);
    assert_eq!(group(folder, "source @.txt")["id"], flat_comparison["id"]);
    for (name, mark, left, right) in [
        ("remove.txt", "deleted", "removed\n", ""),
        ("new.txt", "added", "", "added\n"),
        ("source @.txt", "modified", "before\n", "after\n"),
    ] {
        let file = group(
            if name == "remove.txt" {
                compare_items
            } else {
                folder
            },
            name,
        );
        assert_eq!(file["mark"], mark);
        action(&mut plugin, "log-comparison", file, "log-compared-diff");
        let diff = plugin.next("winc/showDiff");
        assert_no_revision_diff_id(&diff);
        assert_eq!(diff["params"]["title"], format!("{name} · r2 ↔ r3"));
        assert_eq!(
            diff["params"]["left"],
            json!({"title":format!("r2 · {name}"),"text":left})
        );
        assert_eq!(
            diff["params"]["right"],
            json!({"title":format!("r3 · {name}"),"text":right})
        );
        plugin.answer(&diff, json!({}));
    }
    plugin.click("history", "log-path-layout");
    let flat_compare = plugin.settled("history");
    assert_eq!(
        group(page_node(&flat_compare, "log-comparison"), "source @.txt")["detail"],
        folder_path
    );

    plugin.click("history", "log-back-detail");
    plugin.settled("history");
    plugin.click("history", "log-detail-patch");
    let patch = plugin.settled("history");
    let raw = page_node(&patch, "log-detail")["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["type"] == "code")
        .unwrap()["text"]
        .as_str()
        .unwrap();
    for line in [
        format!("Index: trunk/{source_path}").as_str(),
        "-before",
        "+after",
    ] {
        assert!(raw.lines().any(|row| row == line), "{raw}");
    }
    assert_eq!(page_node(&patch, "log-patch-previous")["disabled"], true);
    plugin.click("history", "log-patch-next");
    let last_page = plugin.settled("history");
    assert_eq!(page_node(&last_page, "log-patch-next")["disabled"], true);
    assert!(
        page_node(&last_page, "log-detail")["children"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| {
                node["type"] == "code" && node["text"].as_str().unwrap().contains("+end of patch\n")
            })
    );
    action(&mut plugin, "log-entries", &base, "log-patch");
    let base_patch = plugin.settled("history");
    assert_eq!(
        page_node(&base_patch, "log-detail")["children"][0]["text"],
        "Patch · r2"
    );
    plugin.click("history", "log-back-detail");
    let previous = plugin.settled("history");
    assert_eq!(page_node(&previous, "log-entries")["selected"], base["id"]);
    plugin.click("history", "log-refresh");
    let refreshed = plugin.settled("history");
    assert_eq!(page_node(&refreshed, "log-entries")["selected"], base["id"]);
    assert_eq!(
        page_node(&refreshed, "log-path-layout")["icon"],
        "winc:folder"
    );

    plugin.notify(
        "winc/action",
        json!({"action":"file-history","context":{"target":"file","path":copy.join(&source_path)}}),
    );
    let open = plugin.next("winc/runCommand");
    plugin.answer(&open, json!({"ran":true}));
    let file_log = plugin.settled("history");
    let entries = page_node(&file_log, "log-entries");
    assert_eq!(entries["selected"], entries["items"][0]["id"]);
    assert_eq!(entries["items"][0]["text"], "r3 · review changes");
    assert_eq!(
        group(page_node(&file_log, "log-changes"), "source @.txt")["detail"],
        folder_path
    );
    assert!(
        page_node(&file_log, "log-detail")["children"]
            .to_string()
            .contains("review changes")
    );
    plugin.finish();
}

#[test]
fn history_opens_in_the_configured_placement_after_close_and_workspace_reopen() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let file = copy.join("file.txt");
    fs::write(&file, "fixture\n").unwrap();
    svn(&copy, "svn", &["add", "file.txt"]);
    svn(&copy, "svn", &["commit", "-m", "fixture"]);
    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();

    for (page, settings) in [
        ("history", json!({})),
        ("history-tab", json!({"logPlacement":"editor"})),
    ] {
        let mut plugin = Plugin::start_initialized(
            &copy,
            &temp.path().join(page),
            json!({"locale":"en-US","settings":settings}),
        );
        plugin.open_changes();
        let accept_open = |plugin: &mut Plugin, tab: u64| {
            let command = plugin.next("winc/runCommand");
            assert_eq!(
                command["params"]["command"],
                format!("page:winc.svn.{page}")
            );
            plugin.notify(
                "winc/pageOpened",
                json!({"page":page,"tab":tab,"width":800,"height":500}),
            );
            plugin.answer(&command, json!({"ran":true}));
            plugin.settled(page)
        };

        plugin.click("changes", "history");
        let repo = accept_open(&mut plugin, 1);
        assert!(find_node(&repo["params"]["nodes"], "log-clear-path").is_none());
        plugin.notify("winc/pageClosed", json!({"page":page,"tab":1}));

        plugin.notify(
            "winc/action",
            json!({"action":"file-history","context":{"target":"file","path":file}}),
        );
        let history = accept_open(&mut plugin, 2);
        assert!(find_node(&history["params"]["nodes"], "log-clear-path").is_some());

        if page == "history-tab" {
            plugin.move_log("history-tab", "history", 3, 800);
            plugin.notify("winc/pageClosed", json!({"page":"history","tab":3}));
            plugin.click("changes", "history");
            accept_open(&mut plugin, 4);

            plugin.move_log("history-tab", "history", 5, 800);
            plugin.notify("winc/workspaceChanged", json!({"path":plain}));
            plugin.hidden_workspace_pages();
            plugin.notify("winc/workspaceChanged", json!({"path":copy}));
            plugin.settled("changes");
            plugin.click("changes", "history");
            accept_open(&mut plugin, 6);
        }
        plugin.finish();
    }
}

#[test]
fn history_placement_setting_moves_open_log_only_after_host_opens_the_target() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    fs::write(copy.join("file.txt"), "fixture\n").unwrap();
    svn(&copy, "svn", &["add", "file.txt"]);
    svn(&copy, "svn", &["commit", "-m", "fixture"]);

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.open_changes();
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","tab":1,"width":800,"height":500}),
    );
    let panel = plugin.settled("history");
    let assert_stays_open = |page: &str, frame: &Value| {
        assert_ne!(frame["method"], "winc/notify", "{frame}");
        assert!(
            !(frame["method"] == "winc/setPageVisible"
                && frame["params"]["page"] == page
                && frame["params"]["visible"] == false),
            "{frame}"
        );
    };
    let move_request = |plugin: &Plugin, from: &str, to: &str| {
        let request = plugin.until(|frame| {
            assert_stays_open(from, frame);
            frame["method"] == "winc/runCommand"
        });
        assert_eq!(request["params"]["command"], format!("page:winc.svn.{to}"));
        request
    };
    let still_rendering = |plugin: &Plugin, page: &str| {
        plugin.until(|frame| {
            assert_stays_open(page, frame);
            assert_ne!(frame["method"], "winc/runCommand", "{frame}");
            frame["method"] == "winc/render" && frame["params"]["page"] == page
        })
    };

    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"logPlacement":"editor"}}),
    );
    let request = move_request(&plugin, "history", "history-tab");
    plugin.answer(&request, json!({"ran":true}));
    still_rendering(&plugin, "history");
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history-tab","tab":2,"width":800,"height":500}),
    );
    let hidden = plugin.until(|frame| {
        frame["method"] == "winc/setPageVisible" && frame["params"]["page"] == "history"
    });
    assert_eq!(hidden["params"]["visible"], false);
    let editor = plugin.settled("history-tab");
    assert_eq!(
        page_node(&panel, "log-entries"),
        page_node(&editor, "log-entries")
    );
    plugin.notify("winc/pageClosed", json!({"page":"history","tab":1}));

    let settings = json!({"settings":{"logPlacement":"panel"}});
    plugin.notify("winc/settingsChanged", settings.clone());
    let request = move_request(&plugin, "history-tab", "history");
    protocol::write(&mut plugin.input, &json!({
        "jsonrpc":"2.0","id":request["id"],"error":{"code":-32004,"message":"expired runCommand"}
    })).unwrap();
    let kept = still_rendering(&plugin, "history-tab");
    assert_eq!(
        page_node(&kept, "log-entries"),
        page_node(&editor, "log-entries")
    );
    plugin.notify("winc/settingsChanged", settings);
    still_rendering(&plugin, "history-tab");

    plugin.notify("winc/pageClosed", json!({"page":"history-tab","tab":2}));
    plugin.click("changes", "history");
    let request = plugin.next("winc/runCommand");
    assert_eq!(request["params"]["command"], "page:winc.svn.history");
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","tab":3,"width":800,"height":500}),
    );
    plugin.answer(&request, json!({"ran":true}));
    plugin.settled("history");
    plugin.finish();
}

#[test]
fn history_moves_between_dock_and_editor_without_reloading_its_selection() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    fs::write(copy.join("file.txt"), "one\n").unwrap();
    svn(&copy, "svn", &["add", "file.txt"]);
    svn(&copy, "svn", &["commit", "-m", "review one"]);
    fs::write(copy.join("file.txt"), "two\n").unwrap();
    svn(&copy, "svn", &["commit", "-m", "review two"]);

    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.open_changes();
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","tab":1,"width":500,"height":400}),
    );
    let original = plugin.settled("history");
    assert_eq!(page_node(&original, "log-move-view")["icon"], "winc:export");
    assert_eq!(
        page_node(&original, "log-move-view")["tooltip"],
        "Move to editor"
    );
    plugin.notify(
        "winc/input",
        json!({"page":"history","tab":1,"id":"log-filter","value":"review"}),
    );
    let filtered = plugin.settled("history");
    let selected: Vec<_> = page_node(&filtered, "log-entries")["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    assert_eq!(selected.len(), 2);
    plugin.notify(
        "winc/change",
        json!({"page":"history","tab":1,"id":"log-entries",
        "property":"selectedItems","value":selected}),
    );
    plugin.settled("history");
    plugin.click("history", "log-path-layout");
    let review = plugin.settled("history");
    assert_eq!(page_node(&review, "log-path-layout")["icon"], "winc:list");
    let carried = plugin.move_log("history", "history-tab", 2, 2200);
    for id in [
        "log-entries",
        "log-review-files",
        "log-filter",
        "log-path-layout",
    ] {
        assert_eq!(page_node(&carried, id), page_node(&review, id), "{id}");
    }
    assert_eq!(
        page_node(&carried, "log-move-view")["tooltip"],
        "Move to bottom panel"
    );
    assert_eq!(
        page_node(&carried, "log-move-view")["icon"],
        "icons/to-dock.svg"
    );
    assert!(find_node(&carried["params"]["nodes"], "log-columns").is_some());

    plugin.notify("winc/pageClosed", json!({"page":"history","tab":1}));
    plugin.notify(
        "winc/input",
        json!({"page":"history","tab":1,"id":"log-filter","value":"stale"}),
    );
    plugin.notify(
        "winc/pageResized",
        json!({"page":"history-tab","tab":2,"width":539,"height":400}),
    );
    let resized = plugin.settled("history-tab");
    assert_eq!(resized["params"]["width"], "full");
    assert_eq!(page_node(&resized, "log-filter")["value"], "review");
    assert!(find_node(&resized["params"]["nodes"], "log-columns").is_none());
    plugin.notify(
        "winc/input",
        json!({"page":"history-tab","tab":2,"id":"log-filter","value":"two"}),
    );
    let single = plugin.settled("history-tab");
    assert_eq!(
        page_node(&single, "log-entries")["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let dock = plugin.move_log("history-tab", "history", 3, 800);
    assert_eq!(
        page_node(&dock, "log-changes"),
        page_node(&single, "log-changes")
    );
    assert_eq!(page_node(&dock, "log-filter")["value"], "two");

    plugin.move_log("history", "history-tab", 4, 900);
    plugin.click("changes", "history");
    let open = plugin.next("winc/runCommand");
    assert_eq!(open["params"]["command"], "page:winc.svn.history-tab");
    plugin.answer(&open, json!({"ran":true}));
    plugin.settled("history-tab");
    plugin.notify(
        "winc/action",
        json!({"action":"file-history",
        "context":{"target":"file","path":copy.join("file.txt")}}),
    );
    let open = plugin.next("winc/runCommand");
    assert_eq!(open["params"]["command"], "page:winc.svn.history-tab");
    plugin.answer(&open, json!({"ran":true}));
    let file = plugin.settled("history-tab");
    assert!(find_node(&file["params"]["nodes"], "log-clear-path").is_some());
    assert_eq!(
        page_node(&file, "log-header")["children"][0]["children"][5]["text"],
        "file.txt"
    );

    let plain = temp.path().join("plain");
    fs::create_dir(&plain).unwrap();
    plugin.notify("winc/workspaceChanged", json!({"path":plain}));
    plugin.hidden_workspace_pages();
    plugin.finish();
}

fn assert_no_revision_diff_id(frame: &Value) {
    assert!(frame["params"].get("id").is_none(), "{frame}");
}

fn revision_cat_lines(output: &Value) -> Vec<&str> {
    output["params"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str())
        .flat_map(str::lines)
        .filter(|line| line.starts_with("$ svn cat -r "))
        .collect()
}

#[test]
fn history_revision_diffs_reuse_snapshots_and_retry_expired_grants() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let path = copy.join("file.txt");
    fs::write(&path, "first\n").unwrap();
    svn(&copy, "svn", &["add", "file.txt"]);
    svn(&copy, "svn", &["commit", "-m", "first"]);
    for (subject, content) in [("second", "second\n"), ("third", "third\n")] {
        fs::write(&path, content).unwrap();
        svn(&copy, "svn", &["commit", "-m", subject]);
    }
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    let log = plugin.settled("history");
    let next_diff = |plugin: &Plugin| {
        let diff = plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/notify", "{frame}");
            frame["method"] == "winc/showDiff"
        });
        assert_no_revision_diff_id(&diff);
        diff
    };
    let check_cat_revisions = |plugin: &mut Plugin, expected: &[&str]| {
        plugin.notify("winc/pageOpened", json!({"page":"output"}));
        let output = plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/showDiff", "duplicate diff: {frame}");
            assert_ne!(frame["method"], "winc/notify", "{frame}");
            frame["method"] == "winc/render" && frame["params"]["page"] == "output"
        });
        let cats: Vec<_> = revision_cat_lines(&output)
            .into_iter()
            .map(|line| line.split_ascii_whitespace().nth(4).unwrap())
            .collect();
        assert_eq!(cats, expected, "{output}");
        plugin.notify("winc/pageClosed", json!({"page":"output"}));
    };
    let file_click = |log: &Value, tree: &str| {
        let row = group(page_node(log, tree), "file.txt");
        json!({"page":"history","id":tree,"item":row["id"]})
    };

    let click = file_click(&log, "log-changes");
    plugin.notify("winc/click", click.clone());
    plugin.notify("winc/click", click.clone());
    let diff = next_diff(&plugin);
    // Queue a click while the first request is awaiting the host's answer, too.
    plugin.notify("winc/click", click);
    assert_eq!(diff["params"]["left"]["text"], "second\n");
    assert_eq!(diff["params"]["right"]["text"], "third\n");
    assert_eq!(diff["params"]["title"], "file.txt · r2 ↔ r3");
    plugin.answer(&diff, json!({}));
    check_cat_revisions(&mut plugin, &["3", "2"]);

    let entries = page_node(&log, "log-entries");
    let selected = json!([
        group(entries, "r2 · second")["id"],
        group(entries, "r3 · third")["id"]
    ]);
    plugin.notify(
        "winc/change",
        json!({"page":"history","id":"log-entries","property":"selectedItems","value":selected}),
    );
    let review =
        plugin.until(|frame| find_node(&frame["params"]["nodes"], "log-review-files").is_some());
    let click = file_click(&review, "log-review-files");
    plugin.notify("winc/click", click.clone());
    let mut diff = next_diff(&plugin);
    assert_eq!(diff["params"]["left"]["text"], "first\n");
    assert_eq!(diff["params"]["right"]["text"], "third\n");
    assert_eq!(diff["params"]["title"], "file.txt · r1 ↔ r3");
    let params = diff["params"].clone();
    for _ in 0..2 {
        protocol::write(
            &mut plugin.input,
            &json!({"jsonrpc":"2.0","id":diff["id"],"error":{"code":-32004,"message":"expired showDiff"}}),
        )
        .unwrap();
        let ready = plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/showDiff", "duplicate diff: {frame}");
            frame["method"] == "winc/notify"
        });
        assert_eq!(
            ready["params"],
            json!({"message":"Contents ready. Click the file again to open the diff.","level":"info"})
        );
        plugin.notify("winc/click", click.clone());
        diff = next_diff(&plugin);
        assert_eq!(diff["params"], params);
    }
    plugin.answer(&diff, json!({}));
    check_cat_revisions(&mut plugin, &["1", "3", "2"]);

    let select = |plugin: &mut Plugin, row: &Value| {
        plugin.notify(
            "winc/change",
            json!({"page":"history","id":"log-entries","property":"selected","value":row["id"]}),
        );
        plugin.settled("history")
    };
    let instant_diff = |plugin: &Plugin| {
        let diff = plugin.until(|frame| {
            assert_ne!(frame["method"], "winc/notify", "{frame}");
            assert!(
                !frame["params"]["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("Reading revisions")),
                "{frame}"
            );
            frame["method"] == "winc/showDiff"
        });
        assert_no_revision_diff_id(&diff);
        diff
    };
    let second = group(entries, "r2 · second");
    let third = group(entries, "r3 · third");
    for (entry, left, right) in [
        (second, "first\n", "second\n"),
        (third, "second\n", "third\n"),
        (second, "first\n", "second\n"),
    ] {
        let single = select(&mut plugin, entry);
        plugin.notify("winc/click", file_click(&single, "log-changes"));
        let diff = instant_diff(&plugin);
        assert_eq!(diff["params"]["left"]["text"], left);
        assert_eq!(diff["params"]["right"]["text"], right);
        plugin.answer(&diff, json!({}));
    }
    check_cat_revisions(&mut plugin, &["1", "3", "2"]);

    plugin.notify(
        "winc/treeAction",
        json!({"page":"history","id":"log-entries","item":second["id"],"action":"log-base"}),
    );
    plugin.settled("history");
    plugin.notify(
        "winc/treeAction",
        json!({"page":"history","id":"log-entries","item":third["id"],"action":"log-compare"}),
    );
    let compared = plugin.settled("history");
    let click = file_click(&compared, "log-comparison");
    plugin.notify("winc/click", click.clone());
    let diff = instant_diff(&plugin);
    assert_eq!(diff["params"]["left"]["text"], "second\n");
    assert_eq!(diff["params"]["right"]["text"], "third\n");
    let params = diff["params"].clone();
    plugin.answer(&diff, json!({}));
    check_cat_revisions(&mut plugin, &["1", "3", "2"]);

    plugin.notify("winc/pageClosed", json!({"page":"history"}));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    plugin.settled("history");
    plugin.notify("winc/click", click);
    let diff = next_diff(&plugin);
    assert_eq!(diff["params"], params);
    plugin.answer(&diff, json!({}));
    check_cat_revisions(&mut plugin, &["3", "2", "1", "3", "2"]);
    plugin.finish();
}

#[test]
#[cfg(unix)]
fn history_slow_diff_waits_for_another_click_and_discards_old_selection() {
    use std::{
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };

    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("copy");
    create_copy(temp.path(), "repo", &copy);
    let file = copy.join("file.txt");
    fs::write(&file, "before\n").unwrap();
    svn(&copy, "svn", &["add", "file.txt"]);
    svn(&copy, "svn", &["commit", "-m", "base"]);
    fs::write(&file, "after\n").unwrap();
    svn(&copy, "svn", &["commit", "-m", "head"]);

    // Hold svn cat until the test has changed the selection or waited out the grant.
    let wrapper = temp.path().join("slow-svn");
    fs::write(
        &wrapper,
        "#!/bin/sh\nif [ \"$1\" = cat ]; then\n  : > \".started-cat-$3\"\n  while [ -f .hold-cat ]; do sleep 0.05; done\nfi\nexec svn \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let hold = copy.join(".hold-cat");
    let mut plugin = Plugin::start(&copy, &temp.path().join("state"));
    plugin.notify(
        "winc/settingsChanged",
        json!({"settings":{"svnPath":wrapper}}),
    );
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    let log = plugin.settled("history");
    let file = group(page_node(&log, "log-changes"), "file.txt");
    let click = json!({"page":"history","id":"log-changes","item":file["id"]});
    let entries = page_node(&log, "log-entries");
    let started = [copy.join(".started-cat-1"), copy.join(".started-cat-2")];
    let start_reading = |plugin: &mut Plugin| {
        for file in &started {
            if file.exists() {
                fs::remove_file(file).unwrap();
            }
        }
        fs::write(&hold, "").unwrap();
        plugin.notify("winc/click", click.clone());
        plugin.status("Reading revisions (copy)…");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.iter().all(|file| file.is_file()) {
            assert!(
                Instant::now() < deadline,
                "both svn cat commands must start before either completes"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    start_reading(&mut plugin);
    for title in ["r1 · base", "r2 · head"] {
        let selected = &group(entries, title)["id"];
        plugin.notify(
            "winc/change",
            json!({"page":"history","id":"log-entries","property":"selected","value":selected}),
        );
        plugin.until(|frame| {
            find_node(&frame["params"]["nodes"], "log-entries")
                .is_some_and(|node| node["selected"] == *selected)
        });
    }
    fs::remove_file(&hold).unwrap();
    plugin.until(|frame| {
        assert_ne!(frame["method"], "winc/showDiff", "stale diff: {frame}");
        assert_ne!(frame["method"], "winc/notify", "{frame}");
        frame["method"] == "winc/render"
            && frame["params"]["page"] == "history"
            && find_node(&frame["params"]["nodes"], "cancel-job").is_none()
    });

    start_reading(&mut plugin);
    std::thread::sleep(Duration::from_millis(4_100));
    fs::remove_file(&hold).unwrap();
    let ready = plugin.until(|frame| {
        assert_ne!(
            frame["method"], "winc/showDiff",
            "sent after the open window: {frame}"
        );
        frame["method"] == "winc/notify"
    });
    assert_eq!(
        ready["params"],
        json!({"message":"Contents ready. Click the file again to open the diff.","level":"info"})
    );
    plugin.notify("winc/click", click);
    let diff = plugin.until(|frame| {
        assert_ne!(frame["method"], "winc/notify", "{frame}");
        assert!(
            !frame["params"]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("Reading revisions")),
            "restarted svn cat: {frame}"
        );
        frame["method"] == "winc/showDiff"
    });
    assert_eq!(diff["params"]["left"]["text"], "before\n");
    assert_eq!(diff["params"]["right"]["text"], "after\n");
    plugin.answer(&diff, json!({}));
    plugin.finish();
}

#[test]
fn history_review_paths_keep_repository_prefixes_when_needed() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let seed = temp.path().join("seed");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    create_copy(temp.path(), "repo", &seed);
    let url = repo_url(&temp.path().join("repo"));
    let worktrees = [
        ("admin_code", "src/admin.txt"),
        ("api", "routes.txt"),
        ("check_code", "src/check.txt"),
        ("service_code", "src/service.txt"),
    ];
    for (dir, file) in worktrees
        .into_iter()
        .chain([("admin_code_extra", "outside.txt")])
    {
        let path = seed.join(dir).join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "initial\n").unwrap();
        svn(&seed, "svn", &["add", dir]);
    }
    svn(&seed, "svn", &["commit", "-m", "initial files"]);
    for (dir, file) in worktrees {
        svn(
            &workspace,
            "svn",
            &["checkout", &format!("{url}/{dir}"), dir],
        );
        let copy = workspace.join(dir);
        fs::write(copy.join(file), "first edit\n").unwrap();
        svn(&copy, "svn", &["commit", "-m", dir]);
    }
    let admin = workspace.join("admin_code");
    fs::write(admin.join("src/admin.txt"), "second edit\n").unwrap();
    svn(&admin, "svn", &["commit", "-m", "admin second"]);
    svn(&seed, "svn", &["update"]);
    fs::write(seed.join("admin_code/src/admin.txt"), "third edit\n").unwrap();
    fs::write(seed.join("admin_code_extra/outside.txt"), "outside edit\n").unwrap();
    svn(&seed, "svn", &["commit", "-m", "admin and outside"]);

    let mut plugin = Plugin::start(&workspace, &temp.path().join("state"));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    let log = plugin.settled("history");
    let entries = page_node(&log, "log-entries");
    let mut assert_paths = |revisions: &[&str], paths: &[(&str, &str)]| {
        let ids: Vec<_> = revisions
            .iter()
            .map(|title| &group(entries, title)["id"])
            .collect();
        plugin.notify(
            "winc/change",
            json!({"page":"history","id":"log-entries","property":"selectedItems","value":ids}),
        );
        let flat = plugin.settled("history");
        let flat = page_node(&flat, "log-review-files");
        plugin.click("history", "log-path-layout");
        let tree = plugin.settled("history");
        let tree = page_node(&tree, "log-review-files");
        assert_eq!(flat["items"].as_array().unwrap().len(), paths.len());
        assert_eq!(tree["items"].as_array().unwrap().len(), paths.len());
        for &(path, tooltip) in paths {
            let (dir, name) = path.rsplit_once('/').unwrap();
            let flat_file = group(flat, name);
            assert_eq!(flat_file["detail"], dir);
            assert_eq!(flat_file["tooltip"], tooltip);
            let tree_dir = group(tree, dir);
            assert_eq!(tree_dir["tooltip"], tooltip.rsplit_once('/').unwrap().0);
            let tree_file = group(tree_dir, name);
            assert_eq!(tree_file["tooltip"], tooltip);
            assert_eq!(tree_file["id"], flat_file["id"]);
        }
        plugin.click("history", "log-path-layout");
        plugin.settled("history");
    };
    assert_paths(
        &[
            "r2 · admin_code",
            "r3 · api",
            "r4 · check_code",
            "r5 · service_code",
        ],
        &[
            ("admin_code/src/admin.txt", "/admin_code/src/admin.txt"),
            ("api/routes.txt", "/api/routes.txt"),
            ("check_code/src/check.txt", "/check_code/src/check.txt"),
            (
                "service_code/src/service.txt",
                "/service_code/src/service.txt",
            ),
        ],
    );
    assert_paths(
        &["r2 · admin_code", "r6 · admin second"],
        &[("src/admin.txt", "/admin_code/src/admin.txt")],
    );
    assert_paths(
        &["r6 · admin second", "r7 · admin and outside"],
        &[
            ("admin_code/src/admin.txt", "/admin_code/src/admin.txt"),
            (
                "admin_code_extra/outside.txt",
                "/admin_code_extra/outside.txt",
            ),
        ],
    );
    plugin.finish();
}

#[test]
fn history_multi_selection_reviews_real_revision_ranges_per_repository() {
    if !available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("work");
    let alpha = workspace.join("alpha");
    let beta = workspace.join("beta");
    create_copy(temp.path(), "repo-alpha", &alpha);
    create_copy(temp.path(), "repo-beta", &beta);
    let folder = "src/api";
    let edited = "src/api/edit.txt";
    fs::create_dir_all(alpha.join(folder)).unwrap();
    fs::write(alpha.join(edited), "initial\n").unwrap();
    fs::write(alpha.join("delete.txt"), "will be deleted\n").unwrap();
    svn(&alpha, "svn", &["add", "src", "delete.txt"]);
    svn(&alpha, "svn", &["commit", "-m", "alpha base"]);
    fs::write(alpha.join(edited), "second revision\n").unwrap();
    fs::write(alpha.join("added.txt"), "new file\n").unwrap();
    svn(&alpha, "svn", &["add", "added.txt"]);
    svn(&alpha, "svn", &["commit", "-m", "alpha second"]);
    fs::write(alpha.join("unselected.txt"), "intervening\n").unwrap();
    svn(&alpha, "svn", &["add", "unselected.txt"]);
    svn(&alpha, "svn", &["commit", "-m", "alpha third"]);
    fs::write(alpha.join(edited), "fourth revision\n").unwrap();
    svn(&alpha, "svn", &["delete", "delete.txt"]);
    svn(&alpha, "svn", &["commit", "-m", "alpha fourth"]);
    fs::write(beta.join("added.txt"), "same name, other repository\n").unwrap();
    svn(&beta, "svn", &["add", "added.txt"]);
    svn(&beta, "svn", &["commit", "-m", "beta first"]);
    let mut plugin = Plugin::start(&workspace, &temp.path().join("state"));
    plugin.notify(
        "winc/pageOpened",
        json!({"page":"history","width":800,"height":500}),
    );
    let log = plugin.settled("history");
    let list = page_node(&log, "log-entries");
    assert_eq!(list["multiSelect"], true);
    assert!(list.get("searchable").is_none());
    assert_eq!(list["selectedItems"].as_array().unwrap().len(), 1);
    let id = |title: &str| group(list, title)["id"].clone();
    let r2 = id("r2 · alpha second");
    let r3 = id("r3 · alpha third");
    let r4 = id("r4 · alpha fourth");
    let beta_first = id("r1 · beta first");
    let select = |plugin: &mut Plugin, ids: Value| {
        plugin.notify(
            "winc/change",
            json!({"page":"history","id":"log-entries","property":"selectedItems","value":ids}),
        );
        plugin.until(|frame| {
            find_node(&frame["params"]["nodes"], "log-entries").is_some_and(|tree| {
                let items = tree["selectedItems"].as_array().unwrap();
                items.len() == ids.as_array().unwrap().len()
                    && items
                        .iter()
                        .all(|item| ids.as_array().unwrap().contains(item))
            })
        })
    };
    let assert_review = |frame: &Value, title| {
        let detail = page_node(frame, "log-detail")["children"]
            .as_array()
            .unwrap();
        assert_eq!(detail.len(), 4);
        assert_eq!(detail[0], json!({"type":"heading","text":title}));
        assert_eq!(detail[1], json!({"type":"separator"}));
        assert_eq!(detail[2]["id"], "log-files-header");
        assert_eq!(detail[3]["id"], "log-review-files");
        assert!(find_node(&frame["params"]["nodes"], "log-review-revisions").is_none());
    };
    let contiguous = select(&mut plugin, json!([r2, r3, r4]));
    assert_review(&contiguous, "3 revisions selected");
    let review = select(&mut plugin, json!([r2, r4]));
    assert_review(&review, "2 revisions selected");
    assert_eq!(
        page_node(&review, "log-files-header")["children"][0]["text"],
        "Changed files (3)"
    );
    let files = page_node(&review, "log-review-files");
    assert_eq!(files["searchable"], true);
    assert!(
        files["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["text"] != "unselected.txt")
    );
    assert_eq!(page_node(&review, "log-path-layout")["icon"], "winc:folder");
    let flat_edit = group(files, "edit.txt");
    assert_eq!(flat_edit["detail"], folder);
    plugin.click("history", "log-path-layout");
    let tree = plugin.settled("history");
    let files = page_node(&tree, "log-review-files");
    let edit = group(group(files, folder), "edit.txt");
    assert_eq!(edit["id"], flat_edit["id"]);
    let click = |plugin: &mut Plugin, row: &Value| {
        plugin.notify(
            "winc/click",
            json!({"page":"history","id":"log-review-files","item":row["id"]}),
        );
        plugin.next("winc/showDiff")
    };
    for (row, left, right) in [
        (edit, "initial\n", "fourth revision\n"),
        (group(files, "added.txt"), "", "new file\n"),
        (group(files, "delete.txt"), "will be deleted\n", ""),
    ] {
        let diff = click(&mut plugin, row);
        let name = row["text"].as_str().unwrap();
        assert_eq!(diff["params"]["title"], format!("{name} · r1 ↔ r4"));
        assert_eq!(
            diff["params"]["left"],
            json!({"title":format!("r1 · {name}"),"text":left})
        );
        assert_eq!(
            diff["params"]["right"],
            json!({"title":format!("r4 · {name}"),"text":right})
        );
        plugin.answer(&diff, json!({}));
    }

    select(&mut plugin, json!([r4]));
    let review = select(&mut plugin, json!([r2, r4]));
    let added = group(page_node(&review, "log-review-files"), "added.txt");
    let diff = click(&mut plugin, added);
    assert_eq!(diff["params"]["left"]["text"], "");
    assert_eq!(diff["params"]["right"]["text"], "new file\n");
    plugin.answer(&diff, json!({}));
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output");
    let attempts: Vec<_> = revision_cat_lines(&output)
        .into_iter()
        .filter(|line| line.contains("/added.txt@"))
        .map(|line| line.split_ascii_whitespace().nth(4).unwrap())
        .collect();
    assert_eq!(attempts, ["1", "4", "1"], "{output}");
    plugin.notify("winc/pageClosed", json!({"page":"output"}));

    fs::write(alpha.join(edited), "local draft\n").unwrap();
    let menu = |plugin: &mut Plugin, row: &Value, action: &str| {
        plugin.notify(
            "winc/treeAction",
            json!({"page":"history","id":"log-review-files","item":row["id"],"action":action}),
        );
    };
    menu(&mut plugin, edit, "log-local");
    let diff = plugin.next("winc/showDiff");
    assert_no_revision_diff_id(&diff);
    assert_eq!(diff["params"]["title"], "edit.txt · r4 ↔ Working copy");
    assert_eq!(diff["params"]["left"]["text"], "fourth revision\n");
    plugin.answer(&diff, json!({}));
    menu(&mut plugin, edit, "log-open-local");
    let open = plugin.next("winc/openFile");
    assert_eq!(
        canonical_fixture_path(open["params"]["path"].as_str().unwrap()),
        canonical_fixture_path(alpha.join(edited))
    );
    menu(&mut plugin, edit, "log-restore");
    confirm(&mut plugin);
    plugin.next("winc/setFileMarks");
    assert_eq!(
        fs::read_to_string(alpha.join(edited)).unwrap(),
        "fourth revision\n"
    );
    plugin.notify("winc/pageOpened", json!({"page":"output"}));
    let output = plugin.render("output");
    let edit_reads = revision_cat_lines(&output)
        .into_iter()
        .filter(|line| line.contains("/edit.txt@"))
        .count();
    assert_eq!(edit_reads, 2, "{output}");
    plugin.notify("winc/pageClosed", json!({"page":"output"}));

    let across = select(&mut plugin, json!([r2, r4, beta_first]));
    assert_review(&across, "3 revisions selected");
    let repos = page_node(&across, "log-review-files");
    let other = group(group(repos, "beta"), "added.txt");
    assert_ne!(other["id"], group(group(repos, "alpha"), "added.txt")["id"]);
    let diff = click(&mut plugin, other);
    assert_eq!(diff["params"]["title"], "added.txt · r0 ↔ r1");
    assert_eq!(
        diff["params"]["right"]["text"],
        "same name, other repository\n"
    );
    plugin.answer(&diff, json!({}));
    let single = select(&mut plugin, json!([r4]));
    assert_eq!(page_node(&single, "log-entries")["selected"], r4);
    assert!(find_node(&single["params"]["nodes"], "log-changes").is_some());
    plugin.finish();
}
