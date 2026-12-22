use std::fmt::Write as _;
use std::time::{Duration, Instant};

use hc::{Filter, Notice};
use serde_json::json;

use super::pane_io;
use crate::agents::{self, SourceAuthority, State};
use crate::api::attach;
use crate::api::backend::ViewBackend;
use crate::api::hc_ops::{
    ApiErr, build_agent_info, canonical_id, connect_hc, focus_pane_and_mark_seen, hc_address,
    load_doc, load_terminals, parse_agent_target, write_pane_input,
};
use crate::api::metadata::{self, AgentNameLabel, LABEL_AGENT_NAME, now_ms};
use crate::api::{ArgCursor, ArgItem, CliContext, CliOutcome, PaneInput, err};

const HELP: &str = "usage:
  rodeo agent list
  rodeo agent get <target>
  rodeo agent read <target> [--source visible|recent|recent-unwrapped|detection] [--lines N] [--format text|ansi] [--ansi]
  rodeo agent send-keys <target> <key> [key ...]
  rodeo agent prompt <target> <text> [--wait] [--until STATUS]... [--timeout MS]
  rodeo agent rename <target> (<name> | --clear)
  rodeo agent focus <target>
  rodeo agent wait <target> [--until STATUS]... [--timeout MS]
  rodeo agent attach <target> [--takeover]
  rodeo agent start <name> --kind KIND --pane ID [--timeout MS] [-- <agent-args...>]
  rodeo agent explain <target> [--json | --format text|json] [--verbose]
  rodeo agent explain --file PATH --agent LABEL [--json | --format text|json] [--verbose]";

const PROMPT_ENTER_DELAY: Duration = Duration::from_millis(300);
const PROMPT_STALLED_TIMEOUT: Duration = Duration::from_secs(5);
const START_SHELL_INIT_RETRY: Duration = Duration::from_secs(2);
const START_FOREGROUND_SETTLE: Duration = Duration::from_millis(500);
const START_BLOCKED_SETTLE: Duration = Duration::from_secs(3);
const DEFAULT_START_TIMEOUT_MS: u64 = 30_000;

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    match sub.as_str() {
        "list" => list(ctx, rest).await,
        "get" => get(ctx, rest).await,
        "read" => read(ctx, rest).await,
        "send-keys" => send_keys(ctx, rest).await,
        "prompt" => prompt(ctx, rest).await,
        "rename" => rename(ctx, rest).await,
        "focus" => focus(ctx, rest).await,
        "wait" => wait(ctx, rest).await,
        "attach" => attach_cmd(ctx, rest).await,
        "start" => start(ctx, rest).await,
        "explain" => explain(ctx, rest).await,
        other => CliOutcome::UsageError(format!("unknown agent subcommand: {other}\n\n{HELP}")),
    }
}

fn parse_status(raw: &str) -> Option<State> {
    match raw.to_ascii_lowercase().as_str() {
        "idle" => Some(State::Idle),
        "working" => Some(State::Working),
        "blocked" => Some(State::Blocked),
        "done" => Some(State::Done),
        "unknown" => Some(State::Unknown),
        _ => None,
    }
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'=')
        })
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

async fn list(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:list";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if !rest.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", rest[0]));
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let view = backend.get_view().await;
    let now = now_ms();
    let mut agents_out = Vec::new();
    for space in &doc.spaces {
        for tab in &space.tabs {
            for p in tab.panes() {
                if let Some(info) = build_agent_info(&doc, &terminals, &view, &p.id, now) {
                    agents_out.push(info);
                }
            }
        }
    }
    CliOutcome::ok_json(id, json!({ "type": "agent_list", "agents": agents_out }))
}

async fn get(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:get";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("agent get requires <target>\n\n{HELP}"));
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let pane_id = match parse_agent_target(&doc, &terminals, &rest[0], ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let view = backend.get_view().await;
    let info = build_agent_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "agent_info", "agent": info }))
}

