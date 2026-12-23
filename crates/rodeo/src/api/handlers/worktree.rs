use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use doc::{Document, Node, Tab};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::backend::ViewBackend;
use crate::api::hc_ops::{
    ApiErr, SpawnPaneSpec, WorkspaceBuildCtx, build_pane_info, build_tab_info,
    build_workspace_info, canonical_id, connect_hc, doc_edit_cas, fresh_ids, gc_workspace_meta,
    hc_address, load_doc, load_meta, load_space_terminals, load_spaces_first_terminals,
    load_terminal, load_terminal_map, resolve_local_path, space_cwd, spawn_pane_terminal,
    workspace_worktree_info,
};
use crate::api::metadata::now_ms;
use crate::api::schema::WorktreeInfo;
use crate::api::{ArgCursor, ArgItem, CliContext, CliOutcome, ViewMutation, err};
use crate::terminal_env;
use crate::worktree as wt;

const HELP: &str = "usage:
  rodeo worktree list [--workspace ID | --cwd PATH] [--trust-repository]
  rodeo worktree create [--workspace ID | --cwd PATH] [--branch NAME] [--base REF] [--path PATH] [--label TEXT] [--focus] [--no-focus] [--trust-repository]
  rodeo worktree open [--workspace ID | --cwd PATH] (--path PATH | --branch NAME) [--label TEXT] [--focus] [--no-focus] [--trust-repository]
  rodeo worktree remove --workspace ID [--force] [--trust-repository]";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WorktreeSourceInfo {
    repo_key: String,
    repo_name: String,
    repo_root: String,
    source_checkout_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_workspace_id: Option<String>,
}

pub async fn handle(ctx: &CliContext, args: &[String]) -> CliOutcome {
    let Some((sub, rest)) = args.split_first() else {
        return CliOutcome::UsageError(HELP.to_owned());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return CliOutcome::Help(HELP.to_owned());
    }
    match sub.as_str() {
        "list" => list(ctx, rest).await,
        "create" => create(ctx, rest).await,
        "open" => open(ctx, rest).await,
        "remove" => remove(ctx, rest).await,
        other => CliOutcome::UsageError(format!("unknown worktree subcommand: {other}\n\n{HELP}")),
    }
}

fn normalize_match_path(ctx: &CliContext, raw: &str, remote_home: &str) -> String {
    if ctx.machine.is_none() {
        let resolved = resolve_local_path(ctx, raw);
        return std::fs::canonicalize(&resolved)
            .map(|canon| canon.to_string_lossy().into_owned())
            .unwrap_or(resolved);
    }
    terminal_env::expand(raw, remote_home)
        .trim_end_matches('/')
        .to_owned()
}

fn validate_remote_path(ctx: &CliContext, path: &str) -> Result<(), String> {
    if ctx.machine.is_some() && !(path.starts_with('/') || path == "~" || path.starts_with("~/")) {
        return Err(format!(
            "remote worktree path '{path}' must be absolute, '~', or start with '~/'"
        ));
    }
    Ok(())
}

