use doc::{Cell, Document, Node, RESIZE_STEP};
use serde_json::json;

use super::pane::HELP;
use crate::api::backend::ViewBackend;
use crate::api::hc_ops::{
    ApiErr, SpawnPaneSpec, WorkspaceBuildCtx, build_layout_snapshot, build_pane_info,
    build_tab_geom, build_tab_info, build_workspace_info, canonical_id, connect_hc, doc_edit_cas,
    focus_pane_and_mark_seen, fresh_ids, gc_workspace_meta, hc_address, load_doc,
    load_doc_terminals, load_meta, load_space_terminals, load_terminal, load_terminal_map,
    needs_live_cwd, parse_direction, parse_split_axis, resolve_new_cwd, resolve_pane_target,
    spawn_pane_terminal, view_focused_pane,
};
use crate::api::metadata::now_ms;
use crate::api::{ArgCursor, ArgItem, CliContext, CliOutcome, ViewMutation, err};
use crate::ids::split as split_id;
use crate::terminal_env;

fn parse_ratio(raw: &str) -> Result<f32, CliOutcome> {
    match raw.parse::<f32>() {
        Ok(r) if r.is_finite() && (0.1..=0.9).contains(&r) => Ok(r),
        _ => Err(CliOutcome::UsageError(format!(
            "invalid --ratio '{raw}': must be a finite float within 0.1..=0.9"
        ))),
    }
}

fn check_cross_machine(raw: &str, machine: Option<&str>, id: &str) -> Result<(), CliOutcome> {
    if split_id(raw).0.is_some() && split_id(raw).0 != machine {
        return Err(ApiErr::new(
            err::CROSS_MACHINE_MOVE_UNSUPPORTED,
            "cross-machine pane move is not supported in phase 1",
        )
        .into_outcome(id));
    }
    Ok(())
}

pub async fn handle(ctx: &CliContext, sub: &str, rest: &[String]) -> CliOutcome {
    match sub {
        "list" => list(ctx, rest).await,
        "current" => current(ctx, rest).await,
        "get" => get(ctx, rest).await,
        "layout" => layout(ctx, rest).await,
        "process-info" => process_info(ctx, rest).await,
        "neighbor" => neighbor(ctx, rest).await,
        "edges" => edges(ctx, rest).await,
        "focus" => focus(ctx, rest).await,
        "resize" => resize(ctx, rest).await,
        "zoom" => zoom(ctx, rest).await,
        "rename" => rename(ctx, rest).await,
        "input" => input(ctx, rest).await,
        "split" => split(ctx, rest).await,
        "swap" => swap(ctx, rest).await,
        "move" => move_pane(ctx, rest).await,
        "close" => close(ctx, rest).await,
        _ => CliOutcome::UsageError(HELP.to_owned()),
    }
}

fn parse_pane_selector(
    rest: &[String],
    allow_positional: bool,
) -> Result<(Option<&str>, bool, Vec<&str>), CliOutcome> {
    let mut pane = None;
    let mut current = false;
    let mut extra = Vec::new();
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return Err(CliOutcome::Help(HELP.to_owned())),
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                pane = Some(cursor.take_value("--pane", inline)?);
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                ArgCursor::expect_no_value("--current", inline)?;
                current = true;
            }
            ArgItem::Flag { name, .. } => {
                extra.push(name);
            }
            ArgItem::Positional(other) => {
                if allow_positional && !other.starts_with('-') && pane.is_none() {
                    pane = Some(other);
                } else {
                    extra.push(other);
                }
            }
            ArgItem::Separator => extra.push("--"),
        }
    }
    if pane.is_some() && current {
        return Err(CliOutcome::UsageError(
            "--pane and --current are mutually exclusive".into(),
        ));
    }
    Ok((pane, current, extra))
}

async fn list(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:list";
    let mut filter_ws = None;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                let val = match cursor.take_value("--workspace", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match canonical_id(val, ctx.machine.as_deref()) {
                    Ok(ws) => filter_ws = Some(ws),
                    Err(e) => return e.into_outcome(id),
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
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    if let Some(ws) = &filter_ws
        && doc.space(ws).is_none()
    {
        return ApiErr::new(
            err::WORKSPACE_NOT_FOUND,
            format!("workspace '{ws}' not found"),
        )
        .into_outcome(id);
    }
    let (terminals, view) = tokio::join!(
        async {
            if let Some(ws) = &filter_ws {
                load_space_terminals(
                    &client,
                    ctx.machine.as_deref(),
                    doc.space(ws).expect("validated workspace"),
                )
                .await
            } else {
                load_doc_terminals(&client, ctx.machine.as_deref(), &doc).await
            }
        },
        backend.get_view()
    );
    let now = now_ms();
    let mut panes = Vec::new();
    for space in &doc.spaces {
        if let Some(ws) = &filter_ws
            && &space.id != ws
        {
            continue;
        }
        for tab in &space.tabs {
            for p in tab.panes() {
                if let Some(info) = build_pane_info(&doc, &terminals, &view, &p.id, now) {
                    panes.push(info);
                }
            }
        }
    }
    CliOutcome::ok_json(id, json!({ "type": "pane_list", "panes": panes }))
}

async fn current(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:current";
    let (explicit, current_flag, extra) = match parse_pane_selector(rest, false) {
        Ok(r) => r,
        Err(out) => return out,
    };
    if !extra.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", extra[0]));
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
    let view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminal_map(
        &client,
        ctx.machine.as_deref(),
        doc.pane(&pane_id).and_then(|l| l.node.address()),
    )
    .await;
    let info = build_pane_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "pane_current", "pane": info }))
}

