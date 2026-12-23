#[path = "common/mod.rs"]
mod common;

use std::time::Duration;

use config::ToastDelivery;
use hc::TestCore;
use rodeo::api::{ApiGroup, CliContext, CliOutcome, err, run_cli};
use rodeo::app::App;
use serde_json::Value;

fn ctx_for(core: &TestCore) -> CliContext {
    let mut env = core.env().clone();
    env.set("RODEO_DISABLE_SOUND", "1");
    env.set("NEXTEST", "1");
    let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
    let session = env
        .get("HC_SESSION")
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_owned());
    CliContext {
        session,
        machine: None,
        env,
        paths,
        config: config::Config::default(),
    }
}

fn s(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

async fn with_live_ctl<T: 'static>(
    harness: &mut common::Harness,
    fut: impl std::future::Future<Output = T> + 'static,
) -> T {
    let handle = tokio::task::spawn_local(fut);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if handle.is_finished() {
            return handle.await.expect("live ctl task completed");
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "live ctl call timed out"
        );
        let _ = tokio::time::timeout(Duration::from_millis(20), harness.runner.step()).await;
    }
}

fn ctl_ctx(harness: &common::Harness) -> CliContext {
    let mut ctx = ctx_for(&harness.core);
    if let Some(ctl) = &harness.runner.app.ctl {
        ctx.env.set(config::CTL_SOCKET_ENV, ctl.socket());
    }
    ctx.paths = config::Paths::from_lookup(|k| ctx.env.get(k).map(ToOwned::to_owned));
    ctx.config = config::Config::load(&harness.config_path).config;
    ctx.paths.config = harness.config_path.clone();
    ctx
}

struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn status_stopped_does_not_autostart_hc_and_running_reports_server() {
    // Keep temp path short: macOS limits Unix socket paths to 103 bytes.
    let tmp = TempDir(std::path::PathBuf::from(format!(
        "/tmp/rst-{}",
        std::process::id()
    )));
    let dir = &tmp.0;
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let mut env = hc::Env::new();
    env.set("HOME", dir);
    env.set("XDG_STATE_HOME", dir.join("s"));
    env.set("XDG_RUNTIME_DIR", dir.join("r"));
    env.set("XDG_CONFIG_HOME", dir.join("c"));
    env.set("HC_SESSION", "never-started");
    let paths = config::Paths::from_lookup(|k| env.get(k).map(ToOwned::to_owned));
    let ctx = CliContext {
        session: "never-started".to_owned(),
        machine: None,
        env,
        paths,
        config: config::Config::default(),
    };

    let out = run_cli(ctx.clone(), ApiGroup::Status, s(&["server", "--json"])).await;
    let CliOutcome::RawText(text) = out else {
        panic!("expected raw json, got: {out:?}");
    };
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["status"], "not_running");
    assert_eq!(parsed["running"], false);
    assert!(
        !dir.join("s/herdr-core/never-started").exists(),
        "status must not auto-start hc"
    );

    let CliOutcome::RawText(full_text) = run_cli(ctx.clone(), ApiGroup::Status, s(&[])).await
    else {
        panic!("expected text status");
    };
    assert!(full_text.contains("client:"));
    assert!(full_text.contains("server:"));
    assert!(full_text.contains("not_running"));

    let mut remote_ctx = ctx.clone();
    remote_ctx.machine = Some("box".to_owned());
    assert_eq!(
        run_cli(remote_ctx, ApiGroup::Status, s(&["client"]))
            .await
            .exit_code(),
        2
    );

    // Also check status --json, status client --json, and status server --machine missing
    let CliOutcome::RawText(client_json) =
        run_cli(ctx.clone(), ApiGroup::Status, s(&["client", "--json"])).await
    else {
        panic!("expected client json");
    };
    let client_val: Value = serde_json::from_str(&client_json).unwrap();
    assert_eq!(client_val["tui_connected"], false);

    let CliOutcome::RawText(full_json) =
        run_cli(ctx.clone(), ApiGroup::Status, s(&["--json"])).await
    else {
        panic!("expected full json");
    };
    let full_val: Value = serde_json::from_str(&full_json).unwrap();
    assert_eq!(full_val["client"]["tui_connected"], false);
    assert_eq!(full_val["server"]["status"], "not_running");

    // Single-dash unknown flags must fail with UsageError (2) without touching hc.
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["status", "-j"]))
            .await
            .exit_code(),
        2
    );
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Machine,
            s(&["rename", "-x", "--label", "y"])
        )
        .await
        .exit_code(),
        2
    );
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Terminal, s(&["attach", "-x"]))
            .await
            .exit_code(),
        2
    );

    // Running TestCore reports running server status.
    let core = TestCore::start().await;
    let running_ctx = ctx_for(&core);
    let CliOutcome::RawText(running_json) = run_cli(
        running_ctx.clone(),
        ApiGroup::Status,
        s(&["server", "--json"]),
    )
    .await
    else {
        panic!("expected running json");
    };
    let running: Value = serde_json::from_str(&running_json).unwrap();
    assert_eq!(running["status"], "running");
    assert_eq!(running["running"], true);
    assert!(running["pid"].as_u64().is_some());

    let mut missing_machine_ctx = running_ctx;
    missing_machine_ctx.machine = Some("missing-box".to_owned());
    let missing_srv = run_cli(
        missing_machine_ctx,
        ApiGroup::Status,
        s(&["server", "--json"]),
    )
    .await;
    assert_eq!(missing_srv.exit_code(), 1);
    assert!(matches!(
        missing_srv,
        CliOutcome::ApiError { code, .. } if code == err::MACHINE_UNAVAILABLE
    ));
}

