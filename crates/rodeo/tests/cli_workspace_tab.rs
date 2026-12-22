use std::path::Path;

use hc::TestCore;
use rodeo::api::{ApiGroup, CliContext, CliOutcome, err, run_cli};

fn ctx_for(core: &TestCore) -> CliContext {
    let paths = config::Paths::from_lookup(|k| core.env().get(k).map(ToOwned::to_owned));
    CliContext {
        session: "t".to_owned(),
        machine: None,
        env: core.env().clone(),
        paths,
        config: config::Config::default(),
    }
}

fn s(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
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
async fn workspace_crud_metadata_and_close_without_replacement_shell() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    // create (default --no-focus)
    let created = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&[
            "create",
            "--cwd",
            &core.root().display().to_string(),
            "--label",
            "alpha",
            "--env",
            "DEMO=1",
        ]),
    )
    .await;
    let CliOutcome::Json { id, result } = created else {
        panic!("expected json: {created:?}");
    };
    assert_eq!(id, "cli:workspace:create");
    assert_eq!(result["type"], "workspace_created");
    let ws1 = result["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let tab1 = result["tab"]["tab_id"].as_str().unwrap().to_owned();
    let pane1 = result["root_pane"]["pane_id"].as_str().unwrap().to_owned();
    assert!(ws1.starts_with("sp"));
    assert!(tab1.starts_with("tb"));
    assert!(pane1.starts_with('p'));

    // create second workspace with --focus
    let created2 = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&["create", "--label", "beta", "--focus"]),
    )
    .await;
    let CliOutcome::Json { result: r2, .. } = created2 else {
        panic!("expected json: {created2:?}");
    };
    let ws2 = r2["workspace"]["workspace_id"].as_str().unwrap().to_owned();
    assert_eq!(r2["workspace"]["focused"], true);

    // focus ws1 back
    let focused = run_cli(ctx.clone(), ApiGroup::Workspace, s(&["focus", &ws1])).await;
    let CliOutcome::Json { result: fr, .. } = focused else {
        panic!("expected json: {focused:?}");
    };
    assert_eq!(fr["workspace"]["workspace_id"], ws1);
    assert_eq!(fr["workspace"]["focused"], true);

    // rename multi-word
    let renamed = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&["rename", &ws1, "Alpha", "Main"]),
    )
    .await;
    let CliOutcome::Json { result: rr, .. } = renamed else {
        panic!("expected json: {renamed:?}");
    };
    assert_eq!(rr["workspace"]["label"], "Alpha Main");

    // report-metadata (silent)
    let meta_out = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&[
            "report-metadata",
            &ws1,
            "--source",
            "ci",
            "--token",
            "env=staging",
            "--seq",
            "2",
            "--ttl-ms",
            "60000",
        ]),
    )
    .await;
    assert_eq!(meta_out, CliOutcome::Silent);

    let got = run_cli(ctx.clone(), ApiGroup::Workspace, s(&["get", &ws1])).await;
    let CliOutcome::Json { result: gr, .. } = got else {
        panic!("expected json: {got:?}");
    };
    assert_eq!(gr["workspace"]["tokens"]["env"], "staging");

    // reserved token 'where' rejected
    let bad_tok = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&[
            "report-metadata",
            &ws1,
            "--source",
            "ci",
            "--token",
            "where=x",
        ]),
    )
    .await;
    assert!(matches!(
        bad_tok,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_ARGUMENT
    ));

    // list returns both
    let listed = run_cli(ctx.clone(), ApiGroup::Workspace, s(&["list"])).await;
    let CliOutcome::Json { result: lr, .. } = listed else {
        panic!("expected json: {listed:?}");
    };
    assert_eq!(lr["workspaces"].as_array().unwrap().len(), 2);

    // close ws1 GCs rodeo-meta
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["close", &ws1])).await,
        CliOutcome::Silent
    );
    let client = core.client().await;
    let meta_raw = client
        .doc_get(rodeo::api::schema::RODEO_META_DOC, None)
        .await
        .unwrap();
    let meta_doc: rodeo::api::schema::RodeoMetaDoc =
        serde_json::from_value(meta_raw.value).unwrap();
    assert!(!meta_doc.workspaces.contains_key(&ws1));

    // close last workspace ws2 does NOT auto-spawn a replacement shell
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["close", &ws2])).await,
        CliOutcome::Silent
    );
    let empty_list = run_cli(ctx.clone(), ApiGroup::Workspace, s(&["list"])).await;
    let CliOutcome::Json { result: er, .. } = empty_list else {
        panic!("expected json: {empty_list:?}");
    };
    assert_eq!(er["workspaces"].as_array().unwrap().len(), 0);

    // missing workspace returns workspace_not_found
    let missing = run_cli(ctx.clone(), ApiGroup::Workspace, s(&["get", "spmissing"])).await;
    assert!(matches!(
        missing,
        CliOutcome::ApiError { code, .. } if code == err::WORKSPACE_NOT_FOUND
    ));
}