async fn resolve_source(
    client: &hc::Client,
    ctx: &CliContext,
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    workspace: Option<&str>,
    cwd: Option<&str>,
    trust: bool,
) -> Result<(wt::Repo, WorktreeSourceInfo), ApiErr> {
    let (source_ws, target_cwd) = match (workspace, cwd) {
        (Some(_), Some(_)) => {
            return Err(ApiErr::new(
                err::INVALID_ARGUMENT,
                "--workspace and --cwd are mutually exclusive",
            ));
        }
        (Some(ws), None) => {
            let ws_id = canonical_id(ws, ctx.machine.as_deref())?;
            let Some(space) = doc.space(&ws_id) else {
                return Err(ApiErr::new(
                    err::WORKSPACE_NOT_FOUND,
                    format!("workspace '{ws_id}' not found"),
                ));
            };
            let cwd = space_cwd(space, terminals)
                .ok_or_else(|| ApiErr::new(err::NOT_GIT_WORKTREE, "workspace has no directory"))?;
            (Some(ws_id), cwd)
        }
        (None, Some(path)) => {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                return Err(ApiErr::new(err::INVALID_ARGUMENT, "--cwd cannot be empty"));
            }
            if let Err(msg) = validate_remote_path(ctx, trimmed) {
                return Err(ApiErr::new(err::INVALID_ARGUMENT, msg));
            }
            let resolved = if ctx.machine.is_none() {
                resolve_local_path(ctx, trimmed)
            } else {
                trimmed.to_owned()
            };
            (None, resolved)
        }
        (None, None) => {
            let cwd = if ctx.machine.is_none() {
                std::env::current_dir()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            } else {
                None
            }
            .ok_or_else(|| ApiErr::new(err::INVALID_ARGUMENT, "specify --workspace or --cwd"))?;
            (None, cwd)
        }
    };

    let exec = client
        .exec(&wt::look_params(target_cwd, ctx.machine.clone(), trust))
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, e.to_string()))?;
    if matches!(exec.code, Some(3 | 4)) {
        return Err(ApiErr::new(
            err::NOT_GIT_WORKTREE,
            "not in a Git repository",
        ));
    }
    if !exec.success() {
        return Err(ApiErr::new(
            err::NOT_GIT_WORKTREE,
            wt::exec_failure(&exec, "git worktree list"),
        ));
    }
    let repo = wt::parse_look(&String::from_utf8_lossy(&exec.stdout))
        .ok_or_else(|| ApiErr::new(err::NOT_GIT_WORKTREE, "cannot parse git worktree output"))?;
    let source = WorktreeSourceInfo {
        repo_key: repo.key(),
        repo_name: repo.name().to_owned(),
        repo_root: repo.main.clone(),
        source_checkout_path: repo.top.clone(),
        source_workspace_id: source_ws,
    };
    Ok((repo, source))
}

fn space_places(
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
) -> Vec<(String, String)> {
    doc.spaces
        .iter()
        .filter_map(|s| Some((s.id.clone(), space_cwd(s, terminals)?)))
        .collect()
}

fn to_worktree_info(
    checkout: &wt::Checkout,
    repo: &wt::Repo,
    places: &[(String, String)],
) -> WorktreeInfo {
    let open = wt::shown_in(&checkout.path, &repo.checkouts, places).map(str::to_owned);
    let label = checkout
        .branch
        .clone()
        .unwrap_or_else(|| wt::folder_name(&checkout.path).to_owned());
    WorktreeInfo {
        path: checkout.path.clone(),
        branch: checkout.branch.clone(),
        is_bare: checkout.bare,
        is_detached: checkout.detached,
        is_prunable: checkout.prunable,
        is_linked_worktree: checkout.path != repo.main,
        open_workspace_id: open,
        label,
    }
}

async fn list(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:worktree:list";
    let mut workspace = None;
    let mut cwd = None;
    let mut trust = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                workspace = match cursor.take_value("--workspace", inline) {
                    Ok(v) => Some(v),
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
                name: "--trust-repository",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--trust-repository", inline) {
                    return out;
                }
                trust = true;
            }
            ArgItem::Flag {
                name: "--json",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--json", inline) {
                    return out;
                }
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for worktree list: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for worktree list: {other}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!(
                    "unexpected '--' for worktree list\n\n{HELP}"
                ));
            }
        }
    }
    if workspace.is_some() && cwd.is_some() {
        return CliOutcome::UsageError("--workspace and --cwd are mutually exclusive".into());
    }
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_spaces_first_terminals(&client, ctx.machine.as_deref(), &doc).await;
    let (repo, source) =
        match resolve_source(&client, ctx, &doc, &terminals, workspace, cwd, trust).await {
            Ok(r) => r,
            Err(e) => return e.into_outcome(id),
        };
    if repo.linked() {
        return ApiErr::new(
            err::LINKED_WORKTREE_SOURCE,
            "worktree list must start from the repo parent workspace",
        )
        .into_outcome(id);
    }
    let places = space_places(&doc, &terminals);
    let worktrees: Vec<WorktreeInfo> = repo
        .checkouts
        .iter()
        .map(|c| to_worktree_info(c, &repo, &places))
        .collect();
    CliOutcome::ok_json(
        id,
        json!({ "type": "worktree_list", "source": source, "worktrees": worktrees }),
    )
}

struct CreateOpts<'a> {
    workspace: Option<&'a str>,
    cwd: Option<&'a str>,
    branch: Option<String>,
    base: Option<String>,
    path: Option<String>,
    label: String,
    focus: bool,
    trust: bool,
}

