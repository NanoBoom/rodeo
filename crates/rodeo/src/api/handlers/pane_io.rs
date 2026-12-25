use std::time::{Duration, Instant};

use hc::{AttachOptions, Output};
use regex::Regex;
use serde_json::json;

use super::pane::HELP;
use crate::api::backend::ViewBackend;
use crate::api::hc_ops::{
    ApiErr, ReadRequest, canonical_id, connect_hc, hc_address, load_doc, read_pane_snapshot,
    write_pane_input,
};
use crate::api::keys;
use crate::api::metadata::{
    self, AgentHookLabel, AgentSessionLabel, LABEL_AGENT_HOOK, LABEL_AGENT_NAME,
    LABEL_AGENT_SESSION, PaneMetaPatch, now_ms,
};
use crate::api::schema::AgentSessionRefKind;
use crate::api::{
    ArgCursor, ArgItem, CliContext, CliOutcome, CtlReadFormat, CtlReadSource, PaneInput, err,
};

pub async fn handle(ctx: &CliContext, sub: &str, rest: &[String]) -> CliOutcome {
    match sub {
        "read" => read(ctx, rest).await,
        "send-text" => send_text(ctx, rest).await,
        "send-keys" => send_keys(ctx, rest).await,
        "run" => run_cmd(ctx, rest).await,
        "wait-output" => wait_output(ctx, rest).await,
        "report-agent" => report_agent(ctx, rest).await,
        "report-agent-session" => report_agent_session(ctx, rest).await,
        "release-agent" => release_agent(ctx, rest).await,
        "report-metadata" => report_metadata(ctx, rest).await,
        _ => CliOutcome::UsageError(HELP.to_owned()),
    }
}

pub fn parse_read_source(raw: &str) -> Option<CtlReadSource> {
    match raw {
        "visible" => Some(CtlReadSource::Visible),
        "recent" => Some(CtlReadSource::Recent),
        "recent-unwrapped" => Some(CtlReadSource::RecentUnwrapped),
        "detection" => Some(CtlReadSource::Detection),
        _ => None,
    }
}

pub fn parse_read_format(raw: &str) -> Option<CtlReadFormat> {
    match raw {
        "text" => Some(CtlReadFormat::Text),
        "ansi" => Some(CtlReadFormat::Ansi),
        _ => None,
    }
}

