use serde_json::json;

use crate::api::ctl::CtlClient;
use crate::api::{CliContext, CliOutcome};

const HELP: &str = "usage:
  rodeo server stop
  rodeo server reload-config";

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    if ctx.machine.is_some() {
        return CliOutcome::UsageError("server commands cannot be used with --machine".into());
    }
    match sub.as_str() {
        "stop" => stop(ctx, rest).await,
        "reload-config" => reload_config(ctx, rest).await,
        other => CliOutcome::UsageError(format!("unknown server subcommand: {other}\n\n{HELP}")),
    }
}

async fn stop(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if !rest.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", rest[0]));
    }
    let Some(bin) = hc::find_hc(&ctx.env).await else {
        return CliOutcome::Failure {
            stdout: None,
            stderr: Some(format!("rodeo: {}\n", hc::HcError::NoBinary)),
        };
    };
    let output = match ctx
        .env
        .command(&bin)
        .args(["server", "stop"])
        .output()
        .await
    {
        Ok(out) => out,
        Err(error) => {
            return CliOutcome::Failure {
                stdout: None,
                stderr: Some(format!("rodeo: failed to run hc server stop: {error}\n")),
            };
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        if stdout.is_empty() {
            CliOutcome::Silent
        } else {
            CliOutcome::RawText(stdout)
        }
    } else {
        CliOutcome::Failure {
            stdout: (!stdout.is_empty()).then_some(stdout),
            stderr: Some(if stderr.is_empty() {
                format!("rodeo: hc server stop failed ({})\n", output.status)
            } else {
                stderr
            }),
        }
    }
}

fn worst_status(current: &'static str, next: &str) -> &'static str {
    match (current, next) {
        ("failed", _) | (_, "failed") => "failed",
        ("partial", _) | (_, "partial") => "partial",
        _ => "applied",
    }
}

async fn reload_config(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:server:reload-config";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if !rest.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", rest[0]));
    }
    let clients = CtlClient::connect_all(ctx).await;
    if clients.is_empty() {
        let (status, diagnostics) = match config::check(&ctx.paths.config) {
            Ok(()) => ("checked", Vec::new()),
            Err(diags) => ("issues", diags),
        };
        return CliOutcome::ok_json(
            id,
            json!({
                "type": "server_reload_config",
                "clients_reloaded": 0,
                "status": status,
                "diagnostics": diagnostics,
            }),
        );
    }
    let mut reloaded = 0usize;
    let mut status = "applied";
    let mut diagnostics = Vec::new();
    let mut seen_diags = std::collections::HashSet::new();
    for ctl in clients {
        match ctl.reload_config().await {
            Ok((client_status, diags)) => {
                if client_status != "failed" {
                    reloaded += 1;
                }
                status = worst_status(status, &client_status);
                for d in diags {
                    if seen_diags.insert(d.clone()) {
                        diagnostics.push(d);
                    }
                }
            }
            Err(err) => {
                status = worst_status(status, "failed");
                if seen_diags.insert(err.clone()) {
                    diagnostics.push(err);
                }
            }
        }
    }
    CliOutcome::ok_json(
        id,
        json!({
            "type": "server_reload_config",
            "clients_reloaded": reloaded,
            "status": status,
            "diagnostics": diagnostics,
        }),
    )
}
