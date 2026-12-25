use std::time::Duration;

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
async fn pane_io_read_send_keys_run_wait_output_and_timeout() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let CliOutcome::Json { result: w, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["create", "--focus"])).await
    else {
        panic!("ws create failed");
    };
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();

    // Atomic send-keys validation rejects invalid key before sending anything
    let bad = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["send-keys", &p1, "enter", "not-a-valid-key"]),
    )
    .await;
    assert!(matches!(
        bad,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_KEY
    ));

    // run command silently
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&["run", &p1, "echo MARK-$((20+22))"])
        )
        .await,
        CliOutcome::Silent
    );

    // wait-output matches line
    let CliOutcome::Json {
        result: matched, ..
    } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "wait-output",
            &p1,
            "--match",
            "MARK-42",
            "--timeout",
            "5000",
        ]),
    )
    .await
    else {
        panic!("wait-output failed");
    };
    assert_eq!(matched["type"], "output_matched");
    assert!(
        matched["matched_line"]
            .as_str()
            .unwrap()
            .contains("MARK-42")
    );

    // wait-output regex
    let CliOutcome::Json { result: reg, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "wait-output",
            &p1,
            "--regex",
            r"MARK-\d+",
            "--timeout",
            "2000",
        ]),
    )
    .await
    else {
        panic!("wait-output regex failed");
    };
    assert_eq!(reg["type"], "output_matched");

    // wait-output timeout
    let timed_out = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "wait-output",
            &p1,
            "--match",
            "NEVER_APPEARS",
            "--timeout",
            "200",
        ]),
    )
    .await;
    assert!(matches!(
        timed_out,
        CliOutcome::ApiError { code, .. } if code == err::TIMEOUT
    ));

    // wait-output rejects detection source with exit 2 (UsageError)
    let bad_src = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["wait-output", &p1, "--match", "x", "--source", "detection"]),
    )
    .await;
    assert_eq!(bad_src.exit_code(), 2);

    // read returns raw text
    let CliOutcome::RawText(text) = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["read", &p1, "--source", "recent", "--lines", "40"]),
    )
    .await
    else {
        panic!("pane read failed");
    };
    assert!(text.contains("MARK-42"), "{text:?}");

    // send-text + send-keys enter
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&["send-text", &p1, "echo", "KEYS-OK"])
        )
        .await,
        CliOutcome::Silent
    );
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["send-keys", &p1, "enter"])).await,
        CliOutcome::Silent
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let CliOutcome::Json { result: km, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "wait-output",
            &p1,
            "--match",
            "KEYS-OK",
            "--timeout",
            "5000",
        ]),
    )
    .await
    else {
        panic!("wait-output KEYS-OK failed");
    };
    assert_eq!(km["type"], "output_matched");

    // Regression: pane run preserves `--color=never` and `--help` verbatim (not hijacked by help or `=` split).
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&["run", &p1, "echo EQTEST --color=never --help"])
        )
        .await,
        CliOutcome::Silent
    );
    let CliOutcome::Json { result: eqm, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "wait-output",
            &p1,
            "--match",
            "EQTEST --color=never --help",
            "--timeout",
            "5000",
        ]),
    )
    .await
    else {
        panic!("wait-output EQTEST failed");
    };
    assert!(
        eqm["matched_line"]
            .as_str()
            .unwrap()
            .contains("EQTEST --color=never --help")
    );

    // Regression: pane read --source visible --lines 30 returns actual content on tall headless screen.
    let CliOutcome::RawText(vis) = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["read", &p1, "--source", "visible", "--lines", "30"]),
    )
    .await
    else {
        panic!("pane read visible failed");
    };
    assert!(vis.contains("EQTEST --color=never --help"), "{vis:?}");

    // Regression: atomic send-keys failure does NOT send preceding key.
    let bad_atom = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["send-keys", &p1, "a", "not-a-valid-key"]),
    )
    .await;
    assert!(matches!(
        bad_atom,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_KEY
    ));

    // Regression: wait-output --match --help is treated as a value, not help.
    let help_match = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&["wait-output", &p1, "--match", "--help", "--timeout", "2000"]),
    )
    .await;
    assert!(
        matches!(help_match, CliOutcome::Json { .. }),
        "{help_match:?}"
    );
}