async fn resolve_terminal(
    client: &hc::Client,
    ctx: &CliContext,
    raw_pane: &str,
) -> Result<(String, String), ApiErr> {
    let pane_id = canonical_id(raw_pane, ctx.machine.as_deref())?;
    let (doc, _) = load_doc(client, ctx.machine.as_deref()).await?;
    let loc = doc
        .pane(&pane_id)
        .ok_or_else(|| ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{pane_id}' not found")))?;
    let addr = loc.node.address().ok_or_else(|| {
        ApiErr::new(
            err::INVALID_TARGET,
            format!("pane '{pane_id}' has no terminal"),
        )
    })?;
    Ok((pane_id, addr.to_owned()))
}

pub async fn read(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:read";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    let Some((raw_pane, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!("pane read requires <pane_id>\n\n{HELP}"));
    };
    let (source, lines, format) = match parse_read_flags(flags, HELP) {
        Ok(r) => r,
        Err(out) => return out,
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (pane_id, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    execute_read(
        id, &client, &backend, ctx, &pane_id, &doc_addr, source, lines, format,
    )
    .await
}

pub(super) fn parse_read_flags(
    flags: &[String],
    help: &str,
) -> Result<(CtlReadSource, Option<usize>, CtlReadFormat), CliOutcome> {
    let mut source = CtlReadSource::Recent;
    let mut lines: Option<usize> = None;
    let mut format = CtlReadFormat::Text;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return Err(CliOutcome::Help(help.to_owned())),
            ArgItem::Flag {
                name: "--source",
                inline,
            } => {
                let val = cursor.take_value("--source", inline)?;
                match parse_read_source(val) {
                    Some(s) => source = s,
                    None => {
                        return Err(CliOutcome::UsageError(format!("invalid --source '{val}'")));
                    }
                }
            }
            ArgItem::Flag {
                name: "--lines",
                inline,
            } => {
                let val = cursor.take_value("--lines", inline)?;
                match val.parse::<usize>() {
                    Ok(n) => lines = Some(n),
                    Err(_) => {
                        return Err(CliOutcome::UsageError(format!("invalid --lines '{val}'")));
                    }
                }
            }
            ArgItem::Flag {
                name: "--format",
                inline,
            } => {
                let val = cursor.take_value("--format", inline)?;
                match parse_read_format(val) {
                    Some(f) => format = f,
                    None => {
                        return Err(CliOutcome::UsageError(format!("invalid --format '{val}'")));
                    }
                }
            }
            ArgItem::Flag {
                name: name @ ("--ansi" | "--raw"),
                inline,
            } => {
                ArgCursor::expect_no_value(name, inline)?;
                format = CtlReadFormat::Ansi;
            }
            ArgItem::Flag { name, .. } => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument: {name}\n\n{help}"
                )));
            }
            ArgItem::Positional(other) => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument: {other}\n\n{help}"
                )));
            }
            ArgItem::Separator => {
                return Err(CliOutcome::UsageError(format!("unexpected '--'\n\n{help}")));
            }
        }
    }
    if matches!(source, CtlReadSource::Detection) {
        format = CtlReadFormat::Text;
    }
    if matches!(
        source,
        CtlReadSource::Recent | CtlReadSource::RecentUnwrapped
    ) && lines.is_none()
    {
        lines = Some(vt::DEFAULT_RECENT_LINES);
    }
    Ok((source, lines, format))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_read(
    id: &str,
    client: &hc::Client,
    backend: &ViewBackend,
    ctx: &CliContext,
    pane_id: &str,
    doc_addr: &str,
    source: CtlReadSource,
    lines: Option<usize>,
    format: CtlReadFormat,
) -> CliOutcome {
    match read_pane_snapshot(
        client,
        backend,
        ctx,
        &ReadRequest {
            pane_id,
            doc_addr,
            source,
            lines,
            format,
        },
    )
    .await
    {
        Ok(snap) => CliOutcome::RawText(snap.text),
        Err(e) => e.into_outcome(id),
    }
}

async fn send_text(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:send-text";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() < 2 {
        return CliOutcome::UsageError(format!(
            "pane send-text requires <pane_id> <text>\n\n{HELP}"
        ));
    }
    let raw_pane = &rest[0];
    let text = rest[1..].join(" ");
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (pane_id, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    match write_pane_input(
        &client,
        &backend,
        ctx,
        &pane_id,
        &doc_addr,
        PaneInput::RawText { text },
    )
    .await
    {
        Ok(()) => CliOutcome::Silent,
        Err(e) => e.into_outcome(id),
    }
}