async fn read(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:read";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    let Some((target, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!("agent read requires <target>\n\n{HELP}"));
    };
    let (source, lines, format) = match pane_io::parse_read_flags(flags, HELP) {
        Ok(r) => r,
        Err(out) => return out,
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = match load_terminals(&client, ctx.machine.as_deref()).await {
        Ok(t) => t,
        Err(e) => return e.into_outcome(id),
    };
    let pane_id = match parse_agent_target(&doc, &terminals, target, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let doc_addr = doc
        .pane(&pane_id)
        .and_then(|l| l.node.address())
        .expect("terminal")
        .to_owned();
    let backend = ViewBackend::connect(ctx).await;
    pane_io::execute_read(
        id, &client, &backend, ctx, &pane_id, &doc_addr, source, lines, format,
    )
    .await
}

async fn send_keys(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:send-keys";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() < 2 {
        return CliOutcome::UsageError(format!(
            "agent send-keys requires <target> <key> [key ...]\n\n{HELP}"
        ));
    }
    let target = &rest[0];
    let key_specs = rest[1..].to_vec();
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = match load_terminals(&client, ctx.machine.as_deref()).await {
        Ok(t) => t,
        Err(e) => return e.into_outcome(id),
    };
    let pane_id = match parse_agent_target(&doc, &terminals, target, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let doc_addr = doc
        .pane(&pane_id)
        .and_then(|l| l.node.address())
        .expect("terminal")
        .to_owned();
    let backend = ViewBackend::connect(ctx).await;
    match pane_io::execute_send_keys(id, &client, &backend, ctx, &pane_id, &doc_addr, key_specs)
        .await
    {
        CliOutcome::Silent => CliOutcome::ok_json(id, json!({ "type": "ok" })),
        other => other,
    }
}

async fn prompt(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:prompt";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() < 2 {
        return CliOutcome::UsageError(format!("agent prompt requires <target> <text>\n\n{HELP}"));
    }
    let target = &rest[0];
    let mut text_parts = Vec::new();
    let mut wait = false;
    let mut until: Vec<State> = Vec::new();
    let mut timeout_ms: Option<u64> = None;
    let mut cursor = ArgCursor::new(&rest[1..]);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--wait",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--wait", inline) {
                    return out;
                }
                wait = true;
            }
            ArgItem::Flag {
                name: "--until",
                inline,
            } => {
                let v = match cursor.take_value("--until", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_status(v) {
                    Some(st) => until.push(st),
                    None => return CliOutcome::UsageError(format!("invalid --until status '{v}'")),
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
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown flag for agent prompt: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                text_parts.extend(cursor.rest().iter().cloned());
                break;
            }
            ArgItem::Positional(other) if other.starts_with('-') => {
                return CliOutcome::UsageError(format!(
                    "unknown flag for agent prompt: {other}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(other) => {
                text_parts.push(other.to_owned());
            }
        }
    }
    if (!until.is_empty() || timeout_ms.is_some()) && !wait {
        return CliOutcome::UsageError("--until and --timeout require --wait".into());
    }
    let text = text_parts.join(" ");
    if text.trim().is_empty() {
        return CliOutcome::UsageError("prompt text cannot be empty".into());
    }
    if until.is_empty() {
        until = vec![State::Idle, State::Done, State::Blocked];
    }

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let pane_id = match parse_agent_target(&doc, &terminals, target, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let doc_addr = loc.node.address().expect("terminal address").to_owned();
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());
    let initial_term = terminals.get(&doc_addr);
    let initial_turn = initial_term.map_or(0, |t| t.turn);
    let initial_state = initial_term
        .and_then(|t| agents::detect(t, None))
        .map(|d| d.state);
    if initial_state == Some(State::Blocked) {
        return ApiErr::new(
            err::AGENT_BLOCKED,
            format!("agent in pane '{pane_id}' is blocked and cannot accept a prompt"),
        )
        .into_outcome(id);
    }

    // Subscribe BEFORE sending Enter so fast idle->working->done transitions are never missed.
    let wait_sub = if wait {
        let filter = Filter {
            terminal: Some(hc_addr.clone()),
            ..Filter::default()
        };
        match client.subscribe(&filter).await {
            Ok((snapshot, events)) => Some((hc::Terminals::new(snapshot, &filter), events)),
            Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
        }
    } else {
        None
    };

    // Paste text, wait 300ms, then press Enter.
    if let Err(e) = write_pane_input(
        &client,
        &backend,
        ctx,
        &pane_id,
        &doc_addr,
        PaneInput::Paste {
            text,
            submit_enter: false,
        },
    )
    .await
    {
        return e.into_outcome(id);
    }
    tokio::time::sleep(PROMPT_ENTER_DELAY).await;
    if let Err(e) = write_pane_input(
        &client,
        &backend,
        ctx,
        &pane_id,
        &doc_addr,
        PaneInput::Keys {
            keys: vec!["enter".to_owned()],
        },
    )
    .await
    {
        return e.into_outcome(id);
    }

    if let Some((mut tracker, mut events)) = wait_sub {
        let started = Instant::now();
        let overall_deadline = timeout_ms.map(|ms| started + Duration::from_millis(ms));
        let mut saw_activity = initial_state == Some(State::Working);
        let stalled_deadline = started + PROMPT_STALLED_TIMEOUT;

        loop {
            if let Some(term) = tracker.get(&hc_addr)
                && let Some(det) = agents::detect(term, None)
            {
                if matches!(det.state, State::Working | State::Blocked) || term.turn > initial_turn
                {
                    saw_activity = true;
                }
                if saw_activity && until.contains(&det.state) {
                    break;
                }
            }
            let now = Instant::now();
            if let Some(dl) = overall_deadline
                && now >= dl
            {
                return ApiErr::new(err::TIMEOUT, "agent prompt --wait timed out").into_outcome(id);
            }
            if !saw_activity && now >= stalled_deadline {
                return ApiErr::new(
                    err::AGENT_PROMPT_STALLED,
                    "agent did not enter working or blocked state within 5s of prompt submission",
                )
                .into_outcome(id);
            }
            let mut next_wake = if saw_activity {
                overall_deadline.unwrap_or(now + Duration::from_secs(60))
            } else {
                stalled_deadline
            };
            if let Some(dl) = overall_deadline {
                next_wake = next_wake.min(dl);
            }
            let wait_dur = next_wake.saturating_duration_since(now);
            match tokio::time::timeout(wait_dur, events.next()).await {
                Ok(Some(Ok(notice))) => {
                    let _ = tracker.apply(notice);
                }
                Ok(Some(Err(_))) | Err(_) => {}
                Ok(None) => {
                    return ApiErr::new(err::HC_ERROR, "event stream closed during prompt --wait")
                        .into_outcome(id);
                }
            }
        }
    }

    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let view = backend.get_view().await;
    let info = build_agent_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "agent_prompted", "agent": info }))
}