#[tokio::test]
async fn api_snapshot_returns_workspace_tab_pane_layout_and_focus() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);
    let CliOutcome::Json {
        result: created, ..
    } = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&[
            "create",
            "--cwd",
            &core.root().display().to_string(),
            "--label",
            "snap-ws",
            "--focus",
        ]),
    )
    .await
    else {
        panic!("expected workspace create json");
    };
    let ws = created["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let tab = created["tab"]["tab_id"].as_str().unwrap().to_owned();
    let pane = created["root_pane"]["pane_id"].as_str().unwrap().to_owned();

    let CliOutcome::Json { id, result } = run_cli(ctx, ApiGroup::Api, s(&["snapshot"])).await
    else {
        panic!("expected snapshot json");
    };
    assert_eq!(id, "cli:api:snapshot");
    assert_eq!(result["type"], "session_snapshot");
    let snap = &result["snapshot"];
    assert_eq!(snap["focused_workspace_id"], ws);
    assert_eq!(snap["focused_tab_id"], tab);
    assert_eq!(snap["focused_pane_id"], pane);
    assert_eq!(snap["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(snap["tabs"].as_array().unwrap().len(), 1);
    assert_eq!(snap["panes"].as_array().unwrap().len(), 1);
    assert_eq!(snap["layouts"].as_array().unwrap().len(), 1);
    assert!(snap["agents"].is_array());
}

#[tokio::test]
async fn terminal_attach_and_headless_title_behave_as_expected() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let bad = run_cli(
        ctx.clone(),
        ApiGroup::Terminal,
        s(&["attach", "missing-id"]),
    )
    .await;
    assert!(matches!(
        bad,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_TARGET
    ));

    // Create a local workspace so we have a local pane ID; qualified bogus-box/<pane_id> must NOT misroute to it.
    let CliOutcome::Json {
        result: created, ..
    } = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&[
            "create",
            "--cwd",
            &core.root().display().to_string(),
            "--label",
            "attach-ws",
        ]),
    )
    .await
    else {
        panic!("expected workspace create json");
    };
    let pane_id = created["root_pane"]["pane_id"].as_str().unwrap().to_owned();
    let remote_qualified = format!("bogus-box/{pane_id}");
    let misroute = run_cli(
        ctx.clone(),
        ApiGroup::Terminal,
        s(&["attach", &remote_qualified]),
    )
    .await;
    assert!(matches!(
        misroute,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_TARGET
    ));

    // Control-chars around spaces must be rejected as empty (invalid_argument).
    let blank_ctrl = run_cli(
        ctx.clone(),
        ApiGroup::Terminal,
        s(&["title", "set", "\x07   \x07"]),
    )
    .await;
    assert!(matches!(
        blank_ctrl,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_ARGUMENT
    ));

    let mut remote_ctx = ctx.clone();
    remote_ctx.machine = Some("box".to_owned());
    assert_eq!(
        run_cli(remote_ctx, ApiGroup::Terminal, s(&["title", "clear"]))
            .await
            .exit_code(),
        2
    );

    let CliOutcome::Json {
        result: set_res, ..
    } = run_cli(
        ctx.clone(),
        ApiGroup::Terminal,
        s(&["title", "set", "demo"]),
    )
    .await
    else {
        panic!("expected title set json");
    };
    assert_eq!(set_res["changed"], false);
    assert_eq!(set_res["reason"], "no_foreground_client");

    let CliOutcome::Json {
        result: clr_res, ..
    } = run_cli(ctx, ApiGroup::Terminal, s(&["title", "clear"])).await
    else {
        panic!("expected title clear json");
    };
    assert_eq!(clr_res["changed"], false);
    assert_eq!(clr_res["reason"], "no_foreground_client");
}