pub async fn send_keys(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:send-keys";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() < 2 {
        return CliOutcome::UsageError(format!(
            "pane send-keys requires <pane_id> <key> [key ...]\n\n{HELP}"
        ));
    }
    let raw_pane = &rest[0];
    let key_specs = rest[1..].to_vec();
    // Atomic pre-validation before touching any terminal.
    if let Err(msg) = keys::parse_keys(&key_specs) {
        return ApiErr::new(err::INVALID_KEY, msg).into_outcome(id);
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (pane_id, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    execute_send_keys(id, &client, &backend, ctx, &pane_id, &doc_addr, key_specs).await
}

pub(super) async fn execute_send_keys(
    id: &str,
    client: &hc::Client,
    backend: &ViewBackend,
    ctx: &CliContext,
    pane_id: &str,
    doc_addr: &str,
    key_specs: Vec<String>,
) -> CliOutcome {
    if let Err(msg) = keys::parse_keys(&key_specs) {
        return ApiErr::new(err::INVALID_KEY, msg).into_outcome(id);
    }
    match write_pane_input(
        client,
        backend,
        ctx,
        pane_id,
        doc_addr,
        PaneInput::Keys { keys: key_specs },
    )
    .await
    {
        Ok(()) => CliOutcome::Silent,
        Err(e) => e.into_outcome(id),
    }
}

async fn run_cmd(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:run";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() < 2 {
        return CliOutcome::UsageError(format!("pane run requires <pane_id> <command>\n\n{HELP}"));
    }
    let raw_pane = &rest[0];
    let command = rest[1..].join(" ");
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (pane_id, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    match write_pane_input(
        &client,
        &backend,
        ctx,
        &pane_id,
        &doc_addr,
        PaneInput::Paste {
            text: command,
            submit_enter: true,
        },
    )
    .await
    {
        Ok(()) => CliOutcome::Silent,
        Err(e) => e.into_outcome(id),
    }
}

async fn wait_output(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:wait-output";
    let Some((raw_pane, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "pane wait-output requires <pane_id> (--match TEXT | --regex PATTERN)\n\n{HELP}"
        ));
    };
    let mut match_text = None;
    let mut regex_pat = None;
    let mut source = CtlReadSource::Recent;
    let mut lines: Option<usize> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut raw_fmt = false;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--match",
                inline,
            } => match cursor.take_value("--match", inline) {
                Ok(v) => match_text = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--regex",
                inline,
            } => match cursor.take_value("--regex", inline) {
                Ok(v) => regex_pat = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--source",
                inline,
            } => {
                let v = match cursor.take_value("--source", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v {
                    "visible" => source = CtlReadSource::Visible,
                    "recent" => source = CtlReadSource::Recent,
                    "recent-unwrapped" => source = CtlReadSource::RecentUnwrapped,
                    "detection" => {
                        return CliOutcome::UsageError(
                            "detection is not supported as a wait-output source".into(),
                        );
                    }
                    _ => return CliOutcome::UsageError(format!("invalid --source '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--lines",
                inline,
            } => {
                let v = match cursor.take_value("--lines", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<usize>() {
                    Ok(n) => lines = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --lines '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--timeout",
                inline,
            } => {
                let v = match cursor.take_value("--timeout", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<u64>() {
                    Ok(n) => timeout_ms = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --timeout '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--raw",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--raw", inline) {
                    return out;
                }
                raw_fmt = true;
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!("unknown argument: {other}\n\n{HELP}"));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--'\n\n{HELP}"));
            }
        }
    }
    if match_text.is_some() == regex_pat.is_some() {
        return CliOutcome::UsageError("specify exactly one of --match or --regex".into());
    }
    let compiled_regex = match regex_pat {
        Some(pat) => match Regex::new(&pat) {
            Ok(re) => Some(re),
            Err(e) => return CliOutcome::UsageError(format!("invalid --regex '{pat}': {e}")),
        },
        None => None,
    };

    // Under wait-output, both `recent` and `recent-unwrapped` search unwrapped lines.
    let search_source = match source {
        CtlReadSource::Visible => CtlReadSource::Visible,
        CtlReadSource::Recent | CtlReadSource::RecentUnwrapped | CtlReadSource::Detection => {
            CtlReadSource::RecentUnwrapped
        }
    };
    let search_lines = if matches!(search_source, CtlReadSource::RecentUnwrapped) {
        Some(lines.unwrap_or(vt::DEFAULT_RECENT_LINES))
    } else {
        lines
    };
    let read_format = if raw_fmt {
        CtlReadFormat::Ansi
    } else {
        CtlReadFormat::Text
    };

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (pane_id, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());
    let find_line = |text: &str| -> Option<String> {
        text.lines()
            .find(|line| {
                if let Some(needle) = &match_text {
                    line.contains(needle.as_str())
                } else if let Some(re) = &compiled_regex {
                    re.is_match(line)
                } else {
                    false
                }
            })
            .map(str::to_owned)
    };

    // Check immediate snapshot first.
    let backend = ViewBackend::connect(ctx).await;
    if let Ok(snap) = read_pane_snapshot(
        &client,
        &backend,
        ctx,
        &ReadRequest {
            pane_id: &pane_id,
            doc_addr: &doc_addr,
            source: search_source,
            lines: search_lines,
            format: read_format,
        },
    )
    .await
        && let Some(line) = find_line(&snap.text)
    {
        let rev = client.get(&hc_addr).await.map_or(0, |t| t.turn);
        return CliOutcome::ok_json(
            id,
            json!({
                "type": "output_matched",
                "pane_id": pane_id,
                "revision": rev,
                "matched_line": line,
                "read": snap.text,
            }),
        );
    }

    // Stream observe:true attach directly in CLI process.
    let term_record = match client.get(&hc_addr).await {
        Ok(t) => t,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let cols = term_record.cols.max(2);
    let rows = term_record.rows.max(1);
    let mut opts = AttachOptions::new(&hc_addr, cols, rows);
    opts.observe = true;
    opts.history = search_lines.unwrap_or(vt::DEFAULT_RECENT_LINES).max(200);
    let attached = match client.attach(&opts).await {
        Ok(a) => a,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let (mut reader, writer) = attached.split();
    let mut vt_term = match vt::Terminal::new(cols, rows, vt::Options::default()) {
        Ok(t) => t,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    loop {
        let next = if let Some(dl) = deadline {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                let _ = writer.close();
                return ApiErr::new(err::TIMEOUT, "wait-output timed out").into_outcome(id);
            }
            if let Ok(item) = tokio::time::timeout(rem, reader.next()).await {
                item
            } else {
                let _ = writer.close();
                return ApiErr::new(err::TIMEOUT, "wait-output timed out").into_outcome(id);
            }
        } else {
            reader.next().await
        };
        match next {
            Some(Output::Bytes(bytes)) => {
                vt_term.feed(&bytes);
                let snap =
                    vt_term.read_snapshot(search_source.to_vt(), search_lines, read_format.to_vt());
                if let Some(line) = find_line(&snap.text) {
                    let _ = writer.close();
                    let rev = client
                        .get(&hc_addr)
                        .await
                        .map_or(term_record.turn, |t| t.turn);
                    return CliOutcome::ok_json(
                        id,
                        json!({
                            "type": "output_matched",
                            "pane_id": pane_id,
                            "revision": rev,
                            "matched_line": line,
                            "read": snap.text,
                        }),
                    );
                }
            }
            Some(Output::Resize { cols: c, rows: r }) => {
                let _ = vt_term.resize(c.max(2), r.max(1), (8, 16));
            }
            Some(Output::Closed(_)) | None => {
                let _ = writer.close();
                return ApiErr::new(err::TIMEOUT, "terminal closed before output matched")
                    .into_outcome(id);
            }
        }
    }
}

fn split_resume_argv(flags: &[String]) -> (&[String], Vec<String>) {
    if let Some(pos) = flags.iter().position(|f| f == "--") {
        (&flags[..pos], flags[pos + 1..].to_vec())
    } else {
        (flags, Vec::new())
    }
}

async fn report_agent(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:report-agent";
    let Some((raw_pane, flags_all)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "pane report-agent requires <pane_id> --source ID --agent LABEL --state STATE\n\n{HELP}"
        ));
    };
    let (flags, resume_argv) = split_resume_argv(flags_all);
    let mut source = None;
    let mut agent = None;
    let mut state = None;
    let mut message = None;
    let mut seq = None;
    let mut session_id = None;
    let mut session_path = None;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--source",
                inline,
            } => match cursor.take_value("--source", inline) {
                Ok(v) => source = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--agent",
                inline,
            } => match cursor.take_value("--agent", inline) {
                Ok(v) => agent = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--state",
                inline,
            } => match cursor.take_value("--state", inline) {
                Ok(v) => state = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--message",
                inline,
            } => match cursor.take_value("--message", inline) {
                Ok(v) => message = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--seq",
                inline,
            } => {
                let v = match cursor.take_value("--seq", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<u64>() {
                    Ok(n) => seq = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --seq '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--agent-session-id",
                inline,
            } => match cursor.take_value("--agent-session-id", inline) {
                Ok(v) => session_id = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--agent-session-path",
                inline,
            } => match cursor.take_value("--agent-session-path", inline) {
                Ok(v) => session_path = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!("unknown argument: {other}\n\n{HELP}"));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--'\n\n{HELP}"));
            }
        }
    }
    let (Some(source), Some(agent), Some(state)) = (source, agent, state) else {
        return CliOutcome::UsageError("--source, --agent, and --state are required".into());
    };
    if !matches!(state.as_str(), "idle" | "working" | "blocked" | "unknown") {
        return CliOutcome::UsageError(format!(
            "invalid --state '{state}': expected idle|working|blocked|unknown"
        ));
    }
    if session_id.is_some() && session_path.is_some() {
        return CliOutcome::UsageError(
            "--agent-session-id and --agent-session-path are mutually exclusive".into(),
        );
    }
    if let Err(e) = metadata::validate_source_id(&source) {
        return ApiErr::new(e.code, e.message).into_outcome(id);
    }
    if let Err(e) = metadata::validate_resume_argv(&resume_argv) {
        return ApiErr::new(e.code, e.message).into_outcome(id);
    }

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (_, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());
    let term = match client.get(&hc_addr).await {
        Ok(t) => t,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    if let Some(existing) = metadata::parse_agent_hook(&term)
        && existing.source == source
        && let (Some(new_seq), Some(old_seq)) = (seq, existing.seq)
        && new_seq <= old_seq
    {
        return CliOutcome::Silent;
    }
    let hook = AgentHookLabel {
        source: source.clone(),
        agent: agent.clone(),
        state,
        message: message.and_then(|m| metadata::normalize_text(&m)),
        seq,
        updated_ms: now_ms(),
        owner_pid: term.foreground.as_ref().map(|f| f.pid),
    };
    let mut updates = vec![(
        LABEL_AGENT_HOOK.to_owned(),
        serde_json::to_string(&hook).unwrap(),
    )];
    if session_id.is_some() || session_path.is_some() || !resume_argv.is_empty() {
        let (kind, value) = match (session_id, session_path) {
            (Some(v), None) => (AgentSessionRefKind::Id, v),
            (None, Some(v)) => (AgentSessionRefKind::Path, v),
            _ => (AgentSessionRefKind::Id, String::new()),
        };
        let sess = AgentSessionLabel {
            source,
            agent,
            kind,
            value,
            session_start_source: None,
            resume_argv,
            seq,
        };
        updates.push((
            LABEL_AGENT_SESSION.to_owned(),
            serde_json::to_string(&sess).unwrap(),
        ));
    }
    if let Err(e) = client.label(&hc_addr, updates).await {
        return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
    }
    CliOutcome::Silent
}

async fn report_agent_session(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:report-agent-session";
    let Some((raw_pane, flags_all)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "pane report-agent-session requires <pane_id> --source ID --agent LABEL\n\n{HELP}"
        ));
    };
    let (flags, resume_argv) = split_resume_argv(flags_all);
    let mut source = None;
    let mut agent = None;
    let mut seq = None;
    let mut session_id = None;
    let mut session_path = None;
    let mut start_source = None;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--source",
                inline,
            } => match cursor.take_value("--source", inline) {
                Ok(v) => source = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--agent",
                inline,
            } => match cursor.take_value("--agent", inline) {
                Ok(v) => agent = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--seq",
                inline,
            } => {
                let v = match cursor.take_value("--seq", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<u64>() {
                    Ok(n) => seq = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --seq '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--agent-session-id",
                inline,
            } => match cursor.take_value("--agent-session-id", inline) {
                Ok(v) => session_id = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--agent-session-path",
                inline,
            } => match cursor.take_value("--agent-session-path", inline) {
                Ok(v) => session_path = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--session-start-source",
                inline,
            } => match cursor.take_value("--session-start-source", inline) {
                Ok(v) => start_source = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!("unknown argument: {other}\n\n{HELP}"));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--'\n\n{HELP}"));
            }
        }
    }
    let (Some(source), Some(agent)) = (source, agent) else {
        return CliOutcome::UsageError("--source and --agent are required".into());
    };
    if session_id.is_some() && session_path.is_some() {
        return CliOutcome::UsageError(
            "--agent-session-id and --agent-session-path are mutually exclusive".into(),
        );
    }
    if let Err(e) = metadata::validate_source_id(&source) {
        return ApiErr::new(e.code, e.message).into_outcome(id);
    }
    if let Err(e) = metadata::validate_resume_argv(&resume_argv) {
        return ApiErr::new(e.code, e.message).into_outcome(id);
    }

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (_, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());
    let term = match client.get(&hc_addr).await {
        Ok(t) => t,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    if let Some(existing) = metadata::parse_agent_session(&term)
        && existing.source == source
        && let (Some(new_seq), Some(old_seq)) = (seq, existing.seq)
        && new_seq <= old_seq
    {
        return CliOutcome::Silent;
    }
    let (kind, value) = match (session_id, session_path) {
        (Some(v), None) => (AgentSessionRefKind::Id, v),
        (None, Some(v)) => (AgentSessionRefKind::Path, v),
        _ => (AgentSessionRefKind::Id, String::new()),
    };
    let sess = AgentSessionLabel {
        source,
        agent,
        kind,
        value,
        session_start_source: start_source,
        resume_argv,
        seq,
    };
    if let Err(e) = client
        .label(
            &hc_addr,
            [(LABEL_AGENT_SESSION, serde_json::to_string(&sess).unwrap())],
        )
        .await
    {
        return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
    }
    CliOutcome::Silent
}