async fn get(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:get";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("pane get requires <pane_id>\n\n{HELP}"));
    }
    let pane_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let Some(loc) = doc.pane(&pane_id) else {
        return ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{pane_id}' not found"))
            .into_outcome(id);
    };
    let (terminals, view) = tokio::join!(
        load_terminal_map(&client, ctx.machine.as_deref(), loc.node.address()),
        backend.get_view()
    );
    let Some(info) = build_pane_info(&doc, &terminals, &view, &pane_id, now_ms()) else {
        return ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{pane_id}' not found"))
            .into_outcome(id);
    };
    CliOutcome::ok_json(id, json!({ "type": "pane_info", "pane": info }))
}

async fn layout(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:layout";
    let (explicit, current_flag, extra) = match parse_pane_selector(rest, false) {
        Ok(r) => r,
        Err(out) => return out,
    };
    if !extra.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", extra[0]));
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
    let view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
    CliOutcome::ok_json(id, json!({ "type": "pane_layout", "layout": snap }))
}

async fn process_info(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:process-info";
    let (explicit, current_flag, extra) = match parse_pane_selector(rest, false) {
        Ok(r) => r,
        Err(out) => return out,
    };
    if !extra.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", extra[0]));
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
    let view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let term = match loc.node.address() {
        Some(addr) => load_terminal(&client, ctx.machine.as_deref(), addr).await,
        None => None,
    };
    let term = term.as_ref();
    let fg_procs: Vec<_> = term
        .and_then(|t| t.foreground.as_ref())
        .map(|f| {
            let pid = u32::try_from(f.pid.max(0)).unwrap_or(0);
            json!({
                "pid": pid,
                "name": f.name,
                "argv0": f.argv.first(),
                "argv": f.argv,
                "cmdline": if f.argv.is_empty() { None } else { Some(f.argv.join(" ")) },
                "cwd": if f.cwd.is_empty() { None } else { Some(&f.cwd) },
            })
        })
        .into_iter()
        .collect();
    let process_info = json!({
        "pane_id": pane_id,
        "shell_pid": term.and_then(|t| t.pid),
        "foreground_process_group_id": term.and_then(|t| t.foreground.as_ref()).and_then(|f| u32::try_from(f.pid).ok()),
        "tty": serde_json::Value::Null,
        "foreground_processes": fg_procs,
    });
    CliOutcome::ok_json(
        id,
        json!({ "type": "pane_process_info", "process_info": process_info }),
    )
}