#[test]
fn live_ctl_handles_title_notification_and_reload_config() {
    common::run(|| async {
        let mut h = common::Harness::with_config(
            "[ui]\nwindow_title = \"{workspace}\"\n[ui.toast]\ndelivery = \"herdr\"\n[ui.toast.herdr]\nposition = \"bottom-right\"\n",
        )
        .await;
        h.settle().await;
        assert!(h.runner.app.ctl.is_some(), "ctl server must be started");
        let ctx = ctl_ctx(&h);

        // 1. terminal title set (including repeated set) & clear (including repeated clear)
        let set_out = with_live_ctl(
            &mut h,
            run_cli(
                ctx.clone(),
                ApiGroup::Terminal,
                s(&["title", "set", "My Title"]),
            ),
        )
        .await;
        let CliOutcome::Json { result, .. } = set_out else {
            panic!("expected json: {set_out:?}");
        };
        assert_eq!(result["changed"], true);
        assert_eq!(result["reason"], "set");
        let emitted = format!(
            "{}{}",
            h.host_output(),
            String::from_utf8_lossy(&h.runner.app.out)
        );
        assert!(emitted.contains("\x1b]0;My Title\x07"), "got: {emitted:?}");

        let repeat_set = with_live_ctl(
            &mut h,
            run_cli(
                ctx.clone(),
                ApiGroup::Terminal,
                s(&["title", "set", "My Title"]),
            ),
        )
        .await;
        let CliOutcome::Json { result, .. } = repeat_set else {
            panic!("expected json: {repeat_set:?}");
        };
        assert_eq!(result["changed"], true);
        assert_eq!(result["reason"], "set");

        let clr_out = with_live_ctl(
            &mut h,
            run_cli(ctx.clone(), ApiGroup::Terminal, s(&["title", "clear"])),
        )
        .await;
        let CliOutcome::Json { result, .. } = clr_out else {
            panic!("expected json: {clr_out:?}");
        };
        assert_eq!(result["changed"], true);
        assert_eq!(result["reason"], "cleared");

        let repeat_clr = with_live_ctl(
            &mut h,
            run_cli(ctx.clone(), ApiGroup::Terminal, s(&["title", "clear"])),
        )
        .await;
        let CliOutcome::Json { result, .. } = repeat_clr else {
            panic!("expected json: {repeat_clr:?}");
        };
        assert_eq!(result["changed"], true);
        assert_eq!(result["reason"], "cleared");

        // 2a. notification show without --position honors [ui.toast.herdr].position
        let default_pos_out = with_live_ctl(
            &mut h,
            run_cli(
                ctx.clone(),
                ApiGroup::Notification,
                s(&["show", "DefaultPos", "--body", "line1\nline2"]),
            ),
        )
        .await;
        let CliOutcome::Json { result, .. } = default_pos_out else {
            panic!("expected json: {default_pos_out:?}");
        };
        assert_eq!(result["shown"], true);
        let notice = h.runner.app.notice.as_ref().expect("notice set");
        assert_eq!(notice.position, Some(config::ToastPosition::BottomRight));
        assert_eq!(notice.body, "line1 line2");
        h.runner.app.notice = None;
        h.runner.app.notices.queue.clear();

        // 2b. notification show (herdr delivery with explicit position + sound)
        let notif_out = with_live_ctl(
            &mut h,
            run_cli(
                ctx.clone(),
                ApiGroup::Notification,
                s(&[
                    "show",
                    "Build Done",
                    "--body",
                    "All green",
                    "--position",
                    "bottom-left",
                    "--sound",
                    "done",
                ]),
            ),
        )
        .await;
        let CliOutcome::Json { result, .. } = notif_out else {
            panic!("expected json: {notif_out:?}");
        };
        assert_eq!(result["shown"], true);
        assert_eq!(result["reason"], "shown");
        let notice = h.runner.app.notice.as_ref().expect("notice set");
        assert_eq!(notice.title, "Build Done");
        assert_eq!(notice.body, "All green");
        assert_eq!(notice.position, Some(config::ToastPosition::BottomLeft));
        assert_eq!(h.runner.app.notices.sounds.played.len(), 1);

        // 3a. server reload-config with invalid TOML reports clients_reloaded == 0 and failed status
        std::fs::write(&h.config_path, "not_valid_toml = [\n").unwrap();
        let bad_reload = with_live_ctl(
            &mut h,
            run_cli(ctx.clone(), ApiGroup::Server, s(&["reload-config"])),
        )
        .await;
        let CliOutcome::Json { result, .. } = bad_reload else {
            panic!("expected json: {bad_reload:?}");
        };
        assert_eq!(result["clients_reloaded"], 0);
        assert_eq!(result["status"], "failed");
        assert!(!result["diagnostics"].as_array().unwrap().is_empty());

        // 3b. server reload-config updates live App config to sound.enabled = false
        std::fs::write(
            &h.config_path,
            "[ui]\nwindow_title = \"{workspace}\"\n[ui.toast]\ndelivery = \"herdr\"\n[ui.sound]\nenabled = false\n",
        )
        .unwrap();
        let sound_off_reload = with_live_ctl(
            &mut h,
            run_cli(ctx.clone(), ApiGroup::Server, s(&["reload-config"])),
        )
        .await;
        let CliOutcome::Json { result, .. } = sound_off_reload else {
            panic!("expected json: {sound_off_reload:?}");
        };
        assert_eq!(result["clients_reloaded"], 1);
        assert_eq!(result["status"], "applied");
        h.runner.app.notices.sounds.played.clear();
        let silent_out = with_live_ctl(
            &mut h,
            run_cli(
                ctx.clone(),
                ApiGroup::Notification,
                s(&["show", "Silent", "--sound", "done"]),
            ),
        )
        .await;
        let CliOutcome::Json { result, .. } = silent_out else {
            panic!("expected json: {silent_out:?}");
        };
        assert_eq!(result["shown"], true);
        assert!(
            h.runner.app.notices.sounds.played.is_empty(),
            "sound must be gated by ui.sound.enabled"
        );

        // 3c. server reload-config updates live App config to delivery = off
        std::fs::write(
            &h.config_path,
            "[ui]\nwindow_title = \"{workspace}\"\n[ui.toast]\ndelivery = \"off\"\n",
        )
        .unwrap();
        let reload_out = with_live_ctl(
            &mut h,
            run_cli(ctx.clone(), ApiGroup::Server, s(&["reload-config"])),
        )
        .await;
        let CliOutcome::Json { result, .. } = reload_out else {
            panic!("expected json: {reload_out:?}");
        };
        assert_eq!(result["clients_reloaded"], 1);
        assert_eq!(result["status"], "applied");
        assert_eq!(h.runner.app.config.ui.toast.delivery, ToastDelivery::Off);

        // 4. notification show when delivery = off returns disabled and plays no sound
        h.runner.app.notices.sounds.played.clear();
        let disabled_out = with_live_ctl(
            &mut h,
            run_cli(
                ctx,
                ApiGroup::Notification,
                s(&["show", "Quiet", "--sound", "request"]),
            ),
        )
        .await;
        let CliOutcome::Json { result, .. } = disabled_out else {
            panic!("expected json: {disabled_out:?}");
        };
        assert_eq!(result["shown"], false);
        assert_eq!(result["reason"], "disabled");
        assert!(h.runner.app.notices.sounds.played.is_empty());

        let _: &App = &h.runner.app;
    });
}