async fn release_agent(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:release-agent";
    let Some((raw_pane, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "pane release-agent requires <pane_id> --source ID --agent LABEL\n\n{HELP}"
        ));
    };
    let mut source = None;
    let mut agent = None;
    let mut seq = None;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--source",
                inline,
            } => match cursor.take_value("--source", inline) {
                Ok(v) => source = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--agent",
                inline,
            } => match cursor.take_value("--agent", inline) {
                Ok(v) => agent = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--seq",
                inline,
            } => {
                let v = match cursor.take_value("--seq", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<u64>() {
                    Ok(n) => seq = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --seq '{v}'")),
                }
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!("unknown argument: {other}\n\n{HELP}"));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--'\n\n{HELP}"));
            }
        }
    }
    let (Some(source), Some(agent)) = (source, agent) else {
        return CliOutcome::UsageError("--source and --agent are required".into());
    };
    if let Err(e) = metadata::validate_source_id(&source) {
        return ApiErr::new(e.code, e.message).into_outcome(id);
    }
    let agent_canon = crate::agents::canonical(&agent.to_ascii_lowercase());
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (_, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());
    let term = match client.get(&hc_addr).await {
        Ok(t) => t,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let mut updates = Vec::new();
    if let Some(hook) = metadata::parse_agent_hook(&term) {
        let stale = seq.is_some_and(|n| hook.seq.is_some_and(|old| n < old));
        let hook_agent_canon = crate::agents::canonical(&hook.agent.to_ascii_lowercase());
        if hook.source == source && hook_agent_canon == agent_canon && !stale {
            updates.push((LABEL_AGENT_HOOK.to_owned(), String::new()));
            if let Some(name) = metadata::parse_agent_name(&term)
                && name.owner_app.as_deref().is_none_or(|a| {
                    crate::agents::canonical(&a.to_ascii_lowercase()) == agent_canon
                })
            {
                updates.push((LABEL_AGENT_NAME.to_owned(), String::new()));
            }
        }
    }
    if !updates.is_empty()
        && let Err(e) = client.label(&hc_addr, updates).await
    {
        return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
    }
    CliOutcome::Silent
}

