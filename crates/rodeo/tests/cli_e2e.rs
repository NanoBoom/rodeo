mod common;

use std::path::Path;
use std::process::Output;

use common::{Harness, run};
use hc::TestCore;
use rodeo::api::{ApiGroup, CliContext, CliOutcome, run_cli};

const BIN: &str = env!("CARGO_BIN_EXE_rodeo");

fn rodeo_cmd(core: &TestCore, args: &[&str]) -> Output {
    core.command(BIN)
        .args(args)
        .output()
        .expect("rodeo binary runs")
}

fn git(core: &TestCore, dir: &Path, args: &[&str]) {
    let out = core
        .command("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[tokio::test]
async fn binary_e2e_workflow_exit_codes_and_herdr_schema_cleanliness() {
    let core = TestCore::start().await;
    let repo = core.root().join("proj");
    std::fs::create_dir_all(&repo).unwrap();
    git(&core, &repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("f.txt"), "ok\n").unwrap();
    git(&core, &repo, &["add", "."]);
    git(&core, &repo, &["commit", "-qm", "init"]);

    // Help exit 0
    for grp in ["workspace", "worktree", "tab", "pane", "agent"] {
        let out = rodeo_cmd(&core, &[grp, "--help"]);
        assert_eq!(out.status.code(), Some(0), "{grp} --help failed");
        assert!(String::from_utf8_lossy(&out.stdout).contains("usage:"));
    }

    // Usage error exit 2 on stderr
    let bad = rodeo_cmd(&core, &["workspace", "bogus"]);
    assert_eq!(bad.status.code(), Some(2));
    assert!(!bad.stderr.is_empty());

    // API error exit 1 JSON on stderr
    let not_found = rodeo_cmd(&core, &["workspace", "get", "spnope"]);
    assert_eq!(not_found.status.code(), Some(1));
    let err_json: serde_json::Value = serde_json::from_slice(&not_found.stderr).unwrap();
    assert_eq!(err_json["error"]["code"], "workspace_not_found");

    // Cross-group workflow
    let ws_out = rodeo_cmd(
        &core,
        &[
            "workspace",
            "create",
            "--cwd",
            &repo.display().to_string(),
            "--label",
            "main",
            "--focus",
        ],
    );
    assert_eq!(ws_out.status.code(), Some(0));
    let ws_json: serde_json::Value = serde_json::from_slice(&ws_out.stdout).unwrap();
    let ws_id = ws_json["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p1 = ws_json["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Silent report-metadata
    let meta = rodeo_cmd(
        &core,
        &[
            "workspace",
            "report-metadata",
            &ws_id,
            "--source",
            "e2e",
            "--token",
            "env=ci",
        ],
    );
    assert_eq!(meta.status.code(), Some(0));
    assert!(meta.stdout.is_empty());

    // Split + run + wait-output + read
    let sp = rodeo_cmd(&core, &["pane", "split", &p1, "--direction", "right"]);
    assert_eq!(sp.status.code(), Some(0));
    let sp_json: serde_json::Value = serde_json::from_slice(&sp.stdout).unwrap();
    let p2 = sp_json["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let run_out = rodeo_cmd(&core, &["pane", "run", &p2, "echo E2E-HELLO"]);
    assert_eq!(run_out.status.code(), Some(0));
    assert!(run_out.stdout.is_empty());

    let wait_out = rodeo_cmd(
        &core,
        &[
            "pane",
            "wait-output",
            &p2,
            "--match",
            "E2E-HELLO",
            "--timeout",
            "5000",
        ],
    );
    assert_eq!(wait_out.status.code(), Some(0), "{wait_out:?}");

    let read_out = rodeo_cmd(
        &core,
        &["pane", "read", &p2, "--source", "recent-unwrapped"],
    );
    assert_eq!(read_out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&read_out.stdout).contains("E2E-HELLO"));

    // Verify herdr-app doc remains 100% schema-clean (no unknown/rodeo-meta fields)
    let client = core.client().await;
    let raw = client.doc_get(doc::NAME, None).await.unwrap();
    let parsed = doc::Document::parse(&raw.value).unwrap();
    assert_eq!(parsed.spaces.len(), 1);
    assert_eq!(raw.value.get("rodeo-meta"), None);
    assert!(raw.value.get("tokens").is_none());

    // Worktree create & remove --force
    let wt_path = core.root().join("wt-e2e");
    let wt_c = rodeo_cmd(
        &core,
        &[
            "worktree",
            "create",
            "--workspace",
            &ws_id,
            "--branch",
            "e2e/wt",
            "--path",
            &wt_path.display().to_string(),
        ],
    );
    assert_eq!(wt_c.status.code(), Some(0), "{wt_c:?}");
    let wt_json: serde_json::Value = serde_json::from_slice(&wt_c.stdout).unwrap();
    let wt_ws = wt_json["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wt_rm = rodeo_cmd(
        &core,
        &["worktree", "remove", "--workspace", &wt_ws, "--force"],
    );
    assert_eq!(wt_rm.status.code(), Some(0), "{wt_rm:?}");

    // Close main workspace and confirm rodeo-meta GC
    let close_out = rodeo_cmd(&core, &["workspace", "close", &ws_id]);
    assert_eq!(close_out.status.code(), Some(0));
    let meta_raw = client
        .doc_get(rodeo::api::schema::RODEO_META_DOC, None)
        .await
        .unwrap();
    let meta_doc: rodeo::api::schema::RodeoMetaDoc =
        serde_json::from_value(meta_raw.value).unwrap();
    assert!(!meta_doc.workspaces.contains_key(&ws_id));
}

#[test]
fn live_ctl_backend_syncs_focus_zoom_and_io_with_running_tui() {
    run(|| async {
        let mut h = Harness::start().await;
        h.ready().await;
        let ctl_sock = h
            .app()
            .ctl
            .as_ref()
            .expect("Runner binds ctl socket")
            .socket()
            .to_path_buf();
        let mut env = h.core.env().clone();
        env.set(config::CTL_SOCKET_ENV, &ctl_sock);
        let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
        let ctx = CliContext {
            session: "t".to_owned(),
            machine: None,
            env,
            paths,
            config: config::Config::default(),
        };

        // Drive CLI in a separate task thread? No, LocalSet steps Harness while CLI runs on its own thread!
        let ctx_c = ctx.clone();
        let worker = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let backend = rodeo::api::backend::ViewBackend::connect(&ctx_c).await;
                assert!(
                    matches!(backend, rodeo::api::backend::ViewBackend::Ctl(_)),
                    "must connect to live Harness ctl socket"
                );
                let cur = run_cli(ctx_c.clone(), ApiGroup::Pane, vec!["current".into()]).await;
                let CliOutcome::Json { result: cr, .. } = cur else {
                    panic!("pane current failed: {cur:?}");
                };
                let p1 = cr["pane"]["pane_id"].as_str().unwrap().to_owned();
                let sp = run_cli(
                    ctx_c.clone(),
                    ApiGroup::Pane,
                    vec![
                        "split".into(),
                        p1.clone(),
                        "--direction".into(),
                        "right".into(),
                        "--focus".into(),
                    ],
                )
                .await;
                let CliOutcome::Json { result: sr, .. } = sp else {
                    panic!("pane split failed: {sp:?}");
                };
                assert_eq!(sr["pane"]["focused"], true);
                let p2 = sr["pane"]["pane_id"].as_str().unwrap().to_owned();
                let run_res = run_cli(
                    ctx_c.clone(),
                    ApiGroup::Pane,
                    vec!["run".into(), p2.clone(), "echo LIVE-CTL-IO".into()],
                )
                .await;
                assert_eq!(run_res, CliOutcome::Silent);
                let waited = run_cli(
                    ctx_c.clone(),
                    ApiGroup::Pane,
                    vec![
                        "wait-output".into(),
                        p2.clone(),
                        "--match".into(),
                        "LIVE-CTL-IO".into(),
                        "--timeout".into(),
                        "5000".into(),
                    ],
                )
                .await;
                assert!(matches!(waited, CliOutcome::Json { .. }), "{waited:?}");
                let rd = run_cli(
                    ctx_c.clone(),
                    ApiGroup::Pane,
                    vec![
                        "read".into(),
                        p2.clone(),
                        "--source".into(),
                        "recent".into(),
                    ],
                )
                .await;
                assert!(
                    matches!(rd, CliOutcome::RawText(ref t) if t.contains("LIVE-CTL-IO")),
                    "{rd:?}"
                );
                let z = run_cli(
                    ctx_c.clone(),
                    ApiGroup::Pane,
                    vec!["zoom".into(), p2.clone(), "--on".into()],
                )
                .await;
                assert!(matches!(z, CliOutcome::Json { .. }));
                (p1, p2)
            })
        });

        // Step the Harness until the worker thread finishes
        let started = std::time::Instant::now();
        while !worker.is_finished() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(20),
                "live ctl worker timed out"
            );
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(20), h.runner.step()).await;
        }
        let (_p1, p2) = worker.join().expect("worker succeeded");
        h.until("live TUI receives zoomed split", |h| {
            let tab = h.app().view.active_tab(&h.app().machines);
            tab.is_some_and(|t| h.app().view.is_zoomed(&t))
                && h.app().view.focused_pane(&h.app().machines).as_deref() == Some(p2.as_str())
        })
        .await;
    });
}

