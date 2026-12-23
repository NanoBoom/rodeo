use std::fmt::Write as _;
use std::path::PathBuf;

use serde::Serialize;

use crate::api::ctl::CtlClient;
use crate::api::hc_ops::{ApiErr, resolve_machine};
use crate::api::{CliContext, CliOutcome, err};

const HELP: &str = "usage:
  rodeo status [--json]
  rodeo status server [--json]
  rodeo status client [--json]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Full,
    Server,
    Client,
}

#[derive(Debug, Serialize)]
struct ClientStatus {
    version: &'static str,
    binary: String,
    session: String,
    config: String,
    tui_connected: bool,
    ctl_socket: Option<String>,
}

#[derive(Debug, Serialize)]
struct ServerStatusJson {
    status: &'static str,
    running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uptime_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    socket: String,
    session: String,
}

#[derive(Debug, Serialize)]
struct FullStatus {
    client: ClientStatus,
    server: ServerStatusJson,
}

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let (scope, json) = match parse_args(args) {
        Ok(Some(parsed)) => parsed,
        Ok(None) => return CliOutcome::Help(HELP.to_owned()),
        Err(out) => return out,
    };
    if ctx.machine.is_some() && scope != Scope::Server {
        return CliOutcome::UsageError(
            "--machine with status is only supported for `rodeo status server`".into(),
        );
    }
    match scope {
        Scope::Client => {
            let client = build_client_status(ctx).await;
            if json {
                CliOutcome::RawText(format!(
                    "{}\n",
                    serde_json::to_string(&client).unwrap_or_default()
                ))
            } else {
                CliOutcome::RawText(format_client(&client, ""))
            }
        }
        Scope::Server => match build_server_status(ctx).await {
            Ok(server) => {
                if json {
                    CliOutcome::RawText(format!(
                        "{}\n",
                        serde_json::to_string(&server).unwrap_or_default()
                    ))
                } else {
                    CliOutcome::RawText(format_server(&server, ""))
                }
            }
            Err(e) if json => e.into_outcome("cli:status:server"),
            Err(e) => CliOutcome::Failure {
                stdout: None,
                stderr: Some(format!("rodeo: {}\n", e.message)),
            },
        },
        Scope::Full => {
            let client = build_client_status(ctx).await;
            let server = match build_server_status(ctx).await {
                Ok(s) => s,
                Err(e) if json => return e.into_outcome("cli:status"),
                Err(e) => {
                    return CliOutcome::Failure {
                        stdout: None,
                        stderr: Some(format!("rodeo: {}\n", e.message)),
                    };
                }
            };
            if json {
                let full = FullStatus { client, server };
                CliOutcome::RawText(format!(
                    "{}\n",
                    serde_json::to_string(&full).unwrap_or_default()
                ))
            } else {
                let mut out = String::from("client:\n");
                out.push_str(&format_client(&client, "  "));
                out.push_str("\nserver:\n");
                out.push_str(&format_server(&server, "  "));
                CliOutcome::RawText(out)
            }
        }
    }
}

fn parse_args(args: &[String]) -> Result<Option<(Scope, bool)>, CliOutcome> {
    match args.first().map(String::as_str) {
        None => Ok(Some((Scope::Full, false))),
        Some("help" | "--help" | "-h") if args.len() == 1 => Ok(None),
        Some("--json") if args.len() == 1 => Ok(Some((Scope::Full, true))),
        Some("server") => {
            parse_scope_flag(&args[1..], Scope::Server, "rodeo status server [--json]")
        }
        Some("client") => {
            parse_scope_flag(&args[1..], Scope::Client, "rodeo status client [--json]")
        }
        Some(_) => Err(CliOutcome::UsageError(HELP.to_owned())),
    }
}

fn parse_scope_flag(
    rest: &[String],
    scope: Scope,
    usage: &str,
) -> Result<Option<(Scope, bool)>, CliOutcome> {
    match rest {
        [] => Ok(Some((scope, false))),
        [flag] if flag == "--json" => Ok(Some((scope, true))),
        [flag] if matches!(flag.as_str(), "help" | "--help" | "-h") => Ok(None),
        _ => Err(CliOutcome::UsageError(format!("usage: {usage}"))),
    }
}

async fn build_client_status(ctx: &CliContext) -> ClientStatus {
    let ctl = CtlClient::connect(ctx).await;
    let binary = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("unknown ({e})"));
    ClientStatus {
        version: env!("CARGO_PKG_VERSION"),
        binary,
        session: ctx.session.clone(),
        config: ctx.paths.config.display().to_string(),
        tui_connected: ctl.is_some(),
        ctl_socket: ctl.map(|c| c.socket().display().to_string()),
    }
}