async fn rename(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:rename";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 2 {
        return CliOutcome::UsageError(format!(
            "agent rename requires <target> (<name> | --clear)\n\n{HELP}"
        ));
    }
    let target = &rest[0];
    let new_name = (rest[1] != "--clear").then_some(rest[1].as_str());
    if let Some(name) = new_name
        && let Err(e) = metadata::validate_agent_name(name)
    {
        return ApiErr::new(e.code, e.message).into_outcome(id);
    }

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let pane_id = match parse_agent_target(&doc, &terminals, target, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let doc_addr = loc.node.address().expect("terminal").to_owned();
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());

    if let Some(name) = new_name {
        for (addr, term) in &terminals {
            if addr != &doc_addr
                && let Some(det) = agents::detect(term, None)
                && metadata::active_agent_name(term, &det).as_deref() == Some(name)
            {
                return ApiErr::new(
                    err::INVALID_ARGUMENT,
                    format!("agent name '{name}' is already in use"),
                )
                .into_outcome(id);
            }
        }
        let term = terminals.get(&doc_addr);
        let det = term.and_then(|t| agents::detect(t, None));
        let label = AgentNameLabel {
            name: name.to_owned(),
            owner_app: det.map(|d| d.kind),
            owner_pid: term.and_then(|t| t.foreground.as_ref()).map(|f| f.pid),
        };
        if let Err(e) = client
            .label(
                &hc_addr,
                [(LABEL_AGENT_NAME, serde_json::to_string(&label).unwrap())],
            )
            .await
        {
            return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
        }
    } else if let Err(e) = client.label(&hc_addr, [(LABEL_AGENT_NAME, "")]).await {
        return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
    }

    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let view = backend.get_view().await;
    let info = build_agent_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "agent_info", "agent": info }))
}

