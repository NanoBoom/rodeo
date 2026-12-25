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

#[tokio::test]
async fn pane_layout_split_focus_zoom_resize_swap_move_rename_input_close() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let CliOutcome::Json { result: w, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["create", "--focus"])).await
    else {
        panic!("ws create failed");
    };
    let ws1 = w["workspace"]["workspace_id"].as_str().unwrap().to_owned();
    let tb1 = w["tab"]["tab_id"].as_str().unwrap().to_owned();
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();

    // current falls back to focused pane
    let CliOutcome::Json { result: cur, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["current"])).await
    else {
        panic!("pane current failed");
    };
    assert_eq!(cur["pane"]["pane_id"], p1);

    // Regression: --pane and --current are mutually exclusive (exit 2).
    let both = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["current", "--pane", &p1, "--current"]),
    )
    .await;
    assert_eq!(both.exit_code(), 2);

    // Regression: out-of-range --ratio returns exit 2 instead of silently clamping.
    let bad_ratio = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["split", &p1, "--direction", "right", "--ratio", "-0.5"]),
    )
    .await;
    assert_eq!(bad_ratio.exit_code(), 2);

    // split right (default --no-focus)
    let CliOutcome::Json { result: sp, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "split",
            &p1,
            "--direction",
            "right",
            "--ratio",
            "0.4",
            "--right-click",
            "pane",
        ]),
    )
    .await
    else {
        panic!("pane split failed");
    };
    let p2 = sp["pane"]["pane_id"].as_str().unwrap().to_owned();
    let t2 = sp["pane"]["terminal_id"].as_str().unwrap().to_owned();
    assert_eq!(sp["pane"]["focused"], false);

    // Verify right-click label
    let client = core.client().await;
    let term2 = client.get(&t2).await.unwrap();
    assert_eq!(term2.label("herdr.right-click"), Some("program"));

    // input switches right-click back to menu
    let CliOutcome::Json { .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["input", &p2, "--right-click", "herdr"]),
    )
    .await
    else {
        panic!("pane input failed");
    };
    assert_eq!(
        client.get(&t2).await.unwrap().label("herdr.right-click"),
        Some("menu")
    );

    // layout / neighbor / edges
    let CliOutcome::Json { result: lay, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["layout", "--pane", &p1])).await
    else {
        panic!("pane layout failed");
    };
    assert_eq!(lay["layout"]["panes"].as_array().unwrap().len(), 2);

    let CliOutcome::Json { result: nb, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["neighbor", "--pane", &p1, "--direction", "right"]),
    )
    .await
    else {
        panic!("pane neighbor failed");
    };
    assert_eq!(nb["neighbor"]["neighbor_pane_id"], p2);

    let CliOutcome::Json { result: ed, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["edges", "--pane", &p1])).await
    else {
        panic!("pane edges failed");
    };
    assert_eq!(ed["edges"]["left"], true);
    assert_eq!(ed["edges"]["right"], false);

    // zoom hides other pane and neighbor becomes null
    let CliOutcome::Json { result: zm, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["zoom", &p1, "--on"])).await
    else {
        panic!("pane zoom failed");
    };
    assert_eq!(zm["zoom"]["zoomed"], true);
    assert_eq!(zm["zoom"]["layout"]["panes"].as_array().unwrap().len(), 1);
    let CliOutcome::Json { result: znb, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["neighbor", "--pane", &p1, "--direction", "right"]),
    )
    .await
    else {
        panic!("zoomed neighbor failed");
    };
    assert!(znb["neighbor"]["neighbor_pane_id"].is_null());

    // zoom already zoomed
    let CliOutcome::Json { result: zm2, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["zoom", &p1, "--on"])).await
    else {
        panic!("zoom repeat failed");
    };
    assert_eq!(zm2["zoom"]["reason"], "already_zoomed");

    // unzoom
    let _ = run_cli(ctx.clone(), ApiGroup::Pane, s(&["zoom", &p1, "--off"])).await;

    // focus right marks agent turn seen directly via hc.label
    client.label(&t2, [("herdr.seen", "0")]).await.unwrap();
    let CliOutcome::Json { result: foc, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["focus", "--pane", &p1, "--direction", "right"]),
    )
    .await
    else {
        panic!("pane focus failed");
    };
    assert_eq!(foc["focus"]["changed"], true);

    // focus right again has no_neighbor
    let CliOutcome::Json { result: foc2, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["focus", "--pane", &p2, "--direction", "right"]),
    )
    .await
    else {
        panic!("pane focus no_neighbor failed");
    };
    assert_eq!(foc2["focus"]["changed"], false);
    assert_eq!(foc2["focus"]["reason"], "no_neighbor");

    // resize
    let CliOutcome::Json { result: rsz, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "resize",
            "--pane",
            &p1,
            "--direction",
            "right",
            "--amount",
            "0.1",
        ]),
    )
    .await
    else {
        panic!("pane resize failed");
    };
    assert_eq!(rsz["resize"]["changed"], true);

    // rename and clear
    let CliOutcome::Json { result: rn, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["rename", &p1, "dev", "shell"]),
    )
    .await
    else {
        panic!("pane rename failed");
    };
    assert_eq!(rn["pane"]["label"], "dev shell");
    let CliOutcome::Json { result: rn_clr, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["rename", &p1, "--clear"])).await
    else {
        panic!("pane rename clear failed");
    };
    assert!(rn_clr["pane"]["label"].is_null());

    // process-info
    let CliOutcome::Json { result: pi, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["process-info", "--pane", &p1]),
    )
    .await
    else {
        panic!("process-info failed");
    };
    assert_eq!(pi["process_info"]["pane_id"], p1);

    // swap by explicit source/target
    let CliOutcome::Json { result: sw, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["swap", "--source-pane", &p1, "--target-pane", &p2]),
    )
    .await
    else {
        panic!("pane swap failed");
    };
    assert_eq!(sw["swap"]["changed"], true);

    // move p2 to new tab (default --focus=true) preserves pane_id and updates herdr.tab label
    let CliOutcome::Json { result: mv, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "move",
            &p2,
            "--new-tab",
            "--workspace",
            &ws1,
            "--label",
            "moved",
        ]),
    )
    .await
    else {
        panic!("pane move failed");
    };
    assert_eq!(mv["move_result"]["changed"], true);
    assert_eq!(mv["move_result"]["pane"]["pane_id"], p2);
    assert_eq!(mv["move_result"]["focused_pane_id"], p2);
    let moved_tab = mv["move_result"]["pane"]["tab_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(moved_tab, tb1);
    assert_eq!(
        client.get(&t2).await.unwrap().label("herdr.tab"),
        Some(moved_tab.as_str())
    );

    // list workspace panes
    let CliOutcome::Json { result: lst, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["list", "--workspace", &ws1]),
    )
    .await
    else {
        panic!("pane list failed");
    };
    assert_eq!(lst["panes"].as_array().unwrap().len(), 2);

    // close p2
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["close", &p2])).await,
        CliOutcome::Silent
    );
    let gone = run_cli(ctx.clone(), ApiGroup::Pane, s(&["get", &p2])).await;
    assert!(matches!(
        gone,
        CliOutcome::ApiError { code, .. } if code == err::PANE_NOT_FOUND
    ));
}