/// Connect to an already-running hc daemon without ever starting one.
async fn probe_hc(ctx: &CliContext) -> Result<(hc::Paths, PathBuf, Option<hc::Client>), ApiErr> {
    let paths = hc::Paths::resolve(&ctx.env)
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("cannot resolve hc paths: {e}")))?;
    if let Ok(client) = hc::Client::connect_unix(&paths.socket).await {
        let sock = paths.socket.clone();
        return Ok((paths, sock, Some(client)));
    }
    if let Some(actual) = paths.listening_at()
        && actual != paths.socket
        && let Ok(client) = hc::Client::connect_unix(&actual).await
    {
        return Ok((paths, actual, Some(client)));
    }
    let sock = paths.socket.clone();
    Ok((paths, sock, None))
}

async fn build_server_status(ctx: &CliContext) -> Result<ServerStatusJson, ApiErr> {
    let (paths, connected_socket, maybe_client) = probe_hc(ctx).await?;
    if let Some(selector) = &ctx.machine {
        let Some(client) = maybe_client else {
            return Err(ApiErr::new(
                err::MACHINE_UNAVAILABLE,
                format!("local hc is not running; cannot inspect machine '{selector}'"),
            ));
        };
        let machines = client
            .machines()
            .await
            .map_err(|e| ApiErr::new(err::MACHINE_UNAVAILABLE, e.to_string()))?;
        let m = resolve_machine(&machines, selector)
            .map_err(|msg| ApiErr::new(err::MACHINE_UNAVAILABLE, msg))?;
        let running = m.is_connected();
        return Ok(ServerStatusJson {
            status: if running { "running" } else { "not_running" },
            running,
            version: (!m.version.is_empty()).then(|| m.version.clone()),
            pid: None,
            uptime_ms: None,
            live: None,
            finished: None,
            machine: Some(m.name.clone()),
            target: Some(m.target.clone()),
            host: (!m.host.is_empty()).then(|| m.host.clone()),
            state: Some(m.state.clone()),
            why: m.why.clone(),
            socket: m.target.clone(),
            session: m.session.clone().unwrap_or_else(|| "default".to_owned()),
        });
    }

    let Some(client) = maybe_client else {
        return Ok(ServerStatusJson {
            status: "not_running",
            running: false,
            version: None,
            pid: None,
            uptime_ms: None,
            live: None,
            finished: None,
            machine: None,
            target: None,
            host: None,
            state: None,
            why: None,
            socket: connected_socket.display().to_string(),
            session: paths.session,
        });
    };
    let status = client
        .status()
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("server.status failed: {e}")))?;
    Ok(ServerStatusJson {
        status: "running",
        running: true,
        version: (!status.version.is_empty()).then_some(status.version),
        pid: Some(status.pid),
        uptime_ms: Some(status.uptime_ms),
        live: Some(status.live),
        finished: Some(status.finished),
        machine: None,
        target: None,
        host: None,
        state: None,
        why: None,
        socket: connected_socket.display().to_string(),
        session: paths.session,
    })
}

fn format_client(client: &ClientStatus, indent: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{indent}version: {}", client.version);
    let _ = writeln!(out, "{indent}session: {}", client.session);
    let _ = writeln!(out, "{indent}config: {}", client.config);
    let _ = writeln!(out, "{indent}binary: {}", client.binary);
    let _ = writeln!(
        out,
        "{indent}tui_connected: {}",
        if client.tui_connected { "yes" } else { "no" }
    );
    if let Some(sock) = &client.ctl_socket {
        let _ = writeln!(out, "{indent}ctl_socket: {sock}");
    }
    out
}

fn format_server(server: &ServerStatusJson, indent: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{indent}status: {}", server.status);
    if let Some(machine) = &server.machine {
        let _ = writeln!(out, "{indent}machine: {machine}");
    }
    if let Some(state) = &server.state {
        let _ = writeln!(out, "{indent}state: {state}");
    }
    if let Some(why) = &server.why {
        let _ = writeln!(out, "{indent}why: {why}");
    }
    if let Some(version) = &server.version {
        let _ = writeln!(out, "{indent}version: {version}");
    }
    if let Some(pid) = server.pid {
        let _ = writeln!(out, "{indent}pid: {pid}");
    }
    if let Some(uptime_ms) = server.uptime_ms {
        let _ = writeln!(out, "{indent}uptime_ms: {uptime_ms}");
    }
    if let Some(live) = server.live {
        let _ = writeln!(out, "{indent}live: {live}");
    }
    if let Some(finished) = server.finished {
        let _ = writeln!(out, "{indent}finished: {finished}");
    }
    let _ = writeln!(out, "{indent}session: {}", server.session);
    if server.machine.is_some() {
        if let Some(target) = &server.target {
            let _ = writeln!(out, "{indent}target: {target}");
        }
        if let Some(host) = &server.host {
            let _ = writeln!(out, "{indent}host: {host}");
        }
    } else {
        let _ = writeln!(out, "{indent}socket: {}", server.socket);
    }
    out
}
