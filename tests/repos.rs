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
