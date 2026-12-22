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
async fn agent_lifecycle_target_rules_prompt_wait_focus_and_explain() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let CliOutcome::Json { result: w, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["create", "--focus"])).await
    else {
        panic!("ws create failed");
    };
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();
    let t1 = w["root_pane"]["terminal_id"].as_str().unwrap().to_owned();

    // Register a hook-backed agent on p1
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&[
                "report-agent",
                &p1,
                "--source",
                "test-hook",
                "--agent",
                "claude",
                "--state",
                "idle",
            ])
        )
        .await,
        CliOutcome::Silent
    );

    // Rejects bare terminal_id and bare kind
    let bad_term = run_cli(ctx.clone(), ApiGroup::Agent, s(&["get", &t1])).await;
    assert!(matches!(
        bad_term,
        CliOutcome::ApiError { code, .. } if code == err::AGENT_NOT_FOUND
    ));
    let bad_kind = run_cli(ctx.clone(), ApiGroup::Agent, s(&["get", "claude"])).await;
    assert!(matches!(
        bad_kind,
        CliOutcome::ApiError { code, .. } if code == err::AGENT_NOT_FOUND
    ));

    // list + rename + get by unique name
    let CliOutcome::Json { result: lst, .. } =
        run_cli(ctx.clone(), ApiGroup::Agent, s(&["list"])).await
    else {
        panic!("agent list failed");
    };
    assert_eq!(lst["agents"].as_array().unwrap().len(), 1);

    let CliOutcome::Json { result: rn, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["rename", &p1, "reviewer"]),
    )
    .await
    else {
        panic!("agent rename failed");
    };
    assert_eq!(rn["agent"]["name"], "reviewer");

    let CliOutcome::Json { result: got, .. } =
        run_cli(ctx.clone(), ApiGroup::Agent, s(&["get", "reviewer"])).await
    else {
        panic!("agent get by name failed");
    };
    assert_eq!(got["agent"]["pane_id"], p1);
    assert_eq!(got["agent"]["agent"], "claude");

    // explain live JSON & text
    let CliOutcome::Json { result: exp, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["explain", "reviewer", "--json", "--verbose"]),
    )
    .await
    else {
        panic!("agent explain json failed");
    };
    assert_eq!(exp["source_authority"], "hook");
    assert_eq!(exp["agent"], "claude");

    let CliOutcome::RawText(exp_txt) =
        run_cli(ctx.clone(), ApiGroup::Agent, s(&["explain", "reviewer"])).await
    else {
        panic!("agent explain text failed");
    };
    assert!(exp_txt.contains("claude"), "{exp_txt:?}");

    // explain --file returns unsupported_operation
    let exp_file = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["explain", "--file", "/tmp/foo.txt", "--agent", "claude"]),
    )
    .await;
    assert!(matches!(
        exp_file,
        CliOutcome::ApiError { code, .. } if code == err::UNSUPPORTED_OPERATION
    ));

    // wait hits immediate idle state
    let CliOutcome::Json { result: waited, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["wait", "reviewer", "--timeout", "1000"]),
    )
    .await
    else {
        panic!("agent wait failed");
    };
    assert_eq!(waited["type"], "wait_matched");

    // prompt with --until without --wait is exit 2 usage error
    let bad_prompt = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["prompt", "reviewer", "hi", "--until", "idle"]),
    )
    .await;
    assert_eq!(bad_prompt.exit_code(), 2);

    // blocked agent refuses prompt with agent_blocked
    let _ = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "report-agent",
            &p1,
            "--source",
            "test-hook",
            "--agent",
            "claude",
            "--state",
            "blocked",
        ]),
    )
    .await;
    let blocked_prompt = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["prompt", "reviewer", "hello"]),
    )
    .await;
    assert!(matches!(
        blocked_prompt,
        CliOutcome::ApiError { code, .. } if code == err::AGENT_BLOCKED
    ));

    // attach rejects --machine with exit 2
    let mut remote_ctx = ctx.clone();
    remote_ctx.machine = Some("box".into());
    let bad_attach = run_cli(remote_ctx, ApiGroup::Agent, s(&["attach", "reviewer"])).await;
    assert_eq!(bad_attach.exit_code(), 2);

    // focus marks seen directly
    let CliOutcome::Json { result: foc, .. } =
        run_cli(ctx.clone(), ApiGroup::Agent, s(&["focus", "reviewer"])).await
    else {
        panic!("agent focus failed");
    };
    assert_eq!(foc["agent"]["focused"], true);

    // read returns raw text
    let read = run_cli(ctx.clone(), ApiGroup::Agent, s(&["read", "reviewer"])).await;
    assert!(matches!(read, CliOutcome::RawText(_)));

    // send-keys rejects invalid key atomically with cli:agent:send-keys envelope id.
    let bad_k = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["send-keys", "reviewer", "badkey!"]),
    )
    .await;
    assert!(matches!(
        bad_k,
        CliOutcome::ApiError { ref id, ref code, .. }
            if id == "cli:agent:send-keys" && code == err::INVALID_KEY
    ));

    // Regression: agent prompt rejects unknown --bogus-flag (exit 2).
    let bogus = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["prompt", "reviewer", "hello", "--bogus-flag"]),
    )
    .await;
    assert_eq!(bogus.exit_code(), 2);

    // Regression: agent explain --file missing value returns exit 2.
    let dangling_file = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&["explain", "reviewer", "--file"]),
    )
    .await;
    assert_eq!(dangling_file.exit_code(), 2);
}