async fn neighbor(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:neighbor";
    let mut direction = None;
    let mut explicit = None;
    let mut current_flag = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--direction",
                inline,
            } => {
                let val = match cursor.take_value("--direction", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_direction(val) {
                    Some(d) => direction = Some((d, val.to_ascii_lowercase())),
                    None => {
                        return CliOutcome::UsageError(format!("invalid --direction '{val}'"));
                    }
                }
            }
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                explicit = match cursor.take_value("--pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--current", inline) {
                    return out;
                }
                current_flag = true;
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
    if explicit.is_some() && current_flag {
        return CliOutcome::UsageError("--pane and --current are mutually exclusive".into());
    }
    let Some((dir, dir_str)) = direction else {
        return CliOutcome::UsageError("--direction is required".into());
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let geom = build_tab_geom(&ctx.config, &view, loc.tab);
    let neighbor_id = geom.neighbor(&pane_id, dir);
    let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
    CliOutcome::ok_json(
        id,
        json!({
            "type": "pane_neighbor",
            "neighbor": {
                "pane_id": pane_id,
                "direction": dir_str,
                "neighbor_pane_id": neighbor_id,
                "layout": snap,
            }
        }),
    )
}

async fn edges(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:edges";
    let (explicit, current_flag, extra) = match parse_pane_selector(rest, false) {
        Ok(r) => r,
        Err(out) => return out,
    };
    if !extra.is_empty() {
        return CliOutcome::UsageError(format!("unexpected argument: {}\n\n{HELP}", extra[0]));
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
    let view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let geom = build_tab_geom(&ctx.config, &view, loc.tab);
    let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
    CliOutcome::ok_json(
        id,
        json!({
            "type": "pane_edges",
            "edges": {
                "pane_id": pane_id,
                "left": geom.neighbor(&pane_id, doc::Direction::Left).is_none(),
                "right": geom.neighbor(&pane_id, doc::Direction::Right).is_none(),
                "up": geom.neighbor(&pane_id, doc::Direction::Up).is_none(),
                "down": geom.neighbor(&pane_id, doc::Direction::Down).is_none(),
                "layout": snap,
            }
        }),
    )
}

async fn focus(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:focus";
    let mut direction = None;
    let mut explicit = None;
    let mut current_flag = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--direction",
                inline,
            } => {
                let val = match cursor.take_value("--direction", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_direction(val) {
                    Some(d) => direction = Some((d, val.to_ascii_lowercase())),
                    None => {
                        return CliOutcome::UsageError(format!("invalid --direction '{val}'"));
                    }
                }
            }
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                explicit = match cursor.take_value("--pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--current", inline) {
                    return out;
                }
                current_flag = true;
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!("unknown argument: {name}\n\n{HELP}"));
            }
            ArgItem::Positional(other) if !other.starts_with('-') && explicit.is_none() => {
                explicit = Some(other);
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!("unknown argument: {other}\n\n{HELP}"));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!("unexpected '--'\n\n{HELP}"));
            }
        }
    }
    if explicit.is_some() && current_flag {
        return CliOutcome::UsageError("--pane and --current are mutually exclusive".into());
    }
    if let Some((dir, dir_str)) = direction {
        let client = match connect_hc(ctx).await {
            Ok(c) => c,
            Err(e) => return e.into_outcome(id),
        };
        let backend = ViewBackend::connect(ctx).await;
        let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
            Ok(d) => d,
            Err(e) => return e.into_outcome(id),
        };
        let view = backend.get_view().await;
        let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
            Ok(p) => p,
            Err(e) => return e.into_outcome(id),
        };
        let loc = doc.pane(&pane_id).expect("pane exists");
        let geom = build_tab_geom(&ctx.config, &view, loc.tab);
        let Some(target_id) = geom.neighbor(&pane_id, dir) else {
            let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
            return CliOutcome::ok_json(
                id,
                json!({
                    "type": "pane_focus_direction",
                    "focus": {
                        "changed": false,
                        "reason": "no_neighbor",
                        "source_pane_id": pane_id,
                        "target_pane_id": serde_json::Value::Null,
                        "direction": dir_str,
                        "focused_pane_id": pane_id,
                        "layout": snap,
                    }
                }),
            );
        };
        let target_term = match doc.pane(&target_id).and_then(|l| l.node.address()) {
            Some(addr) => load_terminal(&client, ctx.machine.as_deref(), addr).await,
            None => None,
        };
        if let Err(e) = focus_pane_and_mark_seen(
            &client,
            &backend,
            ctx,
            &doc,
            &target_id,
            target_term.as_ref(),
        )
        .await
        {
            return e.into_outcome(id);
        }
        let view = backend.get_view().await;
        let loc = doc.pane(&target_id).expect("target exists");
        let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
        return CliOutcome::ok_json(
            id,
            json!({
                "type": "pane_focus_direction",
                "focus": {
                    "changed": true,
                    "reason": serde_json::Value::Null,
                    "source_pane_id": pane_id,
                    "target_pane_id": target_id,
                    "direction": dir_str,
                    "focused_pane_id": target_id,
                    "layout": snap,
                }
            }),
        );
    }
    let Some(raw_target) = explicit else {
        return CliOutcome::UsageError("--direction is required".into());
    };
    let target_id = match canonical_id(raw_target, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    if doc.pane(&target_id).is_none() {
        return ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{target_id}' not found"))
            .into_outcome(id);
    }
    let view = backend.get_view().await;
    let source_id = view_focused_pane(&doc, &view);
    let changed = source_id.as_deref() != Some(target_id.as_str());
    let target_term = match doc.pane(&target_id).and_then(|l| l.node.address()) {
        Some(addr) => load_terminal(&client, ctx.machine.as_deref(), addr).await,
        None => None,
    };
    if let Err(e) = focus_pane_and_mark_seen(
        &client,
        &backend,
        ctx,
        &doc,
        &target_id,
        target_term.as_ref(),
    )
    .await
    {
        return e.into_outcome(id);
    }
    let view = backend.get_view().await;
    let loc = doc.pane(&target_id).expect("target exists");
    let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
    let reason = if changed {
        serde_json::Value::Null
    } else {
        json!("already_focused")
    };
    CliOutcome::ok_json(
        id,
        json!({
            "type": "pane_focus",
            "focus": {
                "changed": changed,
                "reason": reason,
                "source_pane_id": source_id,
                "target_pane_id": target_id,
                "direction": serde_json::Value::Null,
                "focused_pane_id": target_id,
                "layout": snap,
            }
        }),
    )
}