fn parse_create_opts(rest: &[String]) -> Result<CreateOpts<'_>, CliOutcome> {
    let mut opts = CreateOpts {
        workspace: None,
        cwd: None,
        branch: None,
        base: None,
        path: None,
        label: String::new(),
        focus: false,
        trust: false,
    };
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return Err(CliOutcome::Help(HELP.to_owned())),
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                opts.workspace = Some(cursor.take_value("--workspace", inline)?);
            }
            ArgItem::Flag {
                name: "--cwd",
                inline,
            } => {
                opts.cwd = Some(cursor.take_value("--cwd", inline)?);
            }
            ArgItem::Flag {
                name: "--branch",
                inline,
            } => {
                opts.branch = Some(cursor.take_value("--branch", inline)?.to_owned());
            }
            ArgItem::Flag {
                name: "--base",
                inline,
            } => {
                opts.base = Some(cursor.take_value("--base", inline)?.to_owned());
            }
            ArgItem::Flag {
                name: "--path",
                inline,
            } => {
                opts.path = Some(cursor.take_value("--path", inline)?.to_owned());
            }
            ArgItem::Flag {
                name: "--label",
                inline,
            } => {
                cursor
                    .take_value("--label", inline)?
                    .clone_into(&mut opts.label);
            }
            ArgItem::Flag {
                name: "--focus",
                inline,
            } => {
                ArgCursor::expect_no_value("--focus", inline)?;
                opts.focus = true;
            }
            ArgItem::Flag {
                name: "--no-focus",
                inline,
            } => {
                ArgCursor::expect_no_value("--no-focus", inline)?;
                opts.focus = false;
            }
            ArgItem::Flag {
                name: "--trust-repository",
                inline,
            } => {
                ArgCursor::expect_no_value("--trust-repository", inline)?;
                opts.trust = true;
            }
            ArgItem::Flag {
                name: "--json",
                inline,
            } => {
                ArgCursor::expect_no_value("--json", inline)?;
            }
            ArgItem::Flag { name, .. } => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument for worktree create: {name}\n\n{HELP}"
                )));
            }
            ArgItem::Positional(other) => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument for worktree create: {other}\n\n{HELP}"
                )));
            }
            ArgItem::Separator => {
                return Err(CliOutcome::UsageError(format!(
                    "unexpected '--' for worktree create\n\n{HELP}"
                )));
            }
        }
    }
    Ok(opts)
}

