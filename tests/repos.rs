//! End-to-end tests of `schemacard repo`. No test needs a real token or
//! network access: repositories are local bare repositories.

mod common;

use common::Workspace;

const TOKEN: &str = "ghp_fake_token_for_tests_0123456789";

#[test]
fn a_token_is_sealed_and_never_printed() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    let token = format!("{TOKEN}\n");
    let out = ws.ok(
        &[
            "repo",
            "add",
            "shop-api",
            "--github",
            "acme/shop-api",
            "--branch",
            "main",
            "--token-file",
            "-",
        ],
        Some(&token),
    );
    assert!(
        out.contains("https://github.com/acme/shop-api.git"),
        "{out}"
    );
    let list = ws.ok(&["repo", "list"], None);
    assert!(
        list.contains("shop-api") && list.contains("token=yes"),
        "{list}"
    );
    assert!(list.contains("needs_study=true"), "{list}");
    for text in [&out, &list] {
        assert!(!text.contains(TOKEN));
    }
    let store = std::fs::read(ws.path("data/schemacard.db")).unwrap();
    assert!(
        !store.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()),
        "the token is stored in plain text"
    );

    // Same URL and branch twice is refused; another branch is fine.
    let again = ws.run(
        &[
            "repo",
            "add",
            "other",
            "--github",
            "acme/shop-api",
            "--branch",
            "main",
        ],
        None,
    );
    assert!(!again.status.success());
    ws.ok(
        &[
            "repo",
            "add",
            "shop-api-dev",
            "--github",
            "acme/shop-api",
            "--branch",
            "dev",
        ],
        None,
    );

    ws.ok(&["repo", "remove", "shop-api"], None);
    assert!(
        !ws.run(&["repo", "remove", "shop-api"], None)
            .status
            .success()
    );
}

#[test]
fn urls_with_credentials_and_bad_branches_are_refused_before_the_token_is_read() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    for args in [
        &[
            "repo",
            "add",
            "r",
            "--url",
            "https://u:p@git.example.com/a.git",
            "--branch",
            "main",
        ][..],
        &[
            "repo",
            "add",
            "r",
            "--url",
            "http://git.example.com/a.git",
            "--branch",
            "main",
        ][..],
        &[
            "repo",
            "add",
            "r",
            "--url",
            "https://git.example.com/a.git?x",
            "--branch",
            "main",
        ][..],
        &["repo", "add", "r", "--github", "acme", "--branch", "main"][..],
        &[
            "repo",
            "add",
            "r",
            "--github",
            "acme/x",
            "--branch",
            "--upload-pack=x",
        ][..],
        &[
            "repo", "add", "bad name", "--github", "acme/x", "--branch", "main",
        ][..],
    ] {
        let mut args = args.to_vec();
        args.extend(["--token-file", "-"]);
        let out = ws.run(&args, Some(&format!("{TOKEN}\n")));
        assert!(!out.status.success(), "{args:?}");
        let err = common::stderr(&out);
        assert!(!err.contains(TOKEN) && !err.contains("u:p@"), "{err}");
    }
    assert!(ws.ok(&["repo", "list"], None).contains("no repositories"));
}

#[test]
fn a_generic_host_needs_a_user_name_for_its_token() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    let url = "https://git.example.com/acme/shop.git";
    let out = ws.run(
        &[
            "repo",
            "add",
            "r",
            "--url",
            url,
            "--branch",
            "main",
            "--token-file",
            "-",
        ],
        Some("t\n"),
    );
    assert!(
        common::stderr(&out).contains("--username"),
        "{}",
        common::stderr(&out)
    );
    ws.ok(
        &[
            "repo",
            "add",
            "r",
            "--url",
            url,
            "--branch",
            "main",
            "--username",
            "ci",
            "--token-file",
            "-",
        ],
        Some("t\n"),
    );
    // A public repository needs no token at all.
    ws.ok(
        &["repo", "add", "pub", "--url", url, "--branch", "dev"],
        None,
    );
    // --username goes only with --url.
    assert!(
        !ws.run(
            &[
                "repo",
                "add",
                "x",
                "--github",
                "a/b",
                "--branch",
                "m",
                "--username",
                "u"
            ],
            None
        )
        .status
        .success()
    );
}

#[test]
fn a_token_must_use_the_key_of_the_secrets_already_stored() {
    let ws = Workspace::new();
    ws.ok(&["init"], None);
    ws.add_shop();
    let other_key = ws.path("other/key");
    let out = ws.run_with_key(
        &[
            "repo",
            "add",
            "r",
            "--github",
            "acme/x",
            "--branch",
            "main",
            "--token-file",
            "-",
        ],
        Some("t\n"),
        &other_key,
    );
    assert!(!out.status.success());
    assert!(
        !other_key.exists(),
        "a new key was created beside the old one"
    );
}