async fn resize(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:resize";
    let mut direction = None;
    let mut amount = RESIZE_STEP;
    let mut explicit = None;
    let mut current_flag = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--direction",
                inline,
            } => {
                let val = match cursor.take_value("--direction", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_direction(val) {
                    Some(d) => direction = Some((d, val.to_ascii_lowercase())),
                    None => {
                        return CliOutcome::UsageError(format!("invalid --direction '{val}'"));
                    }
                }
            }
            ArgItem::Flag {
                name: "--amount",
                inline,
            } => {
                let val = match cursor.take_value("--amount", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match val.parse::<f32>() {
                    Ok(a) if a.is_finite() && a > 0.0 => amount = a,
                    _ => return CliOutcome::UsageError(format!("invalid --amount '{val}'")),
                }
            }
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                explicit = match cursor.take_value("--pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--current", inline) {
                    return out;
                }
                current_flag = true;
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
    if explicit.is_some() && current_flag {
        return CliOutcome::UsageError("--pane and --current are mutually exclusive".into());
    }
    let Some((dir, dir_str)) = direction else {
        return CliOutcome::UsageError("--direction is required".into());
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let cell = Cell {
        width: u16::try_from(view.cell_width.max(1)).unwrap_or(8),
        height: u16::try_from(view.cell_height.max(1)).unwrap_or(16),
    };
    let pane_c = pane_id.clone();
    let (updated_doc, changed) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        let Some(loc) = doc.pane(&pane_c) else {
            return Err(ApiErr::new(
                err::PANE_NOT_FOUND,
                format!("pane '{pane_c}' not found"),
            ));
        };
        let geom = build_tab_geom(&ctx.config, &view, loc.tab);
        doc.resize_pane(&pane_c, dir, amount, |nid| geom.rect_of(nid), cell)
            .map_err(|e| ApiErr::new(err::INVALID_ARGUMENT, e.to_string()))
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let loc = updated_doc.pane(&pane_id).expect("pane exists");
    let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
    let reason = if changed {
        serde_json::Value::Null
    } else {
        json!("unchanged")
    };
    CliOutcome::ok_json(
        id,
        json!({
            "type": "pane_resize",
            "resize": {
                "changed": changed,
                "reason": reason,
                "pane_id": pane_id,
                "direction": dir_str,
                "amount": amount,
                "layout": snap,
            }
        }),
    )
}

async fn zoom(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:zoom";
    let mut explicit = None;
    let mut current_flag = false;
    let mut mode: Option<&str> = None;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                explicit = match cursor.take_value("--pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--current", inline) {
                    return out;
                }
                current_flag = true;
            }
            ArgItem::Flag {
                name: name @ ("--toggle" | "--on" | "--off"),
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value(name, inline) {
                    return out;
                }
                if mode.is_some() {
                    return CliOutcome::UsageError(
                        "--toggle, --on, and --off are mutually exclusive".into(),
                    );
                }
                mode = Some(name);
            }
            ArgItem::Positional(other) if !other.starts_with('-') && explicit.is_none() => {
                explicit = Some(other);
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
    if explicit.is_some() && current_flag {
        return CliOutcome::UsageError("--pane and --current are mutually exclusive".into());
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
    let mut view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let tab_id = loc.tab.id.clone();
    let is_single = loc.tab.panes().len() <= 1;
    let was_zoomed = view.zoomed.contains(&tab_id);
    let was_focused = view.focus.get(&tab_id).map(String::as_str);
    let focus_changed = was_focused != Some(pane_id.as_str());

    let (want_zoomed, reason) = if is_single {
        (false, Some("single_pane"))
    } else {
        match mode.unwrap_or("--toggle") {
            "--on" => (true, was_zoomed.then_some("already_zoomed")),
            "--off" => (false, (!was_zoomed).then_some("already_unzoomed")),
            _ => (!was_zoomed, None),
        }
    };
    let zoom_changed = want_zoomed != was_zoomed;
    if focus_changed {
        let _ = backend
            .apply_view(
                ViewMutation::FocusPane {
                    space_id: loc.space.id.clone(),
                    tab_id: tab_id.clone(),
                    pane_id: pane_id.clone(),
                },
                &doc,
            )
            .await;
    }
    if zoom_changed {
        let _ = backend
            .apply_view(
                ViewMutation::SetZoom {
                    tab_id: tab_id.clone(),
                    zoomed: want_zoomed,
                },
                &doc,
            )
            .await;
    }
    view = backend.get_view().await;
    let loc = doc.pane(&pane_id).expect("pane exists");
    let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
    CliOutcome::ok_json(
        id,
        json!({
            "type": "pane_zoom",
            "zoom": {
                "changed": zoom_changed || focus_changed,
                "zoom_changed": zoom_changed,
                "focus_changed": focus_changed,
                "reason": reason,
                "pane_id": pane_id,
                "focused_pane_id": pane_id,
                "zoomed": want_zoomed,
                "layout": snap,
            }
        }),
    )
}

async fn rename(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:rename";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    let Some((raw_pane, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!(
            "pane rename requires <pane_id> (<label> | --clear)\n\n{HELP}"
        ));
    };
    let pane_id = match canonical_id(raw_pane, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let title = if flags.len() == 1 && flags[0] == "--clear" {
        String::new()
    } else if flags.is_empty() {
        return CliOutcome::UsageError("pane rename requires <label> or --clear".into());
    } else {
        flags.join(" ")
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let pane_c = pane_id.clone();
    let title_c = title.clone();
    let (doc, ()) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        doc.set_pane_title(&pane_c, &title_c)
            .map_err(|_| ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{pane_c}' not found")))
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    let (terminals, view) = tokio::join!(
        load_terminal_map(
            &client,
            ctx.machine.as_deref(),
            doc.pane(&pane_id).and_then(|l| l.node.address()),
        ),
        backend.get_view()
    );
    let info = build_pane_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "pane_info", "pane": info }))
}