async fn create(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:worktree:create";
    let CreateOpts {
        workspace,
        cwd,
        branch,
        base,
        path,
        label,
        focus,
        trust,
    } = match parse_create_opts(rest) {
        Ok(o) => o,
        Err(out) => return out,
    };
    if workspace.is_some() && cwd.is_some() {
        return CliOutcome::UsageError("--workspace and --cwd are mutually exclusive".into());
    }
    if let Some(b) = &branch
        && let Err(msg) = wt::validate_git_arg("--branch", b)
    {
        return CliOutcome::UsageError(msg);
    }
    if let Some(b) = &base
        && let Err(msg) = wt::validate_git_arg("--base", b)
    {
        return CliOutcome::UsageError(msg);
    }
    if let Some(p) = &path {
        let trimmed = p.trim();
        if let Err(msg) = wt::validate_git_arg("--path", trimmed) {
            return CliOutcome::UsageError(msg);
        }
        if let Err(msg) = validate_remote_path(ctx, trimmed) {
            return CliOutcome::UsageError(msg);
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
    let terminals = if let Some(ws_raw) = workspace
        && let Ok(ws_id) = canonical_id(ws_raw, ctx.machine.as_deref())
        && let Some(space) = doc.space(&ws_id)
    {
        load_terminal_map(
            &client,
            ctx.machine.as_deref(),
            space.first_terminal().and_then(Node::address),
        )
        .await
    } else {
        BTreeMap::new()
    };
    let (repo, _) =
        match resolve_source(&client, ctx, &doc, &terminals, workspace, cwd, trust).await {
            Ok(r) => r,
            Err(e) => return e.into_outcome(id),
        };
    if repo.linked() {
        return ApiErr::new(
            err::LINKED_WORKTREE_SOURCE,
            "new worktree must start from the repo parent workspace",
        )
        .into_outcome(id);
    }

    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
    let branch_name = branch.unwrap_or_else(|| wt::generated_branch(seed));
    let checkout_path = match path {
        Some(p) if ctx.machine.is_none() => resolve_local_path(ctx, p.trim()),
        Some(p) => terminal_env::expand(p.trim(), &repo.home),
        None => {
            let root = wt::worktree_root(&ctx.config.worktrees.directory, &repo.home);
            wt::checkout_path(&root, repo.name(), &branch_name)
        }
    };

    let exec = match client
        .exec(&wt::add_params(
            repo.main.clone(),
            repo.top.clone(),
            branch_name.clone(),
            checkout_path.clone(),
            base,
            ctx.machine.clone(),
            trust,
        ))
        .await
    {
        Ok(e) => e,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    if !exec.success() {
        return ApiErr::new(err::HC_ERROR, wt::exec_failure(&exec, "git worktree add"))
            .into_outcome(id);
    }

    let view = backend.get_view().await;
    let (ws_id, tab_id, pane_id) = fresh_ids(&doc);
    let spec = SpawnPaneSpec {
        workspace_id: &ws_id,
        tab_id: &tab_id,
        pane_id: &pane_id,
        cwd: Some(checkout_path.clone()),
        user_env: &[],
        right_click: None,
        size: (view.area_width.max(2), view.area_height.max(1)),
    };
    let (ws_c, tab_c, pane_c, label_c, path_c) = (
        ws_id.clone(),
        tab_id.clone(),
        pane_id.clone(),
        label,
        checkout_path.clone(),
    );
    let (updated_doc, new_doc_addr) = match spawn_pane_terminal(
        &client,
        &backend,
        ctx,
        &spec,
        move |doc: &mut Document, addr: &str| {
            doc.new_space(
                &ws_c,
                &label_c,
                &path_c,
                Tab::new(&tab_c, "", Node::terminal(&pane_c, addr)),
            )
            .map_err(|e| ApiErr::new(err::HC_ERROR, e.to_string()))
        },
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            let _ = client
                .exec(&wt::remove_params(
                    repo.main.clone(),
                    checkout_path.clone(),
                    true,
                    ctx.machine.clone(),
                    trust,
                ))
                .await;
            return e.into_outcome(id);
        }
    };
    if focus {
        let _ = backend
            .apply_view(
                ViewMutation::FocusPane {
                    space_id: ws_id.clone(),
                    tab_id: tab_id.clone(),
                    pane_id: pane_id.clone(),
                },
                &updated_doc,
            )
            .await;
    }
    let (view, terminals, meta_res) = tokio::join!(
        backend.get_view(),
        load_terminal_map(&client, ctx.machine.as_deref(), Some(&new_doc_addr)),
        load_meta(&client, ctx.machine.as_deref())
    );
    let (meta, _) = meta_res.unwrap_or_default();
    let home = ctx.env_var("HOME").unwrap_or_default();
    let now = now_ms();
    let bctx = WorkspaceBuildCtx {
        doc: &updated_doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now,
    };
    let number = updated_doc
        .spaces
        .iter()
        .position(|s| s.id == ws_id)
        .map_or(1, |idx| idx + 1);
    let space = updated_doc.space(&ws_id).expect("space exists");
    let tab = space.tab(&tab_id).expect("tab exists");
    let ws_wt = workspace_worktree_info(&repo, &checkout_path, true);
    let ws_info = build_workspace_info(&bctx, space, number, Some(ws_wt));
    let tab_info = build_tab_info(&updated_doc, &terminals, &view, space, tab);
    let pane_info = build_pane_info(&updated_doc, &terminals, &view, &pane_id, now);
    let checkout_info = WorktreeInfo {
        path: checkout_path,
        branch: Some(branch_name.clone()),
        is_bare: false,
        is_detached: false,
        is_prunable: false,
        is_linked_worktree: true,
        open_workspace_id: Some(ws_id),
        label: branch_name,
    };
    CliOutcome::ok_json(
        id,
        json!({
            "type": "worktree_created",
            "workspace": ws_info,
            "tab": tab_info,
            "root_pane": pane_info,
            "worktree": checkout_info,
        }),
    )
}

struct OpenOpts<'a> {
    workspace: Option<&'a str>,
    cwd: Option<&'a str>,
    path: Option<&'a str>,
    branch: Option<&'a str>,
    label: String,
    focus: bool,
    trust: bool,
}

fn parse_open_opts(rest: &[String]) -> Result<OpenOpts<'_>, CliOutcome> {
    let mut opts = OpenOpts {
        workspace: None,
        cwd: None,
        path: None,
        branch: None,
        label: String::new(),
        focus: false,
        trust: false,
    };
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return Err(CliOutcome::Help(HELP.to_owned())),
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                opts.workspace = Some(cursor.take_value("--workspace", inline)?);
            }
            ArgItem::Flag {
                name: "--cwd",
                inline,
            } => {
                opts.cwd = Some(cursor.take_value("--cwd", inline)?);
            }
            ArgItem::Flag {
                name: "--path",
                inline,
            } => {
                opts.path = Some(cursor.take_value("--path", inline)?);
            }
            ArgItem::Flag {
                name: "--branch",
                inline,
            } => {
                opts.branch = Some(cursor.take_value("--branch", inline)?);
            }
            ArgItem::Flag {
                name: "--label",
                inline,
            } => {
                cursor
                    .take_value("--label", inline)?
                    .clone_into(&mut opts.label);
            }
            ArgItem::Flag {
                name: "--focus",
                inline,
            } => {
                ArgCursor::expect_no_value("--focus", inline)?;
                opts.focus = true;
            }
            ArgItem::Flag {
                name: "--no-focus",
                inline,
            } => {
                ArgCursor::expect_no_value("--no-focus", inline)?;
                opts.focus = false;
            }
            ArgItem::Flag {
                name: "--trust-repository",
                inline,
            } => {
                ArgCursor::expect_no_value("--trust-repository", inline)?;
                opts.trust = true;
            }
            ArgItem::Flag {
                name: "--json",
                inline,
            } => {
                ArgCursor::expect_no_value("--json", inline)?;
            }
            ArgItem::Flag { name, .. } => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument for worktree open: {name}\n\n{HELP}"
                )));
            }
            ArgItem::Positional(other) => {
                return Err(CliOutcome::UsageError(format!(
                    "unknown argument for worktree open: {other}\n\n{HELP}"
                )));
            }
            ArgItem::Separator => {
                return Err(CliOutcome::UsageError(format!(
                    "unexpected '--' for worktree open\n\n{HELP}"
                )));
            }
        }
    }
    Ok(opts)
}