#[test]
fn a_duplicate_remote_is_refused_before_the_token_is_read() {
    let ws = Workspace::new();
    ws.ok(
        &[
            "repo",
            "add",
            "pub",
            "--github",
            "acme/shop",
            "--branch",
            "main",
        ],
        None,
    );
    // No secret is stored yet, so reading a token would create the key.
    let out = ws.run(
        &[
            "repo",
            "add",
            "dup",
            "--url",
            "https://GitHub.com/Acme/Shop/",
            "--branch",
            "main",
            "--username",
            "u",
            "--token-file",
            "-",
        ],
        Some("t\n"),
    );
    assert!(!out.status.success());
    assert!(
        common::stderr(&out).contains("already follows"),
        "{}",
        common::stderr(&out)
    );
    assert!(
        !ws.path("cfg/key").exists(),
        "the token was read and a key created"
    );
}

#[test]
fn a_source_must_use_the_key_of_a_stored_token() {
    let ws = Workspace::new();
    ws.ok(
        &[
            "repo",
            "add",
            "r",
            "--github",
            "acme/x",
            "--branch",
            "main",
            "--token-file",
            "-",
        ],
        Some("t\n"),
    );
    let line = format!("{}\n", ws.shop());
    let out = ws.run_with_key(
        &["source", "add", "shop", "--driver", "sqlite", "--dsn", "-"],
        Some(&line),
        &ws.path("other/key"),
    );
    assert!(!out.status.success());
    assert!(
        common::stderr(&out).contains("--key-file"),
        "{}",
        common::stderr(&out)
    );
}

#[test]
fn a_token_given_as_the_file_name_is_not_echoed() {
    let ws = Workspace::new();
    let out = ws.run(
        &[
            "repo",
            "add",
            "r",
            "--github",
            "acme/x",
            "--branch",
            "main",
            "--token-file",
            TOKEN,
        ],
        None,
    );
    assert!(!out.status.success());
    assert!(
        !common::stderr(&out).contains(TOKEN),
        "{}",
        common::stderr(&out)
    );
}

/// `repo test` and `repo check` report a failure and fail, and the check
/// still records that it ran. The address refuses at once, with no network.
#[test]
fn test_and_check_fail_cleanly_on_an_unreachable_host() {
    let ws = Workspace::new();
    ws.ok(
        &[
            "repo",
            "add",
            "far",
            "--url",
            "https://127.0.0.1:1/acme/shop.git",
            "--branch",
            "main",
        ],
        None,
    );
    let test = ws.run(&["repo", "test", "far"], None);
    assert!(!test.status.success());
    assert!(String::from_utf8_lossy(&test.stdout).contains("unreachable"));
    let check = ws.run(&["repo", "check"], None);
    assert!(!check.status.success());
    assert!(String::from_utf8_lossy(&check.stdout).contains("check failed: unreachable"));
    assert!(common::stderr(&check).contains("1 repository check(s) failed"));
    let list = ws.ok(&["repo", "list"], None);
    assert!(
        list.contains("needs_study=true") && list.contains("head=-"),
        "{list}"
    );
}