#[tokio::test]
async fn notification_headless_modes_and_completions() {
    let core = TestCore::start().await;
    let mut ctx = ctx_for(&core);

    ctx.config.ui.toast.delivery = ToastDelivery::Herdr;
    let CliOutcome::Json { result, .. } =
        run_cli(ctx.clone(), ApiGroup::Notification, s(&["show", "hi"])).await
    else {
        panic!("expected json");
    };
    assert_eq!(result["shown"], false);
    assert_eq!(result["reason"], "no_foreground_client");

    ctx.config.ui.toast.delivery = ToastDelivery::Off;
    let CliOutcome::Json { result, .. } =
        run_cli(ctx.clone(), ApiGroup::Notification, s(&["show", "hi"])).await
    else {
        panic!("expected json");
    };
    assert_eq!(result["shown"], false);
    assert_eq!(result["reason"], "disabled");

    ctx.config.ui.toast.delivery = ToastDelivery::System;
    let CliOutcome::Json { result, .. } =
        run_cli(ctx.clone(), ApiGroup::Notification, s(&["show", "hi"])).await
    else {
        panic!("expected json");
    };
    assert_eq!(result["shown"], true);
    assert_eq!(result["reason"], "shown");

    for shell in ["bash", "elvish", "fish", "powershell", "zsh"] {
        let CliOutcome::RawText(script) =
            run_cli(ctx.clone(), ApiGroup::Completion, s(&[shell])).await
        else {
            panic!("expected completion script for {shell}");
        };
        assert!(script.contains("rodeo"), "{shell}");
        assert!(script.contains("machine"), "{shell}");
    }
    assert_eq!(
        run_cli(ctx, ApiGroup::Completion, s(&["tcsh"]))
            .await
            .exit_code(),
        2
    );
}