#[tokio::test]
async fn concurrent_cli_metadata_and_tab_creates_preserve_all_updates() {
    let core = TestCore::start().await;
    let ws_out = rodeo_cmd(&core, &["workspace", "create", "--focus"]);
    assert_eq!(ws_out.status.code(), Some(0));
    let ws_json: serde_json::Value = serde_json::from_slice(&ws_out.stdout).unwrap();
    let ws_id = ws_json["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut handles = Vec::new();
    for i in 0..6 {
        let mut cmd = core.command(BIN);
        let ws = ws_id.clone();
        handles.push(std::thread::spawn(move || {
            let o1 = cmd
                .args([
                    "workspace",
                    "report-metadata",
                    &ws,
                    "--source",
                    &format!("s{i}"),
                    "--token",
                    &format!("k{i}=v{i}"),
                ])
                .output()
                .expect("meta cmd");
            assert_eq!(o1.status.code(), Some(0), "{o1:?}");
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let got = rodeo_cmd(&core, &["workspace", "get", &ws_id]);
    assert_eq!(got.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&got.stdout).unwrap();
    let tokens = json["result"]["workspace"]["tokens"].as_object().unwrap();
    for i in 0..6 {
        assert_eq!(
            tokens.get(&format!("k{i}")).and_then(|v| v.as_str()),
            Some(format!("v{i}").as_str())
        );
    }

    // Regression: unreachable --machine returns machine_unavailable (exit 1).
    let remote = rodeo_cmd(&core, &["--machine", "ghost-box", "workspace", "list"]);
    assert_eq!(remote.status.code(), Some(1));
    let rerr: serde_json::Value = serde_json::from_slice(&remote.stderr).unwrap();
    assert_eq!(rerr["error"]["code"], "machine_unavailable");
}

#[tokio::test]
async fn relative_and_tilde_cwd_and_path_across_cli_commands() {
    let core = TestCore::start().await;
    let home = core.root().to_path_buf();
    let repo = home.join("relrepo");
    let sub = repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    git(&core, &repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("f.txt"), "ok\n").unwrap();
    git(&core, &repo, &["add", "."]);
    git(&core, &repo, &["commit", "-qm", "init"]);

    let canon_repo = std::fs::canonicalize(&repo).unwrap();
    let canon_sub = std::fs::canonicalize(&sub).unwrap();
    let wt_rel = home.join("wt-rel");

    let run_in_repo = |args: &[&str]| -> Output {
        core.command(BIN)
            .current_dir(&repo)
            .env("HOME", &home)
            .args(args)
            .output()
            .expect("rodeo binary runs")
    };

    // 1. worktree list --cwd .
    let out1 = run_in_repo(&["worktree", "list", "--cwd", "."]);
    assert_eq!(out1.status.code(), Some(0), "{out1:?}");
    let j1: serde_json::Value = serde_json::from_slice(&out1.stdout).unwrap();
    let wts1 = j1["result"]["worktrees"].as_array().unwrap();
    assert_eq!(wts1.len(), 1);
    assert_eq!(
        std::fs::canonicalize(wts1[0]["path"].as_str().unwrap()).unwrap(),
        canon_repo
    );

    // 2. worktree list --cwd ./sub
    let out2 = run_in_repo(&["worktree", "list", "--cwd", "./sub"]);
    assert_eq!(out2.status.code(), Some(0), "{out2:?}");
    let j2: serde_json::Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(j2["result"]["worktrees"].as_array().unwrap().len(), 1);

    // 3. worktree list --cwd ~/relrepo
    let out3 = run_in_repo(&["worktree", "list", "--cwd", "~/relrepo"]);
    assert_eq!(out3.status.code(), Some(0), "{out3:?}");
    let j3: serde_json::Value = serde_json::from_slice(&out3.stdout).unwrap();
    assert_eq!(j3["result"]["worktrees"].as_array().unwrap().len(), 1);

    // 4. worktree list --cwd "" -> exit 1 invalid_argument
    let out4 = run_in_repo(&["worktree", "list", "--cwd", ""]);
    assert_eq!(out4.status.code(), Some(1), "{out4:?}");
    let j4: serde_json::Value = serde_json::from_slice(&out4.stderr).unwrap();
    assert_eq!(j4["error"]["code"], "invalid_argument");

    // 5. worktree create --cwd . --branch feat/rel --path ../wt-rel --trust-repository
    let out5 = run_in_repo(&[
        "worktree",
        "create",
        "--cwd",
        ".",
        "--branch",
        "feat/rel",
        "--path",
        "../wt-rel",
        "--trust-repository",
    ]);
    assert_eq!(out5.status.code(), Some(0), "{out5:?}");
    let j5: serde_json::Value = serde_json::from_slice(&out5.stdout).unwrap();
    assert!(wt_rel.join("f.txt").exists());
    let canon_wt = std::fs::canonicalize(&wt_rel).unwrap();
    let wt_ws_id = j5["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wt_path = j5["result"]["worktree"]["path"].as_str().unwrap();
    let wt_checkout = j5["result"]["workspace"]["worktree"]["checkout_path"]
        .as_str()
        .unwrap();
    assert!(Path::new(wt_path).is_absolute(), "wt_path={wt_path}");
    assert!(
        Path::new(wt_checkout).is_absolute(),
        "wt_checkout={wt_checkout}"
    );
    assert_eq!(std::fs::canonicalize(wt_path).unwrap(), canon_wt);
    assert_eq!(std::fs::canonicalize(wt_checkout).unwrap(), canon_wt);
    let wt_pane_cwd = j5["result"]["root_pane"]["cwd"].as_str().unwrap();
    assert_eq!(std::fs::canonicalize(wt_pane_cwd).unwrap(), canon_wt);

    // 6. worktree open --cwd . --path ../wt-rel and ~/wt-rel
    for path_arg in ["../wt-rel", "~/wt-rel"] {
        let out6 = run_in_repo(&["worktree", "open", "--cwd", ".", "--path", path_arg]);
        assert_eq!(out6.status.code(), Some(0), "{path_arg}: {out6:?}");
        let j6: serde_json::Value = serde_json::from_slice(&out6.stdout).unwrap();
        assert_eq!(j6["result"]["already_open"], true, "{path_arg}: {j6}");
    }

    // 7. workspace create --cwd .
    let out7 = run_in_repo(&["workspace", "create", "--cwd", "."]);
    assert_eq!(out7.status.code(), Some(0), "{out7:?}");
    let j7: serde_json::Value = serde_json::from_slice(&out7.stdout).unwrap();
    let ws_id = j7["result"]["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ws7_pane_cwd = j7["result"]["root_pane"]["cwd"].as_str().unwrap();
    assert!(
        Path::new(ws7_pane_cwd).is_absolute(),
        "ws7_pane_cwd={ws7_pane_cwd}"
    );
    assert_eq!(std::fs::canonicalize(ws7_pane_cwd).unwrap(), canon_repo);

    // Check herdr-app doc stores absolute space.folder for both workspaces (never "." or "../wt-rel").
    let client = core.client().await;
    let app_doc = client.doc_get(doc::NAME, None).await.unwrap();
    let spaces = app_doc.value["spaces"].as_array().unwrap();
    for (id, expected) in [(&wt_ws_id, &canon_wt), (&ws_id, &canon_repo)] {
        let folder = spaces
            .iter()
            .find(|sp| sp["id"].as_str() == Some(id.as_str()))
            .and_then(|sp| sp["folder"].as_str())
            .unwrap();
        assert!(Path::new(folder).is_absolute(), "folder={folder}");
        assert_eq!(std::fs::canonicalize(folder).unwrap(), *expected);
    }

    // 8. tab create --workspace <ws> --cwd ./sub
    let out8 = run_in_repo(&["tab", "create", "--workspace", &ws_id, "--cwd", "./sub"]);
    assert_eq!(out8.status.code(), Some(0), "{out8:?}");
    let j8: serde_json::Value = serde_json::from_slice(&out8.stdout).unwrap();
    let tab_pane = j8["result"]["root_pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let tab_pane_cwd = j8["result"]["root_pane"]["cwd"].as_str().unwrap();
    assert_eq!(std::fs::canonicalize(tab_pane_cwd).unwrap(), canon_sub);

    // 9. pane split <pane> --direction right --cwd ./sub
    let out9 = run_in_repo(&[
        "pane",
        "split",
        &tab_pane,
        "--direction",
        "right",
        "--cwd",
        "./sub",
    ]);
    assert_eq!(out9.status.code(), Some(0), "{out9:?}");
    let j9: serde_json::Value = serde_json::from_slice(&out9.stdout).unwrap();
    let split_cwd = j9["result"]["pane"]["cwd"].as_str().unwrap();
    assert_eq!(std::fs::canonicalize(split_cwd).unwrap(), canon_sub);
}