async fn report_metadata(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:report-metadata";
    let Some((raw_pane, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "pane report-metadata requires <pane_id> --source ID\n\n{HELP}"
        ));
    };
    let mut patch = PaneMetaPatch::default();
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--source",
                inline,
            } => match cursor.take_value("--source", inline) {
                Ok(v) => v.clone_into(&mut patch.source),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--agent",
                inline,
            } => match cursor.take_value("--agent", inline) {
                Ok(v) => patch.agent = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--applies-to-source",
                inline,
            } => match cursor.take_value("--applies-to-source", inline) {
                Ok(v) => patch.applies_to_source = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--title",
                inline,
            } => match cursor.take_value("--title", inline) {
                Ok(v) => patch.title = Some(Some(v.to_owned())),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--clear-title",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--clear-title", inline) {
                    return out;
                }
                patch.title = Some(None);
            }
            ArgItem::Flag {
                name: "--display-agent",
                inline,
            } => match cursor.take_value("--display-agent", inline) {
                Ok(v) => patch.display_agent = Some(Some(v.to_owned())),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--clear-display-agent",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--clear-display-agent", inline) {
                    return out;
                }
                patch.display_agent = Some(None);
            }
            ArgItem::Flag {
                name: "--state-label",
                inline,
            } => {
                let v = match cursor.take_value("--state-label", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                let Some((k, text)) = v.split_once('=') else {
                    return CliOutcome::UsageError(format!(
                        "invalid --state-label '{v}': expected STATUS=TEXT"
                    ));
                };
                if !matches!(k, "idle" | "working" | "blocked" | "done" | "unknown") {
                    return CliOutcome::UsageError(format!(
                        "invalid --state-label status '{k}': expected idle|working|blocked|done|unknown"
                    ));
                }
                patch.state_labels.push((k.to_owned(), text.to_owned()));
            }
            ArgItem::Flag {
                name: "--clear-state-labels",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--clear-state-labels", inline) {
                    return out;
                }
                patch.clear_state_labels = true;
            }
            ArgItem::Flag {
                name: "--token",
                inline,
            } => {
                let v = match cursor.take_value("--token", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                let Some((k, val)) = v.split_once('=') else {
                    return CliOutcome::UsageError(format!(
                        "invalid --token '{v}': expected NAME=VALUE"
                    ));
                };
                patch.tokens.push((k.to_owned(), Some(val.to_owned())));
            }
            ArgItem::Flag {
                name: "--clear-token",
                inline,
            } => match cursor.take_value("--clear-token", inline) {
                Ok(v) => patch.tokens.push((v.to_owned(), None)),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--seq",
                inline,
            } => {
                let v = match cursor.take_value("--seq", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<u64>() {
                    Ok(n) => patch.seq = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --seq '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--ttl-ms",
                inline,
            } => {
                let v = match cursor.take_value("--ttl-ms", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<u64>() {
                    Ok(n) => patch.ttl_ms = Some(n),
                    Err(_) => return CliOutcome::UsageError(format!("invalid --ttl-ms '{v}'")),
                }
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!("unknown argument: {other}\n\n{HELP}"));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--'\n\n{HELP}"));
            }
        }
    }
    if patch.source.is_empty() {
        return CliOutcome::UsageError("--source is required".into());
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (_, doc_addr) = match resolve_terminal(&client, ctx, raw_pane).await {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());
    let term = match client.get(&hc_addr).await {
        Ok(t) => t,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let update = match metadata::apply_pane_meta_patch(&term, &patch, now_ms()) {
        Ok(u) => u,
        Err(e) => return ApiErr::new(e.code, e.message).into_outcome(id),
    };
    if update.applied
        && let Err(e) = client.label(&hc_addr, update.label_updates).await
    {
        return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
    }
    CliOutcome::Silent
}