#[tokio::test]
async fn pane_hooks_and_metadata_lifecycle() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let CliOutcome::Json { result: w, .. } =
        run_cli(ctx.clone(), ApiGroup::Workspace, s(&["create", "--focus"])).await
    else {
        panic!("ws create failed");
    };
    let p1 = w["root_pane"]["pane_id"].as_str().unwrap().to_owned();

    // report-agent with session and resume command
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&[
                "report-agent",
                &p1,
                "--source",
                "claude-hook",
                "--agent",
                "claude",
                "--state",
                "working",
                "--seq",
                "1",
                "--agent-session-id",
                "sess-123",
                "--",
                "claude",
                "--resume",
                "sess-123",
            ])
        )
        .await,
        CliOutcome::Silent
    );

    // Invalid resume command containing single quote rejected
    let bad_resume = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "report-agent-session",
            &p1,
            "--source",
            "claude-hook",
            "--agent",
            "claude",
            "--agent-session-id",
            "s1",
            "--",
            "claude",
            "bad'quote",
        ]),
    )
    .await;
    assert!(matches!(
        bad_resume,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_ARGUMENT
    ));

    // report-metadata rejects reserved key 'where'
    let bad_meta = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "report-metadata",
            &p1,
            "--source",
            "ui",
            "--token",
            "where=nope",
        ]),
    )
    .await;
    assert!(matches!(
        bad_meta,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_ARGUMENT
    ));

    // report-metadata valid patch
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&[
                "report-metadata",
                &p1,
                "--source",
                "ui",
                "--agent",
                "claude",
                "--title",
                "Code Reviewer",
                "--display-agent",
                "Claude 4",
                "--state-label",
                "working=reviewing",
                "--token",
                "pr=42",
                "--seq",
                "1",
            ])
        )
        .await,
        CliOutcome::Silent
    );

    let CliOutcome::Json { result: info, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["get", &p1])).await
    else {
        panic!("pane get failed");
    };
    assert_eq!(info["pane"]["agent"], "claude");
    assert_eq!(info["pane"]["agent_status"], "working");
    assert_eq!(info["pane"]["title"], "Code Reviewer");
    assert_eq!(info["pane"]["display_agent"], "Claude 4");
    assert_eq!(info["pane"]["state_labels"]["working"], "reviewing");
    assert_eq!(info["pane"]["tokens"]["pr"], "42");
    assert_eq!(info["pane"]["agent_session"]["value"], "sess-123");

    // Regression: missing flag value on report-agent returns exit 2 UsageError.
    let missing_val = run_cli(
        ctx.clone(),
        ApiGroup::Pane,
        s(&[
            "report-agent",
            &p1,
            "--source",
            "claude-hook",
            "--agent",
            "claude",
            "--state",
            "working",
            "--message",
        ]),
    )
    .await;
    assert_eq!(missing_val.exit_code(), 2);

    // Regression: release-agent with mismatched --agent does NOT clear hook.
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&[
                "release-agent",
                &p1,
                "--source",
                "claude-hook",
                "--agent",
                "codex",
                "--seq",
                "2",
            ])
        )
        .await,
        CliOutcome::Silent
    );
    let CliOutcome::Json { result: still, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["get", &p1])).await
    else {
        panic!("pane get after mismatch release failed");
    };
    assert_eq!(still["pane"]["agent"], "claude");

    // release-agent with matching source and canonical agent clears hook
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Pane,
            s(&[
                "release-agent",
                &p1,
                "--source",
                "claude-hook",
                "--agent",
                "claude-code",
                "--seq",
                "2",
            ])
        )
        .await,
        CliOutcome::Silent
    );
    let CliOutcome::Json { result: after, .. } =
        run_cli(ctx.clone(), ApiGroup::Pane, s(&["get", &p1])).await
    else {
        panic!("pane get after release failed");
    };
    assert!(after["pane"]["agent"].is_null());
}