#[tokio::test]
async fn agent_start_shell_wrapper_and_focus_seen_advances() {
    let core = TestCore::start().await;
    let mut env = core.env().clone();
    let bin_dir = core.root().join("mock-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let mock_maki = bin_dir.join("maki");
    std::fs::write(
        &mock_maki,
        "#!/bin/sh\nprintf '\\033]7501;state=working:app=maki\\033\\\\'\nsleep 0.2\nprintf '\\033]7501;state=idle:app=maki\\033\\\\'\nsleep 60\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mock_maki, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let old_path = env
        .get("PATH")
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    env.set("PATH", format!("{}:{old_path}", bin_dir.display()));
    let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
    let ctx = CliContext {
        session: "t".to_owned(),
        machine: None,
        env,
        paths,
        config: config::Config::default(),
    };

    let new_path = format!("{}:{old_path}", bin_dir.display());
    let path_env = format!("PATH={new_path}");
    let CliOutcome::Json { result: w, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&["create", "--env", &path_env, "--focus"]),
    )
    .await
    else {
        panic!("ws create failed");
    };
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();
    let t1 = w["root_pane"]["terminal_id"].as_str().unwrap().to_owned();

    // Invalid timeout boundary returns exit 2.
    let bad_to = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&[
            "start",
            "bot",
            "--kind",
            "maki",
            "--pane",
            &p1,
            "--timeout",
            "3000",
        ]),
    )
    .await;
    assert_eq!(bad_to.exit_code(), 2);

    // Regression: #!/bin/sh wrapper script is recognized and started cleanly.
    let start_out = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&[
            "start",
            "shbot",
            "--kind",
            "maki",
            "--pane",
            &p1,
            "--timeout",
            "6000",
        ]),
    )
    .await;
    let CliOutcome::Json {
        result: started, ..
    } = start_out
    else {
        panic!("agent start shell wrapper failed: {start_out:?}");
    };
    assert_eq!(started["type"], "agent_started");
    assert_eq!(started["agent"]["name"], "shbot");
    assert_eq!(started["agent"]["agent"], "maki");

    // Wait for idle/done then verify focus advances herdr.seen.
    let _ = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&[
            "wait",
            "shbot",
            "--until",
            "done",
            "--until",
            "idle",
            "--timeout",
            "5000",
        ]),
    )
    .await;
    let client = core.client().await;
    let turn = client.get(&t1).await.unwrap().turn;
    assert!(turn > 0, "expected turn > 0 after working->idle");
    client.label(&t1, [("herdr.seen", "0")]).await.unwrap();

    let CliOutcome::Json {
        result: focused, ..
    } = run_cli(ctx.clone(), ApiGroup::Agent, s(&["focus", "shbot"])).await
    else {
        panic!("agent focus failed");
    };
    assert_eq!(focused["agent"]["agent_status"], "idle");
    assert_eq!(
        client.get(&t1).await.unwrap().label("herdr.seen"),
        Some(turn.to_string().as_str())
    );
}