async fn focus(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:focus";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("agent focus requires <target>\n\n{HELP}"));
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let pane_id = match parse_agent_target(&doc, &terminals, &rest[0], ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let doc_addr = doc
        .pane(&pane_id)
        .and_then(|l| l.node.address())
        .map(str::to_owned);
    let term = doc_addr.as_deref().and_then(|a| terminals.get(a));
    if let Err(e) = focus_pane_and_mark_seen(&client, &backend, ctx, &doc, &pane_id, term).await {
        return e.into_outcome(id);
    }
    let view = backend.get_view().await;
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let info = build_agent_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "agent_info", "agent": info }))
}

async fn wait(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:wait";
    let Some((target, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!("agent wait requires <target>\n\n{HELP}"));
    };
    let mut until = Vec::new();
    let mut timeout_ms: Option<u64> = None;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--until",
                inline,
            } => {
                let v = match cursor.take_value("--until", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_status(v) {
                    Some(st) => until.push(st),
                    None => return CliOutcome::UsageError(format!("invalid --until status '{v}'")),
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
    if until.is_empty() {
        until = vec![State::Idle, State::Done, State::Blocked];
    }

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let pane_id = match parse_agent_target(&doc, &terminals, target, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let doc_addr = doc
        .pane(&pane_id)
        .and_then(|l| l.node.address())
        .expect("terminal")
        .to_owned();
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());

    if let Some(term) = terminals.get(&doc_addr)
        && let Some(det) = agents::detect(term, None)
        && until.contains(&det.state)
    {
        let view = backend.get_view().await;
        let info = build_agent_info(&doc, &terminals, &view, &pane_id, now_ms());
        return CliOutcome::ok_json(id, json!({ "type": "wait_matched", "agent": info }));
    }

    let filter = Filter {
        terminal: Some(hc_addr.clone()),
        ..Filter::default()
    };
    let (snapshot, mut events) = match client.subscribe(&filter).await {
        Ok(s) => s,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    let mut tracker = hc::Terminals::new(snapshot, &filter);
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    loop {
        if let Some(term) = tracker.get(&hc_addr)
            && let Some(det) = agents::detect(term, None)
            && until.contains(&det.state)
        {
            break;
        }
        let next = match deadline {
            Some(dl) => {
                let rem = dl.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    return ApiErr::new(err::TIMEOUT, "agent wait timed out").into_outcome(id);
                }
                match tokio::time::timeout(rem, events.next()).await {
                    Ok(item) => item,
                    Err(_) => {
                        return ApiErr::new(err::TIMEOUT, "agent wait timed out").into_outcome(id);
                    }
                }
            }
            None => events.next().await,
        };
        match next {
            Some(Ok(notice)) => {
                let _ = tracker.apply(notice);
            }
            Some(Err(_)) => {}
            None => return ApiErr::new(err::HC_ERROR, "event stream closed").into_outcome(id),
        }
    }
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let view = backend.get_view().await;
    let info = build_agent_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "wait_matched", "agent": info }))
}

async fn attach_cmd(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:attach";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if ctx.machine.is_some() {
        return CliOutcome::UsageError("agent attach cannot be used with --machine".into());
    }
    let Some((target, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!("agent attach requires <target>\n\n{HELP}"));
    };
    let mut takeover = false;
    for f in flags {
        if f == "--takeover" {
            takeover = true;
        } else {
            return CliOutcome::UsageError(format!("unknown argument: {f}\n\n{HELP}"));
        }
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, None).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, None).await.unwrap_or_default();
    let pane_id = match parse_agent_target(&doc, &terminals, target, None) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let addr = doc
        .pane(&pane_id)
        .and_then(|l| l.node.address())
        .expect("terminal")
        .to_owned();
    match attach::attach_terminal(&client, &addr, takeover).await {
        Ok(()) => CliOutcome::Silent,
        Err(e) => ApiErr::new(err::HC_ERROR, e).into_outcome(id),
    }
}