#[tokio::test]
async fn machine_commands_list_status_validation_and_reserved_toggle() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let CliOutcome::RawText(list_json) =
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["list", "--json"])).await
    else {
        panic!("expected json list");
    };
    let rows: Vec<Value> = serde_json::from_str(&list_json).unwrap();
    assert!(rows.is_empty());

    let CliOutcome::RawText(list_text) =
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["list"])).await
    else {
        panic!("expected text list");
    };
    assert!(list_text.contains("No saved SSH machines."));

    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["status", "missing"]))
            .await
            .exit_code(),
        1
    );
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Machine,
            s(&["rename", "missing", "--label", "x"])
        )
        .await
        .exit_code(),
        1
    );
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["remove", "missing"]))
            .await
            .exit_code(),
        1
    );
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["reconnect", "missing"]))
            .await
            .exit_code(),
        1
    );
    // Validation errors (exit 2) before touching hc.
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Machine,
            s(&["add", "--via", "ssh x"])
        )
        .await
        .exit_code(),
        2
    );
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Machine,
            s(&["add", "--via", "", "--label", "a"])
        )
        .await
        .exit_code(),
        2
    );
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["remove", "--bad"]))
            .await
            .exit_code(),
        2
    );
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["reconnect", "--bad"]))
            .await
            .exit_code(),
        2
    );
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Machine,
            s(&["enable", "box", "--help"])
        )
        .await
        .exit_code(),
        0
    );

    for action in ["enable", "disable"] {
        assert_eq!(
            run_cli(ctx.clone(), ApiGroup::Machine, s(&[action, "--help"]))
                .await
                .exit_code(),
            0
        );
        assert_eq!(
            run_cli(ctx.clone(), ApiGroup::Machine, s(&[action]))
                .await
                .exit_code(),
            2
        );
        let res = run_cli(ctx.clone(), ApiGroup::Machine, s(&[action, "workbox"])).await;
        assert!(matches!(
            res,
            CliOutcome::ApiError { code, .. } if code == err::UNSUPPORTED_OPERATION
        ));
    }

    let mut remote_ctx = ctx;
    remote_ctx.machine = Some("box".to_owned());
    assert_eq!(
        run_cli(remote_ctx, ApiGroup::Machine, s(&["list"]))
            .await
            .exit_code(),
        2
    );
}