#[tokio::test]
async fn pane_focus_advances_herdr_seen_on_osc7501_agent() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);
    let client = core.client().await;

    let CliOutcome::Json { result: w, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["create", "--focus"])).await
    else {
        panic!("ws create failed");
    };
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();
    let CliOutcome::Json { result: sp, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["split", &p1, "--direction", "right"]),
    )
    .await
    else {
        panic!("split failed");
    };
    let p2 = sp["pane"]["pane_id"].as_str().unwrap().to_owned();
    let t2 = sp["pane"]["terminal_id"].as_str().unwrap().to_owned();

    // Trigger OSC 7501 working -> idle to bump turn > 0.
    let _ = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "run",
            &p2,
            r"printf '\033]7501;state=working:app=claude-code\033\\'; sleep 0.1; printf '\033]7501;state=idle:app=claude-code\033\\'",
        ]),
    )
    .await;
    let mut turn = 0;
    for _ in 0..40 {
        turn = client.get(&t2).await.unwrap().turn;
        if turn > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(turn > 0, "expected OSC 7501 turn > 0");
    client.label(&t2, [("herdr.seen", "0")]).await.unwrap();

    let CliOutcome::Json { result: foc, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["focus", "--pane", &p1, "--direction", "right"]),
    )
    .await
    else {
        panic!("pane focus failed");
    };
    assert_eq!(foc["focus"]["changed"], true);
    assert_eq!(foc["focus"]["target_pane_id"], p2);
    assert_eq!(
        client.get(&t2).await.unwrap().label("herdr.seen"),
        Some(turn.to_string().as_str())
    );
}

#[tokio::test]
async fn pane_focus_by_pane_id_supports_direct_jump_and_requires_direction_for_current() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let CliOutcome::Json { result: w, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["create", "--focus"])).await
    else {
        panic!("ws create failed");
    };
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();
    let CliOutcome::Json { result: sp2, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["split", &p1, "--direction", "right", "--focus"]),
    )
    .await
    else {
        panic!("split p2 failed");
    };
    let p2 = sp2["pane"]["pane_id"].as_str().unwrap().to_owned();
    let CliOutcome::Json { result: sp3, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["split", &p2, "--direction", "right", "--focus"]),
    )
    .await
    else {
        panic!("split p3 failed");
    };
    let p3 = sp3["pane"]["pane_id"].as_str().unwrap().to_owned();

    // --current without --direction remains a usage error (exit 2).
    let missing_dir = run_cli(ctx.clone(), ApiGroup::Pane, s(&["focus", "--current"])).await;
    assert_eq!(missing_dir.exit_code(), 2);

    // Direct jump from p3 -> p1 (skips p2).
    let CliOutcome::Json { result: foc, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["focus", "--pane", &p1])).await
    else {
        panic!("direct pane focus failed");
    };
    assert_eq!(foc["type"], "pane_focus");
    assert_eq!(foc["focus"]["changed"], true);
    assert_eq!(foc["focus"]["source_pane_id"], p3);
    assert_eq!(foc["focus"]["target_pane_id"], p1);
    assert_eq!(foc["focus"]["focused_pane_id"], p1);
    assert!(foc["focus"]["direction"].is_null());

    // Focusing the already-focused pane reports already_focused.
    let CliOutcome::Json {
        result: foc_same, ..
    } = run_cli(ctx.clone(), ApiGroup::Pane, s(&["focus", &p1])).await
    else {
        panic!("repeat direct focus failed");
    };
    assert_eq!(foc_same["focus"]["changed"], false);
    assert_eq!(foc_same["focus"]["reason"], "already_focused");

    // Nonexistent pane ID returns PANE_NOT_FOUND.
    let gone = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["focus", "--pane", "no-such-pane"]),
    )
    .await;
    assert!(matches!(
        gone,
        CliOutcome::ApiError { code, .. } if code == err::PANE_NOT_FOUND
    ));
}