#[tokio::test]
async fn workspace_group_close_protection_and_tab_confirmation_required() {
    let core = TestCore::start().await;
    let mut ctx = ctx_for(&core);
    ctx.config.ui.confirm_close = true;

    let repo = core.root().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&core, &repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "hello").unwrap();
    git(&core, &repo, &["add", "."]);
    git(&core, &repo, &["commit", "-qm", "init"]);
    let wt = core.root().join("wt-child");
    git(
        &core,
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            &wt.display().to_string(),
        ],
    );

    let CliOutcome::Json { result: p, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&["create", "--cwd", &repo.display().to_string()]),
    )
    .await
    else {
        panic!("parent create failed");
    };
    let parent_ws = p["workspace"]["workspace_id"].as_str().unwrap().to_owned();
    let parent_tab = p["tab"]["tab_id"].as_str().unwrap().to_owned();

    let CliOutcome::Json { result: c, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&["create", "--cwd", &wt.display().to_string()]),
    )
    .await
    else {
        panic!("child create failed");
    };
    let _child_ws = c["workspace"]["workspace_id"].as_str().unwrap().to_owned();

    // Closing parent without --group is rejected
    let blocked = run_cli(ctx.clone(), ApiGroup::Workspace, s(&["close", &parent_ws])).await;
    assert!(matches!(
        blocked,
        CliOutcome::ApiError { code, .. } if code == err::WORKSPACE_GROUP_CLOSE_REQUIRED
    ));

    // Closing last tab of parent with confirm_close=true returns confirmation_required
    let tab_blocked = run_cli(ctx.clone(), ApiGroup::Tab, s(&["close", &parent_tab])).await;
    assert!(matches!(
        tab_blocked,
        CliOutcome::ApiError { code, .. } if code == err::CONFIRMATION_REQUIRED
    ));

    // Closing parent WITH --group succeeds and closes both
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Workspace,
            s(&["close", &parent_ws, "--group"])
        )
        .await,
        CliOutcome::Silent
    );
    let CliOutcome::Json { result: lr, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["list"])).await
    else {
        panic!("list failed");
    };
    assert_eq!(lr["workspaces"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn tab_crud_lifecycle_and_errors() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let CliOutcome::Json { result: w, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["create", "--focus"])).await
    else {
        panic!("ws create failed");
    };
    let ws = w["workspace"]["workspace_id"].as_str().unwrap().to_owned();

    let CliOutcome::Json { result: tc, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Tab,
        s(&["create", "--workspace", &ws, "--label", "build"]),
    )
    .await
    else {
        panic!("tab create failed");
    };
    assert_eq!(tc["type"], "tab_created");
    let tb2 = tc["tab"]["tab_id"].as_str().unwrap().to_owned();
    assert_eq!(tc["tab"]["label"], "build");

    let CliOutcome::Json { result: tl, .. } =
        run_cli(ctx.clone(), ApiGroup::Tab, s(&["list", "--workspace", &ws])).await
    else {
        panic!("tab list failed");
    };
    assert_eq!(tl["tabs"].as_array().unwrap().len(), 2);

    let CliOutcome::Json { result: tf, .. } =
        run_cli(ctx.clone(), ApiGroup::Tab, s(&["focus", &tb2])).await
    else {
        panic!("tab focus failed");
    };
    assert_eq!(tf["tab"]["focused"], true);

    let CliOutcome::Json { result: tr, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Tab,
        s(&["rename", &tb2, "ci", "logs"]),
    )
    .await
    else {
        panic!("tab rename failed");
    };
    assert_eq!(tr["tab"]["label"], "ci logs");

    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Tab, s(&["close", &tb2])).await,
        CliOutcome::Silent
    );
    let missing = run_cli(ctx.clone(), ApiGroup::Tab, s(&["get", &tb2])).await;
    assert!(matches!(
        missing,
        CliOutcome::ApiError { code, .. } if code == err::TAB_NOT_FOUND
    ));
}