/// `repo clone` makes a clone under --repos-dir and `repo remove` deletes it.
#[test]
fn clone_and_remove_keep_the_clone_folder_in_step() {
    let ws = Workspace::new();
    // A successful clone is covered by the library tests, which may use
    // local transports; the CLI allows https only.
    let repos_dir = ws.path("clones");
    // A clone folder left from an earlier clone, named as schemacard names
    // them, in a folder schemacard marked as its own; removal deletes it.
    std::fs::create_dir_all(repos_dir.join("1").join("1700000000000-1")).unwrap();
    std::fs::write(repos_dir.join(".schemacard-clones"), "").unwrap();
    let url = "https://127.0.0.1:1/acme/shop.git";
    ws.ok(
        &["repo", "add", "shop", "--url", url, "--branch", "main"],
        None,
    );
    // https to a closed port: the clone fails and adds nothing.
    let out = ws.run(
        &[
            "--repos-dir",
            repos_dir.to_str().unwrap(),
            "repo",
            "clone",
            "shop",
        ],
        None,
    );
    assert!(!out.status.success());
    assert!(common::stderr(&out).contains("cloning repository shop"));
    let left = std::fs::read_dir(repos_dir.join("1"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(left, 1, "only the stale folder");
    ws.ok(
        &[
            "--repos-dir",
            repos_dir.to_str().unwrap(),
            "repo",
            "remove",
            "shop",
        ],
        None,
    );
    assert!(!repos_dir.join("1").exists());
}

/// A --repos-dir that schemacard did not mark loses nothing, even a
/// folder named as a clone folder, and no clone is made into it.
#[test]
fn a_folder_of_the_users_own_is_left_alone() {
    let ws = Workspace::new();
    let repos_dir = ws.path("mine");
    let theirs = repos_dir.join("1").join("1700000000000-1");
    std::fs::create_dir_all(&theirs).unwrap();
    let url = "https://127.0.0.1:1/acme/shop.git";
    ws.ok(
        &["repo", "add", "shop", "--url", url, "--branch", "main"],
        None,
    );
    let dir = repos_dir.to_str().unwrap();
    let out = ws.run(&["--repos-dir", dir, "repo", "clone", "shop"], None);
    assert!(!out.status.success());
    assert!(
        common::stderr(&out).contains("did not make"),
        "{}",
        common::stderr(&out)
    );
    ws.ok(&["--repos-dir", dir, "repo", "remove", "shop"], None);
    assert!(theirs.exists());
    assert!(!repos_dir.join(".schemacard-clones").exists());
}

/// Ctrl-C and SIGTERM on a repository command stop git too: git runs in a
/// process group of its own, so the command must kill it on the way out.
/// The command then exits as killed by the signal (128 + its number).
#[cfg(unix)]
#[test]
fn an_interrupted_repo_command_leaves_no_git_behind() {
    for (signal, code, text) in [("-INT", 130, "interrupted"), ("-TERM", 143, "terminated")] {
        interrupt_repo_test(signal, code, text);
    }
}

/// A signal to the stdio server stops the git command a tool call started,
/// although the call runs on a task of its own.
#[cfg(unix)]
#[test]
fn a_stopped_server_leaves_no_git_behind() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for socket in listener.incoming() {
            held.push(socket);
        }
    });
    let ws = Workspace::new();
    let url = format!("https://127.0.0.1:{port}/acme/served.git");
    ws.ok(
        &["repo", "add", "served", "--url", &url, "--branch", "main"],
        None,
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_schemacard"))
        .args(["serve", "--stdio"])
        .env("SCHEMACARD_DB", ws.path("data/schemacard.db"))
        .env("SCHEMACARD_KEY_FILE", ws.path("cfg/key"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"clone_repo","arguments":{"repo":"served"}}}"#,
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    stdin.flush().unwrap();
    let running = |url: &str| {
        let ps = Command::new("ps").args(["-eo", "args"]).output().unwrap();
        String::from_utf8_lossy(&ps.stdout)
            .lines()
            .any(|l| l.contains(url) && !l.contains("schemacard"))
    };
    let started = std::time::Instant::now();
    while !running(&url) {
        assert!(started.elapsed().as_secs() < 10, "git never started");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let pid = child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    // stdin stays open: the exit must not wait for it.
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    assert_eq!(out.status.code(), Some(143));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!running(&url), "git was left running");
}

/// The HTTP server exits as killed by the signal, for SIGINT too: no
/// second listener turns Ctrl-C into a clean exit that skips the kill.
#[cfg(unix)]
#[test]
fn the_http_server_exits_on_signals() {
    use std::process::{Command, Stdio};
    for (signal, code) in [("-INT", 130), ("-TERM", 143)] {
        let ws = Workspace::new();
        ws.ok(&["init"], None);
        let mut child = Command::new(env!("CARGO_BIN_EXE_schemacard"))
            .args(["serve", "--http", "127.0.0.1:0"])
            .env("SCHEMACARD_DB", ws.path("data/schemacard.db"))
            .env("SCHEMACARD_KEY_FILE", ws.path("cfg/key"))
            .env("SCHEMACARD_HTTP_TOKEN", "acme-test-token")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Wait until it listens: it logs the address once bound.
        let stderr = child.stderr.take().unwrap();
        let mut lines = std::io::BufRead::lines(std::io::BufReader::new(stderr));
        assert!(
            lines.any(|l| l.unwrap().contains("serving MCP over HTTP")),
            "the server never started"
        );
        let pid = child.id().to_string();
        assert!(
            Command::new("kill")
                .args([signal, &pid])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(child.wait().unwrap().code(), Some(code), "{signal}");
    }
}

#[cfg(unix)]
fn interrupt_repo_test(signal: &str, code: i32, text: &str) {
    use std::process::{Command, Stdio};
    // Accepts and never answers, so git waits in the TLS handshake.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for socket in listener.incoming() {
            held.push(socket);
        }
    });
    let ws = Workspace::new();
    let url = format!("https://127.0.0.1:{port}/acme/held.git");
    ws.ok(
        &["repo", "add", "held", "--url", &url, "--branch", "main"],
        None,
    );
    let child = Command::new(env!("CARGO_BIN_EXE_schemacard"))
        .args(["repo", "test", "held"])
        .env("SCHEMACARD_DB", ws.path("data/schemacard.db"))
        .env("SCHEMACARD_KEY_FILE", ws.path("cfg/key"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let running = |url: &str| {
        let ps = Command::new("ps").args(["-eo", "args"]).output().unwrap();
        String::from_utf8_lossy(&ps.stdout)
            .lines()
            .any(|l| l.contains(url) && !l.contains("schemacard"))
    };
    let started = std::time::Instant::now();
    while !running(&url) {
        assert!(started.elapsed().as_secs() < 10, "git never started");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let pid = child.id().to_string();
    assert!(
        Command::new("kill")
            .args([signal, &pid])
            .status()
            .unwrap()
            .success()
    );
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(code), "{signal}");
    assert!(String::from_utf8_lossy(&out.stderr).contains(text));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!running(&url), "git was left running");
}