#[tokio::test]
async fn agent_start_handles_transient_and_persistent_blocked_with_alias() {
    let core = TestCore::start().await;
    let mut env = core.env().clone();
    let bin_dir = core.root().join("mock-bin-agy");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let mock_agy = bin_dir.join("agy");
    std::fs::write(
        &mock_agy,
        "#!/bin/sh\nprintf '\\033]7501;state=blocked:app=antigravity\\033\\\\'\nif [ \"$1\" = \"--stick\" ]; then\n  sleep 60\nelse\n  sleep 0.4\n  printf '\\033]7501;state=idle:app=antigravity\\033\\\\'\n  sleep 60\nfi\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&mock_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let old_path = env
        .get("PATH")
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    let new_path = format!("{}:{old_path}", bin_dir.display());
    env.set("PATH", &new_path);
    let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
    let ctx = CliContext {
        session: "t".to_owned(),
        machine: None,
        env,
        paths,
        config: config::Config::default(),
    };

    let path_env = format!("PATH={new_path}");
    let CliOutcome::Json { result: w, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&["create", "--env", &path_env, "--focus"]),
    )
    .await
    else {
        panic!("ws create failed");
    };
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();

    let CliOutcome::Json { result: sp, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["split", &p1, "--direction", "right", "--env", &path_env]),
    )
    .await
    else {
        panic!("pane split failed");
    };
    let p2 = sp["pane"]["pane_id"].as_str().unwrap().to_owned();

    // Transient blocked -> idle with OSC 7501 app=antigravity succeeds cleanly.
    let ok_out = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&[
            "start",
            "agybot",
            "--kind",
            "agy",
            "--pane",
            &p1,
            "--timeout",
            "8000",
        ]),
    )
    .await;
    let CliOutcome::Json {
        result: started, ..
    } = ok_out
    else {
        panic!("expected transient blocked agy start to succeed: {ok_out:?}");
    };
    assert_eq!(started["type"], "agent_started");
    assert_eq!(started["agent"]["name"], "agybot");
    assert_eq!(started["agent"]["agent"], "agy");
    assert_eq!(started["agent"]["agent_status"], "idle");

    // Persistent blocked fails fast with agent_not_ready and preserves agent name label.
    let stuck_out = run_cli(
        ctx.clone(),
        ApiGroup::Agent,
        s(&[
            "start",
            "stuckbot",
            "--kind",
            "agy",
            "--pane",
            &p2,
            "--timeout",
            "8000",
            "--",
            "--stick",
        ]),
    )
    .await;
    assert!(
        matches!(stuck_out, CliOutcome::ApiError { ref code, .. } if code == err::AGENT_NOT_READY),
        "expected agent_not_ready, got: {stuck_out:?}"
    );
    let CliOutcome::Json { result: got, .. } =
        run_cli(ctx.clone(), ApiGroup::Agent, s(&["get", "stuckbot"])).await
    else {
        panic!("expected agent get stuckbot to succeed");
    };
    assert_eq!(got["agent"]["name"], "stuckbot");
    assert_eq!(got["agent"]["agent"], "agy");
    assert_eq!(got["agent"]["agent_status"], "blocked");
}