async fn open(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:worktree:open";
    let OpenOpts {
        workspace,
        cwd,
        path,
        branch,
        label,
        focus,
        trust,
    } = match parse_open_opts(rest) {
        Ok(o) => o,
        Err(out) => return out,
    };
    if workspace.is_some() && cwd.is_some() {
        return CliOutcome::UsageError("--workspace and --cwd are mutually exclusive".into());
    }
    if path.is_some() == branch.is_some() {
        return CliOutcome::UsageError("specify exactly one of --path or --branch".into());
    }
    if let Some(p) = path
        && let Err(msg) = validate_remote_path(ctx, p.trim())
    {
        return CliOutcome::UsageError(msg);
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
    let mut terminals = load_spaces_first_terminals(&client, ctx.machine.as_deref(), &doc).await;
    let (repo, _) =
        match resolve_source(&client, ctx, &doc, &terminals, workspace, cwd, trust).await {
            Ok(r) => r,
            Err(e) => return e.into_outcome(id),
        };
    if repo.linked() {
        return ApiErr::new(
            err::LINKED_WORKTREE_SOURCE,
            "open worktree must start from the repo parent workspace",
        )
        .into_outcome(id);
    }
    let norm_path = path.map(|p| normalize_match_path(ctx, p, &repo.home));
    let Some(checkout) = repo.checkouts.iter().find(|c| {
        if let Some(p) = &norm_path {
            let cp = normalize_match_path(ctx, &c.path, &repo.home);
            &cp == p || c.path.trim_end_matches('/') == p.trim_end_matches('/')
        } else {
            c.branch.as_deref() == branch
        }
    }) else {
        return ApiErr::new(err::WORKTREE_NOT_FOUND, "worktree not found").into_outcome(id);
    };
    if checkout.bare || checkout.prunable {
        return ApiErr::new(
            err::WORKTREE_NOT_FOUND,
            "cannot open a bare or prunable worktree",
        )
        .into_outcome(id);
    }

    let places = space_places(&doc, &terminals);
    if let Some(existing_ws) = wt::shown_in(&checkout.path, &repo.checkouts, &places) {
        let existing_ws = existing_ws.to_owned();
        if focus {
            let _ = backend
                .apply_view(
                    ViewMutation::FocusSpace {
                        space_id: existing_ws.clone(),
                    },
                    &doc,
                )
                .await;
        }
        let (idx, space) = doc
            .spaces
            .iter()
            .enumerate()
            .find(|(_, s)| s.id == existing_ws)
            .expect("existing space");
        let (view, meta_res, ws_terminals) = tokio::join!(
            backend.get_view(),
            load_meta(&client, ctx.machine.as_deref()),
            load_space_terminals(&client, ctx.machine.as_deref(), space)
        );
        let (meta, _) = meta_res.unwrap_or_default();
        let home = ctx.env_var("HOME").unwrap_or_default();
        let now = now_ms();
        let bctx = WorkspaceBuildCtx {
            doc: &doc,
            terminals: &ws_terminals,
            meta: &meta,
            view: &view,
            home: &home,
            now_ms: now,
        };
        let tab = &space.tabs[0];
        let root_pane = tab
            .panes()
            .first()
            .map(|p| p.id.clone())
            .unwrap_or_default();
        let ws_wt = workspace_worktree_info(&repo, &checkout.path, checkout.path != repo.main);
        return CliOutcome::ok_json(
            id,
            json!({
                "type": "worktree_opened",
                "workspace": build_workspace_info(&bctx, space, idx + 1, Some(ws_wt)),
                "tab": build_tab_info(&doc, &ws_terminals, &view, space, tab),
                "root_pane": build_pane_info(&doc, &ws_terminals, &view, &root_pane, now),
                "worktree": to_worktree_info(checkout, &repo, &places),
                "already_open": true,
            }),
        );
    }

    let view = backend.get_view().await;
    let (ws_id, tab_id, pane_id) = fresh_ids(&doc);
    let spec = SpawnPaneSpec {
        workspace_id: &ws_id,
        tab_id: &tab_id,
        pane_id: &pane_id,
        cwd: Some(checkout.path.clone()),
        user_env: &[],
        right_click: None,
        size: (view.area_width.max(2), view.area_height.max(1)),
    };
    let (ws_c, tab_c, pane_c, path_c) = (
        ws_id.clone(),
        tab_id.clone(),
        pane_id.clone(),
        checkout.path.clone(),
    );
    let (updated_doc, new_doc_addr) = match spawn_pane_terminal(
        &client,
        &backend,
        ctx,
        &spec,
        move |doc: &mut Document, addr: &str| {
            doc.new_space(
                &ws_c,
                &label,
                &path_c,
                Tab::new(&tab_c, "", Node::terminal(&pane_c, addr)),
            )
            .map_err(|e| ApiErr::new(err::HC_ERROR, e.to_string()))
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
                    pane_id: pane_id.clone(),
                },
                &updated_doc,
            )
            .await;
    }
    let (view, new_term, meta_res) = tokio::join!(
        backend.get_view(),
        load_terminal(&client, ctx.machine.as_deref(), &new_doc_addr),
        load_meta(&client, ctx.machine.as_deref())
    );
    if let Some(term) = new_term {
        terminals.insert(new_doc_addr, term);
    }
    let (meta, _) = meta_res.unwrap_or_default();
    let home = ctx.env_var("HOME").unwrap_or_default();
    let now = now_ms();
    let bctx = WorkspaceBuildCtx {
        doc: &updated_doc,
        terminals: &terminals,
        meta: &meta,
        view: &view,
        home: &home,
        now_ms: now,
    };
    let number = updated_doc
        .spaces
        .iter()
        .position(|s| s.id == ws_id)
        .map_or(1, |idx| idx + 1);
    let space = updated_doc.space(&ws_id).expect("space exists");
    let tab = space.tab(&tab_id).expect("tab exists");
    let places = space_places(&updated_doc, &terminals);
    let ws_wt = workspace_worktree_info(&repo, &checkout.path, checkout.path != repo.main);
    CliOutcome::ok_json(
        id,
        json!({
            "type": "worktree_opened",
            "workspace": build_workspace_info(&bctx, space, number, Some(ws_wt)),
            "tab": build_tab_info(&updated_doc, &terminals, &view, space, tab),
            "root_pane": build_pane_info(&updated_doc, &terminals, &view, &pane_id, now),
            "worktree": to_worktree_info(checkout, &repo, &places),
            "already_open": false,
        }),
    )
}