#[tokio::test]
async fn double_dash_and_leading_slash_and_headless_reload_config() {
    let core = TestCore::start().await;
    let mut ctx = ctx_for(&core);

    // `--` passes through `-foo` as positional (returns exit 1, not exit 2).
    assert_eq!(
        run_cli(ctx.clone(), ApiGroup::Machine, s(&["status", "--", "-foo"]))
            .await
            .exit_code(),
        1
    );
    assert_eq!(
        run_cli(
            ctx.clone(),
            ApiGroup::Machine,
            s(&["rename", "--label", "bar", "--", "-foo"])
        )
        .await
        .exit_code(),
        1
    );
    let attach_dash = run_cli(
        ctx.clone(),
        ApiGroup::Terminal,
        s(&["attach", "--", "-foo"]),
    )
    .await;
    assert_eq!(attach_dash.exit_code(), 1);
    assert!(matches!(
        attach_dash,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_TARGET
    ));

    // Leading slash target must be rejected as INVALID_TARGET before calling doc.get.
    let leading_slash = run_cli(ctx.clone(), ApiGroup::Terminal, s(&["attach", "/p1"])).await;
    assert!(matches!(
        leading_slash,
        CliOutcome::ApiError { code, .. } if code == err::INVALID_TARGET
    ));

    // Headless server reload-config reports checked / issues with clients_reloaded == 0.
    let cfg_dir = TempDir(std::path::PathBuf::from(format!(
        "/tmp/rcfg-{}",
        std::process::id()
    )));
    let _ = std::fs::remove_dir_all(&cfg_dir.0);
    std::fs::create_dir_all(&cfg_dir.0).unwrap();
    let cfg_path = cfg_dir.0.join("config.toml");
    ctx.paths.config = cfg_path.clone();

    std::fs::write(&cfg_path, "[ui]\nwindow_title = \"{workspace}\"\n").unwrap();
    let CliOutcome::Json { result, .. } =
        run_cli(ctx.clone(), ApiGroup::Server, s(&["reload-config"])).await
    else {
        panic!("expected json");
    };
    assert_eq!(result["clients_reloaded"], 0);
    assert_eq!(result["status"], "checked");

    std::fs::write(&cfg_path, "not_valid_toml = [\n").unwrap();
    let CliOutcome::Json { result, .. } =
        run_cli(ctx, ApiGroup::Server, s(&["reload-config"])).await
    else {
        panic!("expected json");
    };
    assert_eq!(result["clients_reloaded"], 0);
    assert_eq!(result["status"], "issues");
    assert!(!result["diagnostics"].as_array().unwrap().is_empty());
}