async fn input(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:input";
    let mut explicit = None;
    let mut current_flag = false;
    let mut right_click = None;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                explicit = match cursor.take_value("--pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--current", inline) {
                    return out;
                }
                current_flag = true;
            }
            ArgItem::Flag {
                name: "--right-click",
                inline,
            } => {
                let val = match cursor.take_value("--right-click", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match val {
                    "herdr" | "pane" => right_click = Some(val),
                    _ => {
                        return CliOutcome::UsageError(format!(
                            "invalid --right-click '{val}': expected herdr or pane"
                        ));
                    }
                }
            }
            ArgItem::Positional(other) if !other.starts_with('-') && explicit.is_none() => {
                explicit = Some(other);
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
    if explicit.is_some() && current_flag {
        return CliOutcome::UsageError("--pane and --current are mutually exclusive".into());
    }
    let Some(rc) = right_click else {
        return CliOutcome::UsageError("--right-click is required".into());
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let view = backend.get_view().await;
    let pane_id = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&pane_id).expect("pane exists");
    let Some(doc_addr) = loc.node.address() else {
        return ApiErr::new(err::INVALID_TARGET, "pane is not a terminal").into_outcome(id);
    };
    let hc_addr = hc_address(doc_addr, ctx.machine.as_deref());
    let val = if rc == "pane" { "program" } else { "menu" };
    if let Err(e) = client.label(&hc_addr, [("herdr.right-click", val)]).await {
        return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id);
    }
    let terminals = load_terminal_map(&client, ctx.machine.as_deref(), Some(doc_addr)).await;
    let info = build_pane_info(&doc, &terminals, &view, &pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "pane_info", "pane": info }))
}