async fn remove(ctx: &CliContext, rest: &[String]) -> CliOutcome {
    let id = "cli:worktree:remove";
    let mut workspace = None;
    let mut force = false;
    let mut trust = false;
    let mut cursor = ArgCursor::new(rest);
    while let Some(item) = cursor.next_item() {
        match item {
            ArgItem::Help => return CliOutcome::Help(HELP.to_owned()),
            ArgItem::Flag {
                name: "--workspace",
                inline,
            } => {
                workspace = match cursor.take_value("--workspace", inline) {
                    Ok(v) => Some(v),
                    Err(out) => return out,
                };
            }
            ArgItem::Flag {
                name: "--force",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--force", inline) {
                    return out;
                }
                force = true;
            }
            ArgItem::Flag {
                name: "--trust-repository",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--trust-repository", inline) {
                    return out;
                }
                trust = true;
            }
            ArgItem::Flag {
                name: "--json",
                inline,
            } => {
                if let Err(out) = ArgCursor::expect_no_value("--json", inline) {
                    return out;
                }
            }
            ArgItem::Flag { name, .. } => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for worktree remove: {name}\n\n{HELP}"
                ));
            }
            ArgItem::Positional(other) => {
                return CliOutcome::UsageError(format!(
                    "unknown argument for worktree remove: {other}\n\n{HELP}"
                ));
            }
            ArgItem::Separator => {
                return CliOutcome::UsageError(format!(
                    "unexpected '--' for worktree remove\n\n{HELP}"
                ));
            }
        }
    }
    let Some(ws_raw) = workspace else {
        return CliOutcome::UsageError("--workspace is required".into());
    };
    let ws_id = match canonical_id(ws_raw, ctx.machine.as_deref()) {
        Ok(id) => id,
        Err(e) => return e.into_outcome(id),
    };
    let client = match connect_hc(ctx).await {
        Ok(c) => c,
        Err(e) => return e.into_outcome(id),
    };
    let (doc, _) = match load_doc(&client, ctx.machine.as_deref()).await {
        Ok(d) => d,
        Err(e) => return e.into_outcome(id),
    };
    let terminals = load_terminal_map(
        &client,
        ctx.machine.as_deref(),
        doc.space(&ws_id)
            .and_then(|s| s.first_terminal())
            .and_then(Node::address),
    )
    .await;
    let (repo, _) =
        match resolve_source(&client, ctx, &doc, &terminals, Some(&ws_id), None, trust).await {
            Ok(r) => r,
            Err(e) => return e.into_outcome(id),
        };
    if !repo.linked() {
        return ApiErr::new(
            err::NOT_LINKED_WORKTREE,
            "workspace is not a linked git worktree checkout",
        )
        .into_outcome(id);
    }

    let exec = match client
        .exec(&wt::remove_params(
            repo.main.clone(),
            repo.top.clone(),
            force,
            ctx.machine.clone(),
            trust,
        ))
        .await
    {
        Ok(e) => e,
        Err(e) => return ApiErr::new(err::HC_ERROR, e.to_string()).into_outcome(id),
    };
    if !exec.success() {
        let message = wt::exec_failure(&exec, "git worktree remove");
        let code = if !force && wt::is_force_needed(&message) {
            err::WORKTREE_DIRTY
        } else {
            err::HC_ERROR
        };
        return ApiErr::new(code, message).into_outcome(id);
    }

    let ws_c = ws_id.clone();
    let (_, doomed) = match doc_edit_cas(&client, ctx.machine.as_deref(), |doc| {
        doc.close_space(&ws_c).map(|c| c.terminals).map_err(|_| {
            ApiErr::new(
                err::WORKSPACE_NOT_FOUND,
                format!("workspace '{ws_c}' not found"),
            )
        })
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return e.into_outcome(id),
    };
    for addr in doomed {
        let _ = client
            .kill(&hc_address(&addr, ctx.machine.as_deref()))
            .await;
    }
    gc_workspace_meta(
        &client,
        ctx.machine.as_deref(),
        std::slice::from_ref(&ws_id),
    )
    .await;
    CliOutcome::ok_json(
        id,
        json!({
            "type": "worktree_removed",
            "workspace_id": ws_id,
            "path": repo.top,
            "forced": force,
        }),
    )
}