#[test]
fn live_title_clear_disabled_and_unsupported_terminal_notification() {
    common::run(|| async {
        let mut h = common::Harness::with_config(
            "[ui]\nwindow_title = \"\"\n[ui.toast]\ndelivery = \"terminal\"\n",
        )
        .await;
        h.settle().await;
        let mut ctx = ctl_ctx(&h);
        // Ensure env does not advertise OSC 9/99 terminal support.
        h.runner.app.env.remove("TERM_PROGRAM");
        h.runner.app.env.remove("KITTY_WINDOW_ID");
        h.runner.app.env.set("TERM", "dumb");
        ctx.env.remove("TERM_PROGRAM");
        ctx.env.remove("KITTY_WINDOW_ID");
        ctx.env.set("TERM", "dumb");

        // Clearing title with no prior override and disabled window_title must not emit OSC 0.
        h.runner.app.out.clear();
        let clr_noop = with_live_ctl(
            &mut h,
            run_cli(ctx.clone(), ApiGroup::Terminal, s(&["title", "clear"])),
        )
        .await;
        let CliOutcome::Json { result, .. } = clr_noop else {
            panic!("expected json: {clr_noop:?}");
        };
        assert_eq!(result["changed"], true);
        let out_after_noop = String::from_utf8_lossy(&h.runner.app.out).into_owned();
        assert!(
            !out_after_noop.contains("\x1b]0;\x07"),
            "unexpected OSC 0 clear: {out_after_noop:?}"
        );

        // After setting a title override, clear must emit OSC 0 reset.
        let _ = with_live_ctl(
            &mut h,
            run_cli(
                ctx.clone(),
                ApiGroup::Terminal,
                s(&["title", "set", "Temp"]),
            ),
        )
        .await;
        h.runner.app.out.clear();
        let _ = with_live_ctl(
            &mut h,
            run_cli(ctx.clone(), ApiGroup::Terminal, s(&["title", "clear"])),
        )
        .await;
        let emitted = format!(
            "{}{}",
            h.host_output(),
            String::from_utf8_lossy(&h.runner.app.out)
        );
        assert!(
            emitted.contains("\x1b]0;\x07"),
            "expected OSC 0 reset after override clear, got: {emitted:?}"
        );

        // notification show with delivery=terminal on unsupported terminal reports unsupported_terminal and plays no sound.
        h.runner.app.notices.sounds.played.clear();
        let notif_out = with_live_ctl(
            &mut h,
            run_cli(
                ctx,
                ApiGroup::Notification,
                s(&["show", "Ping", "--sound", "done"]),
            ),
        )
        .await;
        let CliOutcome::Json { result, .. } = notif_out else {
            panic!("expected json: {notif_out:?}");
        };
        assert_eq!(result["shown"], false);
        assert_eq!(result["reason"], "unsupported_terminal");
        assert!(h.runner.app.notices.sounds.played.is_empty());
    });
}

#[test]
fn default_view_snapshot_layout_is_not_degenerate() {
    use doc::{Document, Node, Tab};
    use rodeo::api::backend::default_view_snapshot;
    use rodeo::api::hc_ops::build_layout_snapshot;

    let mut doc = Document::default();
    doc.new_space(
        "sp1",
        "remote",
        "/tmp",
        Tab::new("tb1", "1", Node::terminal("p1", "t1")),
    )
    .unwrap();
    let space = doc.space("sp1").unwrap();
    let tab = space.tab("tb1").unwrap();
    let snap = build_layout_snapshot(
        &config::Config::default(),
        &default_view_snapshot(),
        space,
        tab,
    );
    assert_eq!(snap.area.width, 120);
    assert_eq!(snap.area.height, 40);
    assert_eq!(snap.panes.len(), 1);
}