async fn blocked_start_error(
    client: &hc::Client,
    hc_addr: &str,
    name: &str,
    expected_kind: &str,
    matched_pid: Option<i32>,
    id: &str,
) -> CliOutcome {
    // Keep name label on blocked start so users can inspect/send-keys.
    if let Some(pid) = matched_pid {
        let updated = AgentNameLabel {
            name: name.to_owned(),
            owner_app: Some(expected_kind.to_owned()),
            owner_pid: Some(pid),
        };
        let _ = client
            .label(
                hc_addr,
                [(LABEL_AGENT_NAME, serde_json::to_string(&updated).unwrap())],
            )
            .await;
    }
    ApiErr::new(
        err::AGENT_NOT_READY,
        format!("agent '{name}' started in blocked state"),
    )
    .into_outcome(id)
}

async fn start(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:start";
    let Some((name, rest_all)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "agent start requires <name> --kind KIND --pane ID\n\n{HELP}"
        ));
    };
    let (flags, extra_args) = if let Some(pos) = rest_all.iter().position(|f| f == "--") {
        (&rest_all[..pos], &rest_all[pos + 1..])
    } else {
        (rest_all, &[][..])
    };
    let mut kind = None;
    let mut pane_raw = None;
    let mut timeout_ms = DEFAULT_START_TIMEOUT_MS;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--kind",
                inline,
            } => match cursor.take_value("--kind", inline) {
                Ok(v) => kind = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => match cursor.take_value("--pane", inline) {
                Ok(v) => pane_raw = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--timeout",
                inline,
            } => {
                let v = match cursor.take_value("--timeout", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v.parse::<u64>() {
                    Ok(n) if n > 3_000 && n <= 300_000 => timeout_ms = n,
                    _ => {
                        return CliOutcome::UsageError(
                            "--timeout must be within (3000, 300000]".into(),
                        );
                    }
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
    let (Some(kind), Some(pane_raw)) = (kind, pane_raw) else {
        return CliOutcome::UsageError("--kind and --pane are required".into());
    };
    if let Err(e) = metadata::validate_agent_name(name) {
        return ApiErr::new(e.code, e.message).into_outcome(id);
    }
    let Some(base_cmd) = agents::default_command(&kind) else {
        return CliOutcome::UsageError(format!("unknown agent kind '{kind}'"));
    };
    let expected_kind = agents::canonical(&kind.to_ascii_lowercase());

    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let pane_id = match canonical_id(&pane_raw, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let Some(loc) = doc.pane(&pane_id) else {
        return ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{pane_id}' not found"))
            .into_outcome(id);
    };
    let Some(doc_addr) = loc.node.address().map(str::to_owned) else {
        return ApiErr::new(err::INVALID_TARGET, "pane is not a terminal").into_outcome(id);
    };
    let hc_addr = hc_address(&doc_addr, ctx.machine.as_deref());
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    for term in terminals.values() {
        if let Some(det) = agents::detect(term, None)
            && metadata::active_agent_name(term, &det).as_deref() == Some(name.as_str())
        {
            return ApiErr::new(
                err::INVALID_ARGUMENT,
                format!("agent name '{name}' is already in use"),
            )
            .into_outcome(id);
        }
    }

    // Check foreground is an interactive shell (retry up to 2s if initializing).
    let init_deadline = Instant::now() + START_SHELL_INIT_RETRY;
    loop {
        let term = match client.get(&hc_addr).await {
            Ok(t) => t,
            Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
        };
        let ready_shell = agents::is_interactive_shell_prompt(&term);
        if ready_shell {
            break;
        }
        if Instant::now() >= init_deadline {
            return ApiErr::new(
                err::AGENT_PANE_BUSY,
                format!("pane '{pane_id}' is not at an interactive shell"),
            )
            .into_outcome(id);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let mut argv = vec![base_cmd.to_owned()];
    argv.extend(extra_args.iter().cloned());
    let cmd_line = argv
        .iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    let name_label = AgentNameLabel {
        name: name.clone(),
        owner_app: Some(expected_kind.clone()),
        owner_pid: None,
    };
    if let Err(e) = client
        .label(
            &hc_addr,
            [(
                LABEL_AGENT_NAME,
                serde_json::to_string(&name_label).unwrap(),
            )],
        )
        .await
    {
        return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
    }
    if let Err(e) = write_pane_input(
        &client,
        &backend,
        ctx,
        &pane_id,
        &doc_addr,
        PaneInput::Paste {
            text: cmd_line,
            submit_enter: true,
        },
    )
    .await
    {
        let _ = client.label(&hc_addr, [(LABEL_AGENT_NAME, "")]).await;
        return e.into_outcome(id);
    }

    let filter = Filter {
        terminal: Some(hc_addr.clone()),
        ..Filter::default()
    };
    let (snapshot, mut events) = match client.subscribe(&filter).await {
        Ok(s) => s,
        Err(e) => {
            let _ = client.label(&hc_addr, [(LABEL_AGENT_NAME, "")]).await;
            return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
        }
    };
    let mut tracker = hc::Terminals::new(snapshot, &filter);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut saw_agent = false;
    let mut fg_seen_at: Option<Instant> = None;
    let mut blocked_seen_at: Option<Instant> = None;
    let mut matched_pid: Option<i32> = None;
    loop {
        if let Some(term) = tracker.get(&hc_addr)
            && let Some(det) = agents::detect(term, None)
            && det.kind == expected_kind
        {
            saw_agent = true;
            matched_pid = term.foreground.as_ref().map(|f| f.pid);
            if det.state == State::Blocked {
                fg_seen_at = None;
                let first = *blocked_seen_at.get_or_insert_with(Instant::now);
                if first.elapsed() >= START_BLOCKED_SETTLE {
                    return blocked_start_error(
                        &client,
                        &hc_addr,
                        name,
                        &expected_kind,
                        matched_pid,
                        id,
                    )
                    .await;
                }
            } else {
                blocked_seen_at = None;
                if matches!(det.state, State::Idle | State::Working | State::Done) {
                    break;
                }
                if det.authority == SourceAuthority::Foreground {
                    let first = *fg_seen_at.get_or_insert_with(Instant::now);
                    if first.elapsed() >= START_FOREGROUND_SETTLE {
                        break;
                    }
                }
            }
        } else {
            fg_seen_at = None;
            blocked_seen_at = None;
        }
        let mut rem = deadline.saturating_duration_since(Instant::now());
        if let Some(first) = fg_seen_at {
            rem = rem.min(START_FOREGROUND_SETTLE.saturating_sub(first.elapsed()));
        }
        if let Some(first) = blocked_seen_at {
            rem = rem.min(START_BLOCKED_SETTLE.saturating_sub(first.elapsed()));
        }
        if rem.is_zero() {
            if blocked_seen_at.is_some() {
                return blocked_start_error(
                    &client,
                    &hc_addr,
                    name,
                    &expected_kind,
                    matched_pid,
                    id,
                )
                .await;
            }
            if let Some(first) = fg_seen_at
                && first.elapsed() >= START_FOREGROUND_SETTLE
            {
                break;
            }
            if !saw_agent {
                let _ = client.label(&hc_addr, [(LABEL_AGENT_NAME, "")]).await;
                return ApiErr::new(
                    err::AGENT_START_FAILED,
                    format!("agent '{name}' did not start within {timeout_ms}ms"),
                )
                .into_outcome(id);
            }
            return ApiErr::new(err::TIMEOUT, format!("agent '{name}' start timed out"))
                .into_outcome(id);
        }
        match tokio::time::timeout(rem, events.next()).await {
            Ok(Some(Ok(
                notice @ (Notice::Event(_) | Notice::Missed(_) | Notice::Heartbeat { .. }),
            ))) => {
                let _ = tracker.apply(notice);
            }
            Ok(Some(Err(_))) | Err(_) => {}
            Ok(None) => {
                let _ = client.label(&hc_addr, [(LABEL_AGENT_NAME, "")]).await;
                return ApiErr::new(err::AGENT_START_FAILED, "event stream closed")
                    .into_outcome(id);
            }
        }
    }

    if let Some(pid) = matched_pid {
        let updated = AgentNameLabel {
            name: name.clone(),
            owner_app: Some(expected_kind),
            owner_pid: Some(pid),
        };
        let _ = client
            .label(
                &hc_addr,
                [(LABEL_AGENT_NAME, serde_json::to_string(&updated).unwrap())],
            )
            .await;
    }

    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let view = backend.get_view().await;
    let info = build_agent_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(
        id,
        json!({ "type": "agent_started", "agent": info, "argv": argv }),
    )
}

async fn explain(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:agent:explain";
    let mut file_path = None;
    let mut agent_label = None;
    let mut as_json = false;
    let mut verbose = false;
    let mut target = None;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--file",
                inline,
            } => match cursor.take_value("--file", inline) {
                Ok(v) => file_path = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--agent",
                inline,
            } => match cursor.take_value("--agent", inline) {
                Ok(v) => agent_label = Some(v.to_owned()),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--json",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--json", inline) {
                    return out;
                }
                as_json = true;
            }
            ArgItem::Flag {
                name: "--format",
                inline,
            } => {
                let v = match cursor.take_value("--format", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match v {
                    "json" => as_json = true,
                    "text" => as_json = false,
                    _ => return CliOutcome::UsageError(format!("invalid --format '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--verbose",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--verbose", inline) {
                    return out;
                }
                verbose = true;
            }
            ArgItem::Positional(other) if !other.starts_with('-') && target.is_none() => {
                target = Some(other.to_owned());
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
    if file_path.is_some() {
        if ctx.machine.is_some() {
            return CliOutcome::UsageError(
                "agent explain --file cannot be used with --machine".into(),
            );
        }
        if agent_label.is_none() {
            return CliOutcome::UsageError("agent explain --file requires --agent LABEL".into());
        }
        return ApiErr::new(
            err::UNSUPPORTED_OPERATION,
            "offline manifest detection (agent explain --file) is deferred to phase 2",
        )
        .into_outcome(id);
    }
    let Some(target) = target else {
        return CliOutcome::UsageError(format!("agent explain requires <target>\n\n{HELP}"));
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminals(&client, ctx.machine.as_deref())
        .await
        .unwrap_or_default();
    let pane_id = match parse_agent_target(&doc, &terminals, &target, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let doc_addr = doc
        .pane(&pane_id)
        .and_then(|l| l.node.address())
        .expect("terminal");
    let term = terminals.get(doc_addr).expect("live terminal");
    let det = agents::detect(term, None).expect("active detection");
    let hook = metadata::parse_agent_hook(term);
    let session = metadata::parse_agent_session(term);
    let seen = agents::seen_turn(term);
    let result = json!({
        "agent": det.kind,
        "state": det.state.text(),
        "source_authority": det.authority.as_str(),
        "osc7501_status": term.status,
        "turn": term.turn,
        "herdr_seen": seen,
        "hook": hook,
        "session": session,
        "foreground": term.foreground,
        "warning": det.warning,
    });
    if as_json {
        CliOutcome::ok_json(id, result)
    } else {
        let mut out = format!(
            "agent: {}\nstate: {}\nauthority: {}\nturn: {}\nherdr_seen: {}\n",
            det.kind,
            det.state.text(),
            det.authority.as_str(),
            term.turn,
            seen.map_or_else(|| "none".to_owned(), |s| s.to_string()),
        );
        if let Some(w) = &det.warning {
            let _ = writeln!(out, "warning: {w}");
        }
        if verbose {
            let _ = writeln!(
                out,
                "evidence: {}",
                serde_json::to_string_pretty(&result).unwrap_or_default()
            );
        }
        CliOutcome::RawText(out)
    }
}