async fn split(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:split";
    let mut explicit = None;
    let mut current_flag = false;
    let mut direction = None;
    let mut ratio: Option<f32> = None;
    let mut cwd = None;
    let mut user_env = Vec::new();
    let mut right_click = None;
    let mut focus = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                explicit = match cursor.take_value("--pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--current", inline) {
                    return out;
                }
                current_flag = true;
            }
            ArgItem::Flag {
                name: "--direction",
                inline,
            } => {
                let val = match cursor.take_value("--direction", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_split_axis(val) {
                    Some(axis) => direction = Some(axis),
                    None => {
                        return CliOutcome::UsageError(format!(
                            "invalid --direction '{val}': expected right or down"
                        ));
                    }
                }
            }
            ArgItem::Flag {
                name: "--ratio",
                inline,
            } => {
                let val = match cursor.take_value("--ratio", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                ratio = match parse_ratio(val) {
                    Ok(r) => Some(r),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--cwd",
                inline,
            } => {
                cwd = match cursor.take_value("--cwd", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--env",
                inline,
            } => {
                let val = match cursor.take_value("--env", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match terminal_env::validate_env_pair(val) {
                    Ok(pair) => user_env.push(pair),
                    Err(e) => return CliOutcome::UsageError(e),
                }
            }
            ArgItem::Flag {
                name: "--right-click",
                inline,
            } => {
                let val = match cursor.take_value("--right-click", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match val {
                    "herdr" | "pane" => right_click = Some(val),
                    _ => {
                        return CliOutcome::UsageError(format!(
                            "invalid --right-click '{val}': expected herdr or pane"
                        ));
                    }
                }
            }
            ArgItem::Flag {
                name: "--focus",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--focus", inline) {
                    return out;
                }
                focus = true;
            }
            ArgItem::Flag {
                name: "--no-focus",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--no-focus", inline) {
                    return out;
                }
                focus = false;
            }
            ArgItem::Positional(other) if !other.starts_with('-') && explicit.is_none() => {
                explicit = Some(other);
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
    if explicit.is_some() && current_flag {
        return CliOutcome::UsageError("--pane and --current are mutually exclusive".into());
    }
    let Some(axis) = direction else {
        return CliOutcome::UsageError("--direction is required".into());
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let backend = ViewBackend::connect(ctx).await;
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let view = backend.get_view().await;
    let target_pane = match resolve_pane_target(explicit, current_flag, &doc, &view, ctx) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let loc = doc.pane(&target_pane).expect("target exists");
    let ws_id = loc.space.id.clone();
    let tab_id = loc.tab.id.clone();
    let (_, _, new_pane_id) = fresh_ids(&doc);
    let terminals = if needs_live_cwd(ctx, cwd) {
        load_terminal_map(&client, ctx.machine.as_deref(), loc.node.address()).await
    } else {
        std::collections::BTreeMap::new()
    };
    let resolved_cwd = resolve_new_cwd(
        ctx,
        &doc,
        &terminals,
        &view,
        cwd,
        Some(&target_pane),
        Some(&ws_id),
    );
    let spec = SpawnPaneSpec {
        workspace_id: &ws_id,
        tab_id: &tab_id,
        pane_id: &new_pane_id,
        cwd: resolved_cwd,
        user_env: &user_env,
        right_click,
        size: (view.area_width.max(2), view.area_height.max(1)),
    };
    let (target_c, new_c) = (target_pane.clone(), new_pane_id.clone());
    let ratio_val = ratio.unwrap_or(0.5);
    let (updated_doc, new_doc_addr) = match spawn_pane_terminal(
        &client,
        &backend,
        ctx,
        &spec,
        move |doc: &mut Document, addr: &str| {
            doc.split_pane_with_ratio(&target_c, axis, Node::terminal(&new_c, addr), ratio_val)
                .map(|_| ())
                .map_err(|e| match e {
                    doc::Error::NoPane(p) => {
                        ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{p}' not found"))
                    }
                    other => ApiErr::new(err::INVALID_ARGUMENT, other.to_string()),
                })
        },
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    if focus {
        let _ = backend
            .apply_view(
                ViewMutation::FocusPane {
                    space_id: ws_id.clone(),
                    tab_id: tab_id.clone(),
                    pane_id: new_pane_id.clone(),
                },
                &updated_doc,
            )
            .await;
    }
    let (view, terminals) = tokio::join!(
        backend.get_view(),
        load_terminal_map(&client, ctx.machine.as_deref(), Some(&new_doc_addr))
    );
    let info = build_pane_info(&updated_doc, &terminals, &view, &new_pane_id, now_ms());
    CliOutcome::ok_json(id, json!({ "type": "pane_info", "pane": info }))
}

async fn swap(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:swap";
    let mut direction = None;
    let mut pane = None;
    let mut current_flag = false;
    let mut source_pane = None;
    let mut target_pane = None;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--direction",
                inline,
            } => {
                let val = match cursor.take_value("--direction", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_direction(val) {
                    Some(d) => direction = Some(d),
                    None => {
                        return CliOutcome::UsageError(format!("invalid --direction '{val}'"));
                    }
                }
            }
            ArgItem::Flag {
                name: "--pane",
                inline,
            } => {
                pane = match cursor.take_value("--pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--current",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--current", inline) {
                    return out;
                }
                current_flag = true;
            }
            ArgItem::Flag {
                name: "--source-pane",
                inline,
            } => {
                source_pane = match cursor.take_value("--source-pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--target-pane",
                inline,
            } => {
                target_pane = match cursor.take_value("--target-pane", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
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
    if pane.is_some() && current_flag {
        return CliOutcome::UsageError("--pane and --current are mutually exclusive".into());
    }
    let has_dir = direction.is_some();
    let has_pair = source_pane.is_some() || target_pane.is_some();
    if has_dir == has_pair {
        return CliOutcome::UsageError(
            "specify either --direction OR both --source-pane and --target-pane".into(),
        );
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
    let view = backend.get_view().await;

    let (src_id, dst_id) = if let Some(dir) = direction {
        let src = match resolve_pane_target(pane, current_flag, &doc, &view, ctx) {
            Ok(p) => p,
            Err(e) => return e.into_outcome(id),
        };
        let loc = doc.pane(&src).expect("pane exists");
        let geom = build_tab_geom(&ctx.config, &view, loc.tab);
        let Some(dst) = geom.neighbor(&src, dir) else {
            let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
            return CliOutcome::ok_json(
                id,
                json!({
                    "type": "pane_swap",
                    "swap": {
                        "changed": false,
                        "reason": "no_neighbor",
                        "source_pane_id": src,
                        "target_pane_id": serde_json::Value::Null,
                        "focused_pane_id": src,
                        "layout": snap,
                    }
                }),
            );
        };
        (src, dst)
    } else {
        let (Some(s_raw), Some(t_raw)) = (source_pane, target_pane) else {
            return CliOutcome::UsageError(
                "both --source-pane and --target-pane are required".into(),
            );
        };
        let src = match canonical_id(s_raw, ctx.machine.as_deref()) {
            Ok(p) => p,
            Err(e) => return e.into_outcome(id),
        };
        let dst = match canonical_id(t_raw, ctx.machine.as_deref()) {
            Ok(p) => p,
            Err(e) => return e.into_outcome(id),
        };
        (src, dst)
    };

    let mut swap_reason = None;
    let src_c = src_id.clone();
    let dst_c = dst_id.clone();
    let (updated_doc, changed) =
        match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
            match doc.swap_panes(&src_c, &dst_c) {
                Ok(()) => Ok(true),
                Err(doc::Error::SamePane(_)) => {
                    swap_reason = Some("same_pane");
                    Ok(false)
                }
                Err(doc::Error::NoPane(_)) => {
                    swap_reason = Some("not_found");
                    Ok(false)
                }
                Err(doc::Error::OtherTab(_)) => {
                    swap_reason = Some("cross_tab");
                    Ok(false)
                }
                Err(e) => Err(ApiErr::new(err::INVALID_ARGUMENT, e.to_string())),
            }
        })
        .await
        {
            Ok(r) => r,
            Err(e) => return e.into_outcome(id),
        };
    let loc = updated_doc
        .pane(&src_id)
        .or_else(|| updated_doc.pane(&dst_id));
    let Some(loc) = loc else {
        return ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{src_id}' not found"))
            .into_outcome(id);
    };
    let snap = build_layout_snapshot(&ctx.config, &view, loc.space, loc.tab);
    let focused = snap.focused_pane_id.clone();
    CliOutcome::ok_json(
        id,
        json!({
            "type": "pane_swap",
            "swap": {
                "changed": changed,
                "reason": swap_reason,
                "source_pane_id": src_id,
                "target_pane_id": dst_id,
                "focused_pane_id": focused,
                "layout": snap,
            }
        }),
    )
}

async fn move_pane(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:move";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    let Some((raw_pane, flags)) = rest.split_first() else {
        return CliOutcome::UsageError(format!("pane move requires <pane_id>\n\n{HELP}"));
    };
    if let Err(out) = check_cross_machine(raw_pane, ctx.machine.as_deref(), id) {
        return out;
    }
    let pane_id = match canonical_id(raw_pane, ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let mut tab_target = None;
    let mut split_axis = None;
    let mut target_pane = None;
    let mut ratio: Option<f32> = None;
    let mut new_tab = false;
    let mut new_workspace = false;
    let mut workspace = None;
    let mut label = String::new();
    let mut tab_label = String::new();
    // Note: pane move defaults --focus = true (matching Herdr).
    let mut focus = true;
    let mut cursor = ArgCursor::new(flags);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--tab",
                inline,
            } => {
                let v = match cursor.take_value("--tab", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                if let Err(out) = check_cross_machine(v, ctx.machine.as_deref(), id) {
                    return out;
                }
                tab_target = Some(v.to_owned());
            }
            ArgItem::Flag {
                name: "--split",
                inline,
            } => {
                let v = match cursor.take_value("--split", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                match parse_split_axis(v) {
                    Some(a) => split_axis = Some(a),
                    None => return CliOutcome::UsageError(format!("invalid --split '{v}'")),
                }
            }
            ArgItem::Flag {
                name: "--target-pane",
                inline,
            } => {
                let v = match cursor.take_value("--target-pane", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                if let Err(out) = check_cross_machine(v, ctx.machine.as_deref(), id) {
                    return out;
                }
                target_pane = Some(v.to_owned());
            }
            ArgItem::Flag {
                name: "--ratio",
                inline,
            } => {
                let v = match cursor.take_value("--ratio", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                ratio = match parse_ratio(v) {
                    Ok(r) => Some(r),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--new-tab",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--new-tab", inline) {
                    return out;
                }
                new_tab = true;
            }
            ArgItem::Flag {
                name: "--new-workspace",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--new-workspace", inline) {
                    return out;
                }
                new_workspace = true;
            }
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                let v = match cursor.take_value("--workspace", inline) {
                    Ok(v) => v,
                    Err(out) => return out,
                };
                if let Err(out) = check_cross_machine(v, ctx.machine.as_deref(), id) {
                    return out;
                }
                workspace = Some(v.to_owned());
            }
            ArgItem::Flag {
                name: "--label",
                inline,
            } => match cursor.take_value("--label", inline) {
                Ok(v) => v.clone_into(&mut label),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--tab-label",
                inline,
            } => match cursor.take_value("--tab-label", inline) {
                Ok(v) => v.clone_into(&mut tab_label),
                Err(out) => return out,
            },
            ArgItem::Flag {
                name: "--focus",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--focus", inline) {
                    return out;
                }
                focus = true;
            }
            ArgItem::Flag {
                name: "--no-focus",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--no-focus", inline) {
                    return out;
                }
                focus = false;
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
    let modes = u8::from(tab_target.is_some()) + u8::from(new_tab) + u8::from(new_workspace);
    if modes != 1 {
        return CliOutcome::UsageError(
            "specify exactly one of --tab, --new-tab, or --new-workspace".into(),
        );
    }
    if tab_target.is_some() && split_axis.is_none() {
        return CliOutcome::UsageError("--tab requires --split right|down".into());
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
    let Some(src_loc) = doc.pane(&pane_id) else {
        return ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{pane_id}' not found"))
            .into_outcome(id);
    };
    let prev_ws = src_loc.space.id.clone();
    let prev_tab = src_loc.tab.id.clone();
    let prev_folder = src_loc.space.folder.clone();
    let doc_addr = src_loc.node.address().map(str::to_owned);
    let view = backend.get_view().await;
    let src_layout = build_layout_snapshot(&ctx.config, &view, src_loc.space, src_loc.tab);

    let (fresh_ws, fresh_tab, _) = fresh_ids(&doc);
    let pane_c = pane_id.clone();
    let (updated_doc, outcome) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        if let Some(tab_id) = &tab_target {
            let tab_id = canonical_id(tab_id, ctx.machine.as_deref())?;
            let tp = target_pane
                .as_deref()
                .map(|t| canonical_id(t, ctx.machine.as_deref()))
                .transpose()?;
            match doc.move_pane_to_tab(
                &pane_c,
                &tab_id,
                tp.as_deref(),
                split_axis.unwrap_or(doc::Axis::Row),
                ratio,
            ) {
                Ok(m) => Ok(Ok(m)),
                Err(doc::Error::SameTab(_)) => Ok(Err("same_tab")),
                Err(doc::Error::NoTab(_)) => Err(ApiErr::new(
                    err::TAB_NOT_FOUND,
                    format!("tab '{tab_id}' not found"),
                )),
                Err(e) => Err(ApiErr::new(err::INVALID_ARGUMENT, e.to_string())),
            }
        } else if new_tab {
            let ws = workspace
                .as_deref()
                .map(|w| canonical_id(w, ctx.machine.as_deref()))
                .transpose()?;
            match doc.move_pane_to_new_tab(&pane_c, ws.as_deref(), &fresh_tab, &label) {
                Ok(m) => Ok(Ok(m)),
                Err(doc::Error::SameTab(_)) => Ok(Err("same_tab")),
                Err(doc::Error::NoSpace(s)) => Err(ApiErr::new(
                    err::WORKSPACE_NOT_FOUND,
                    format!("workspace '{s}' not found"),
                )),
                Err(e) => Err(ApiErr::new(err::INVALID_ARGUMENT, e.to_string())),
            }
        } else {
            match doc.move_pane_to_new_workspace(
                &pane_c,
                &fresh_ws,
                &label,
                &prev_folder,
                &fresh_tab,
                &tab_label,
            ) {
                Ok(m) => Ok(Ok(m)),
                Err(e) => Err(ApiErr::new(err::INVALID_ARGUMENT, e.to_string())),
            }
        }
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };

    let moved = match outcome {
        Ok(m) => m,
        Err(reason) => {
            let terminals =
                load_terminal_map(&client, ctx.machine.as_deref(), doc_addr.as_deref()).await;
            let pane_info = build_pane_info(&updated_doc, &terminals, &view, &pane_id, now_ms());
            return CliOutcome::ok_json(
                id,
                json!({
                    "type": "pane_move",
                    "move_result": {
                        "changed": false,
                        "reason": reason,
                        "previous_pane_id": pane_id,
                        "previous_workspace_id": prev_ws,
                        "previous_tab_id": prev_tab,
                        "pane": pane_info,
                        "source_layout": src_layout,
                        "target_layout": src_layout,
                        "focused_pane_id": pane_id,
                    }
                }),
            );
        }
    };

    let new_loc = updated_doc.pane(&pane_id).expect("moved pane exists");
    let new_ws = new_loc.space.id.clone();
    let new_tab = new_loc.tab.id.clone();
    if let Some(addr) = &doc_addr {
        let _ = client
            .label(
                &hc_address(addr, ctx.machine.as_deref()),
                [
                    ("herdr.space", new_ws.as_str()),
                    ("herdr.tab", new_tab.as_str()),
                ],
            )
            .await;
    }
    if let Some(closed_ws) = &moved.closed_space {
        gc_workspace_meta(
            &client,
            ctx.machine.as_deref(),
            std::slice::from_ref(closed_ws),
        )
        .await;
    }
    if focus {
        let _ = backend
            .apply_view(
                ViewMutation::FocusPane {
                    space_id: new_ws.clone(),
                    tab_id: new_tab.clone(),
                    pane_id: pane_id.clone(),
                },
                &updated_doc,
            )
            .await;
    }
    let (view, terminals, meta_res) = tokio::join!(
        backend.get_view(),
        load_terminal_map(&client, ctx.machine.as_deref(), doc_addr.as_deref()),
        load_meta(&client, ctx.machine.as_deref())
    );
    let (meta, _) = meta_res.unwrap_or_default();
    let home = ctx.env_var("HOME").unwrap_or_default();
    let now = now_ms();
    let new_loc = updated_doc.pane(&pane_id).expect("moved pane exists");
    let target_layout = build_layout_snapshot(&ctx.config, &view, new_loc.space, new_loc.tab);
    let pane_info = build_pane_info(&updated_doc, &terminals, &view, &pane_id, now);
    let created_workspace = moved.created_space.as_deref().and_then(|wid| {
        let (idx, sp) = updated_doc
            .spaces
            .iter()
            .enumerate()
            .find(|(_, s)| s.id == wid)?;
        let bctx = WorkspaceBuildCtx {
            doc: &updated_doc,
            terminals: &terminals,
            meta: &meta,
            view: &view,
            home: &home,
            now_ms: now,
        };
        Some(build_workspace_info(&bctx, sp, idx + 1, None))
    });
    let created_tab = moved.created_tab.as_deref().and_then(|tid| {
        let sp = updated_doc.space_of(tid)?;
        let tb = sp.tab(tid)?;
        Some(build_tab_info(&updated_doc, &terminals, &view, sp, tb))
    });
    let focused_pane_id = if focus {
        pane_id.clone()
    } else {
        target_layout.focused_pane_id.clone()
    };
    CliOutcome::ok_json(
        id,
        json!({
            "type": "pane_move",
            "move_result": {
                "changed": true,
                "reason": serde_json::Value::Null,
                "previous_pane_id": pane_id,
                "previous_workspace_id": prev_ws,
                "previous_tab_id": prev_tab,
                "pane": pane_info,
                "source_layout": src_layout,
                "target_layout": target_layout,
                "created_workspace": created_workspace,
                "created_tab": created_tab,
                "closed_workspace_id": moved.closed_space,
                "closed_tab_id": moved.closed_tab,
                "focused_pane_id": focused_pane_id,
            }
        }),
    )
}

async fn close(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:pane:close";
    if rest
        .first()
        .is_some_and(|a| matches!(a.as_str(), "-h" | "--help"))
    {
        return CliOutcome::Help(HELP.to_owned());
    }
    if rest.len() != 1 {
        return CliOutcome::UsageError(format!("pane close requires <pane_id>\n\n{HELP}"));
    }
    let pane_id = match canonical_id(&rest[0], ctx.machine.as_deref()) {
        Ok(p) => p,
        Err(e) => return e.into_outcome(id),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let pane_c = pane_id.clone();
    let (_, closed) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        doc.close_pane(&pane_c).map_err(|e| match e {
            doc::Error::NotClosable(_) => ApiErr::new(err::NOT_CLOSABLE, e.to_string()),
            doc::Error::NoPane(_) => {
                ApiErr::new(err::PANE_NOT_FOUND, format!("pane '{pane_c}' not found"))
            }
            other => ApiErr::new(err::HC_ERROR, other.to_string()),
        })
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    for addr in closed.terminals {
        let _ = client
            .kill(&hc_address(&addr, ctx.machine.as_deref()))
            .await;
    }
    if let Some(ws) = closed.space {
        gc_workspace_meta(&client, ctx.machine.as_deref(), &[ws]).await;
    }
    CliOutcome::Silent
}
