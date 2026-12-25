use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use config::NewCwd;
use doc::{Axis, Cell, Document, Node, Prefix, Space, Tab};
use hc::{AttachOptions, Output, RunParams, Size};
use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::backend::ViewBackend;
use super::metadata;
use super::schema::{
    AgentInfo, AgentStatus, PaneInfo, RODEO_META_DOC, RodeoMetaDoc, TabInfo, WorkspaceInfo,
    WorkspaceWorktreeInfo,
};
use super::{
    CliContext, CliOutcome, CtlReadFormat, CtlReadSnapshot, CtlReadSource, PaneInput, ViewMutation,
    ViewSnapshot, err, keys,
};
use crate::agents::{self, Detection, SEEN, State};
use crate::ids::{qualify, split as split_id};
use crate::layout::{self, Chrome, TabGeom};
use crate::terminal_env;

pub const CAS_MAX_RETRIES: usize = 16;
pub const SHORT_ATTACH_IDLE_MS: u64 = 40;
pub const SHORT_ATTACH_EMPTY_MS: u64 = 250;
pub const SHORT_ATTACH_HISTORY: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiErr {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for ApiErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl ApiErr {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn into_outcome(self, id: &str) -> CliOutcome {
        CliOutcome::api_err(id, self.code, self.message)
    }

    pub fn from_doc_plan<E: std::fmt::Display>(error: &doc::PlanError<E>) -> Self {
        Self::new(err::INVALID_ARGUMENT, error.to_string())
    }
}

pub fn resolve_machine<'a>(
    machines: &'a [hc::MachineView],
    selector: &str,
) -> Result<&'a hc::MachineView, String> {
    let by_name: Vec<_> = machines.iter().filter(|m| m.name == selector).collect();
    if by_name.len() == 1 {
        return Ok(by_name[0]);
    }
    if by_name.len() > 1 {
        return Err(format!("machine selector '{selector}' is ambiguous"));
    }
    let by_id: Vec<_> = machines
        .iter()
        .filter(|m| !m.id.is_empty() && m.id == selector)
        .collect();
    match by_id.as_slice() {
        [only] => Ok(*only),
        [] => Err(format!("machine '{selector}' not found")),
        _ => Err(format!("machine selector '{selector}' is ambiguous")),
    }
}

pub async fn connect_hc(ctx: &CliContext) -> Result<hc::Client, ApiErr> {
    let client = hc::Client::connect_env(&ctx.env)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("cannot connect to hc: {e}")))?;
    if let Some(machine) = &ctx.machine {
        let machines = client
            .machines()
            .await
            .map_err(|e| ApiErr::new(err::MACHINE_UNAVAILABLE, e.to_string()))?;
        let found = machines.iter().find(|m| m.name == *machine);
        if !found.is_some_and(hc::MachineView::is_connected) {
            return Err(ApiErr::new(
                err::MACHINE_UNAVAILABLE,
                format!("machine '{machine}' is not connected"),
            ));
        }
    }
    Ok(client)
}

pub async fn load_doc(client: &hc::Client, on: Option<&str>) -> Result<(Document, u64), ApiErr> {
    let raw = client
        .doc_get(doc::NAME, on)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("doc.get failed: {e}")))?;
    let parsed = Document::parse(&raw.value)
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("cannot parse herdr-app doc: {e}")))?;
    Ok((parsed, raw.version))
}

pub async fn doc_edit_cas<T, F>(
    client: &hc::Client,
    on: Option<&str>,
    mut edit: F,
) -> Result<(Document, T), ApiErr>
where
    F: FnMut(&mut Document) -> Result<T, ApiErr>,
{
    for _ in 0..CAS_MAX_RETRIES {
        let raw = client
            .doc_get(doc::NAME, on)
            .await
            .map_err(|e| ApiErr::new(err::HC_ERROR, format!("doc.get failed: {e}")))?;
        let planned = match doc::plan(&raw.value, raw.version, &mut edit) {
            Ok(planned) => planned,
            Err(doc::PlanError::Edit(e)) => return Err(e),
            Err(other) => return Err(ApiErr::from_doc_plan(&other)),
        };
        let Some(write) = planned.write else {
            return Ok((planned.doc, planned.output));
        };
        match client
            .doc_set(doc::NAME, &write.value, write.version, on)
            .await
        {
            Ok(_) => return Ok((planned.doc, planned.output)),
            Err(e) if e.is_conflict() => {}
            Err(e) => return Err(ApiErr::new(err::HC_ERROR, format!("doc.set failed: {e}"))),
        }
    }
    Err(ApiErr::new(
        err::DOC_CONFLICT,
        format!("herdr-app doc conflict persisted after {CAS_MAX_RETRIES} retries"),
    ))
}

pub async fn load_meta(
    client: &hc::Client,
    on: Option<&str>,
) -> Result<(RodeoMetaDoc, u64), ApiErr> {
    match client.doc_get(RODEO_META_DOC, on).await {
        Ok(raw) => {
            if raw.value.is_null() {
                return Ok((RodeoMetaDoc::default(), raw.version));
            }
            let parsed = serde_json::from_value::<RodeoMetaDoc>(raw.value).unwrap_or_default();
            Ok((parsed, raw.version))
        }
        Err(e) if e.is_not_found() => Ok((RodeoMetaDoc::default(), 0)),
        Err(e) => Err(ApiErr::new(
            err::HC_ERROR,
            format!("doc.get({RODEO_META_DOC}) failed: {e}"),
        )),
    }
}

pub async fn meta_edit_cas<T, F>(
    client: &hc::Client,
    on: Option<&str>,
    mut edit: F,
) -> Result<(RodeoMetaDoc, T), ApiErr>
where
    F: FnMut(&mut RodeoMetaDoc) -> Result<T, ApiErr>,
{
    for _ in 0..CAS_MAX_RETRIES {
        let (before, version) = load_meta(client, on).await?;
        let mut next = before.clone();
        let output = edit(&mut next)?;
        if next == before {
            return Ok((next, output));
        }
        let value: Value = serde_json::to_value(&next)
            .map_err(|e| ApiErr::new(err::HC_ERROR, format!("cannot encode rodeo-meta: {e}")))?;
        match client.doc_set(RODEO_META_DOC, &value, version, on).await {
            Ok(_) => return Ok((next, output)),
            Err(e) if e.is_conflict() => {}
            Err(e) => {
                return Err(ApiErr::new(
                    err::HC_ERROR,
                    format!("doc.set({RODEO_META_DOC}) failed: {e}"),
                ));
            }
        }
    }
    Err(ApiErr::new(
        err::DOC_CONFLICT,
        format!("rodeo-meta conflict persisted after {CAS_MAX_RETRIES} retries"),
    ))
}

pub async fn gc_workspace_meta(client: &hc::Client, on: Option<&str>, workspace_ids: &[String]) {
    if workspace_ids.is_empty() {
        return;
    }
    let _ = meta_edit_cas(client, on, |meta| {
        for id in workspace_ids {
            metadata::remove_workspace_meta(meta, id);
        }
        Ok(())
    })
    .await;
}

const MAX_TERMINAL_GET_CONCURRENCY: usize = 32;

/// Fetch a single live terminal record by document-local ID (`tN`).
///
/// Filters by `Terminal::is_live` so finished records returned by `terminal.get`
/// match `terminal.list` (with `all: false`).
pub async fn load_terminal(
    client: &hc::Client,
    on: Option<&str>,
    doc_addr: &str,
) -> Option<hc::Terminal> {
    if doc_addr.is_empty() {
        return None;
    }
    let addr = hc_address(doc_addr, on);
    client.get(&addr).await.ok().filter(hc::Terminal::is_live)
}

/// Fetch a single optional live terminal record keyed by its document-local ID (`tN`).
pub async fn load_terminal_map(
    client: &hc::Client,
    on: Option<&str>,
    doc_addr: Option<&str>,
) -> BTreeMap<String, hc::Terminal> {
    let mut map = BTreeMap::new();
    if let Some(addr) = doc_addr
        && let Some(term) = load_terminal(client, on, addr).await
    {
        map.insert(addr.to_owned(), term);
    }
    map
}

/// Fetch live terminals for the given document-local IDs (`tN`) via concurrent `terminal.get`,
/// avoiding `terminal.list` broadcasts across unrelated remote machines.
pub async fn load_terminals_for_addrs<I, S>(
    client: &hc::Client,
    on: Option<&str>,
    addrs: I,
) -> BTreeMap<String, hc::Terminal>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let unique: BTreeSet<String> = addrs
        .into_iter()
        .map(Into::into)
        .filter(|a| !a.is_empty())
        .collect();
    let mut map = BTreeMap::new();
    if unique.is_empty() {
        return map;
    }
    if unique.len() == 1 {
        let addr = unique.into_iter().next().expect("non-empty");
        if let Some(term) = load_terminal(client, on, &addr).await {
            map.insert(addr, term);
        }
        return map;
    }
    let mut set = tokio::task::JoinSet::new();
    for doc_addr in unique {
        while set.len() >= MAX_TERMINAL_GET_CONCURRENCY {
            if let Some(Ok(Some((addr, term)))) = set.join_next().await {
                map.insert(addr, term);
            }
        }
        let client = client.clone();
        let on = on.map(str::to_owned);
        set.spawn(async move {
            load_terminal(&client, on.as_deref(), &doc_addr)
                .await
                .map(|term| (doc_addr, term))
        });
    }
    while let Some(res) = set.join_next().await {
        if let Ok(Some((addr, term))) = res {
            map.insert(addr, term);
        }
    }
    map
}

pub async fn load_doc_terminals(
    client: &hc::Client,
    on: Option<&str>,
    doc: &Document,
) -> BTreeMap<String, hc::Terminal> {
    load_terminals_for_addrs(client, on, doc.addresses()).await
}

pub async fn load_space_terminals(
    client: &hc::Client,
    on: Option<&str>,
    space: &Space,
) -> BTreeMap<String, hc::Terminal> {
    load_terminals_for_addrs(client, on, space.addresses()).await
}

pub async fn load_tab_terminals(
    client: &hc::Client,
    on: Option<&str>,
    tab: &Tab,
) -> BTreeMap<String, hc::Terminal> {
    load_terminals_for_addrs(client, on, tab.addresses()).await
}

pub async fn load_spaces_first_terminals(
    client: &hc::Client,
    on: Option<&str>,
    doc: &Document,
) -> BTreeMap<String, hc::Terminal> {
    let addrs = doc.spaces.iter().filter_map(|s| {
        s.first_terminal()
            .and_then(Node::address)
            .map(str::to_owned)
    });
    load_terminals_for_addrs(client, on, addrs).await
}

pub fn needs_live_cwd(ctx: &CliContext, explicit_cwd: Option<&str>) -> bool {
    explicit_cwd.is_none_or(|s| s.trim().is_empty())
        && matches!(ctx.config.terminal.new_cwd, NewCwd::Follow)
}

/// Enforces the `--machine` ID contract: bare IDs or matching `<machine>/<id>` are normalized to bare IDs;
/// mismatched prefixes return `invalid_target`.
pub fn canonical_id(raw: &str, machine: Option<&str>) -> Result<String, ApiErr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiErr::new(
            err::INVALID_TARGET,
            "target id cannot be empty",
        ));
    }
    let (prefix, id) = split_id(trimmed);
    if id.is_empty() {
        return Err(ApiErr::new(
            err::INVALID_TARGET,
            format!("invalid target id '{raw}'"),
        ));
    }
    if let Some(m) = machine {
        if let Some(p) = prefix
            && p != m
        {
            return Err(ApiErr::new(
                err::INVALID_TARGET,
                format!("target '{raw}' does not belong to machine '{m}'"),
            ));
        }
        return Ok(id.to_owned());
    }
    Ok(trimmed.to_owned())
}

pub fn hc_address(doc_addr: &str, machine: Option<&str>) -> String {
    if doc_addr.contains('/') {
        doc_addr.to_owned()
    } else {
        qualify(doc_addr, machine)
    }
}

pub fn fresh_ids(doc: &Document) -> (String, String, String) {
    let space = doc.fresh_id(Prefix::Space);
    let mut tab = doc.fresh_id(Prefix::Tab);
    while tab == space {
        tab = doc.fresh_id(Prefix::Tab);
    }
    let mut pane = doc.fresh_id(Prefix::Pane);
    while pane == space || pane == tab {
        pane = doc.fresh_id(Prefix::Pane);
    }
    (space, tab, pane)
}

pub struct SpawnPaneSpec<'a> {
    pub workspace_id: &'a str,
    pub tab_id: &'a str,
    pub pane_id: &'a str,
    pub cwd: Option<String>,
    pub user_env: &'a [(String, String)],
    pub right_click: Option<&'a str>,
    pub size: (u16, u16),
}

/// Two-phase anti-orphan terminal spawn:
/// 1. `hc.run` WITHOUT `herdr.space`/`herdr.tab` so TUI `adopt_orphans()` cannot steal it.
/// 2. `doc_edit_cas` (with idempotency check) writes `herdr-app`.
/// 3. On CAS success, writes `herdr.space`/`herdr.tab`/`herdr.seen=0` labels.
/// 4. On CAS failure, immediately calls `hc.kill` to roll back.
pub async fn spawn_pane_terminal<F>(
    client: &hc::Client,
    backend: &ViewBackend,
    ctx: &CliContext,
    spec: &SpawnPaneSpec<'_>,
    edit_doc: F,
) -> Result<(Document, String), ApiErr>
where
    F: FnMut(&mut Document, &str) -> Result<(), ApiErr>,
{
    let inherited: Vec<String> = ctx
        .env
        .iter()
        .filter_map(|(k, _)| k.to_str().map(str::to_owned))
        .collect();
    let ctl_socket = match backend {
        ViewBackend::Ctl(ctl) if ctx.machine.is_none() => Some(ctl.socket()),
        _ => None,
    };
    let bin_path = ctx
        .machine
        .is_none()
        .then(|| std::env::current_exe().ok())
        .flatten();
    let env = terminal_env::build_env(&terminal_env::PaneEnvParams {
        workspace_id: spec.workspace_id,
        tab_id: spec.tab_id,
        pane_id: spec.pane_id,
        ctl_socket,
        bin_path: bin_path.as_deref(),
        user_env: spec.user_env,
        inherited_keys: &inherited,
    });
    let argv = if ctx.machine.is_none() {
        terminal_env::shell_argv(&ctx.config)
    } else {
        Vec::new()
    };
    let run_params = RunParams {
        argv,
        size: Some(Size {
            cols: spec.size.0.max(2),
            rows: spec.size.1.max(1),
        }),
        cwd: spec.cwd.clone(),
        on: ctx.machine.clone(),
        env,
        // Intentionally empty in phase 1 to avoid TUI adopt_orphans() racing our CAS write.
        labels: BTreeMap::new(),
        keep: true,
        ..RunParams::default()
    };
    let spawned = client
        .run(&run_params)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("terminal.run failed: {e}")))?;
    let hc_addr = spawned.address.clone();
    let doc_addr = if ctx.machine.is_some() {
        split_id(&hc_addr).1.to_owned()
    } else {
        hc_addr.clone()
    };

    let mut edit_doc = edit_doc;
    let cas_result = doc_edit_cas(client, ctx.machine.as_deref(), |doc| {
        if doc.pane_of_terminal(&doc_addr).is_some() {
            return Ok(());
        }
        edit_doc(doc, &doc_addr)
    })
    .await;

    let (doc, ()) = match cas_result {
        Ok(res) => res,
        Err(error) => {
            let _ = client.kill(&hc_addr).await;
            return Err(error);
        }
    };

    let mut labels = vec![
        ("herdr.space".to_owned(), spec.workspace_id.to_owned()),
        ("herdr.tab".to_owned(), spec.tab_id.to_owned()),
        (SEEN.to_owned(), "0".to_owned()),
    ];
    if let Some(rc) = spec.right_click {
        let value = match rc {
            "pane" => "program",
            _ => "menu",
        };
        labels.push(("herdr.right-click".to_owned(), value.to_owned()));
    }
    client
        .label(&hc_addr, labels)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("terminal.label failed: {e}")))?;

    Ok((doc, doc_addr))
}

pub fn view_active_space<'a>(doc: &'a Document, view: &ViewSnapshot) -> Option<&'a Space> {
    view.space
        .as_deref()
        .and_then(|id| doc.space(id))
        .or_else(|| doc.spaces.first())
}

pub fn view_active_tab<'a>(view: &ViewSnapshot, space: &'a Space) -> Option<&'a Tab> {
    view.tabs
        .get(&space.id)
        .and_then(|tid| space.tab(tid))
        .or_else(|| space.tabs.first())
}

pub fn view_focused_pane(doc: &Document, view: &ViewSnapshot) -> Option<String> {
    let space = view_active_space(doc, view)?;
    let tab = view_active_tab(view, space)?;
    view.focus
        .get(&tab.id)
        .filter(|pid| tab.root.find(pid).is_some_and(Node::is_pane))
        .cloned()
        .or_else(|| tab.panes().first().map(|p| p.id.clone()))
}

pub fn resolve_pane_target(
    explicit: Option<&str>,
    current_flag: bool,
    doc: &Document,
    view: &ViewSnapshot,
    ctx: &CliContext,
) -> Result<String, ApiErr> {
    if explicit.is_some() && current_flag {
        return Err(ApiErr::new(
            err::INVALID_ARGUMENT,
            "--pane and --current are mutually exclusive",
        ));
    }
    if let Some(raw) = explicit {
        let id = canonical_id(raw, ctx.machine.as_deref())?;
        if doc.pane(&id).is_none() {
            return Err(ApiErr::new(
                err::PANE_NOT_FOUND,
                format!("pane '{id}' not found"),
            ));
        }
        return Ok(id);
    }

    let caller = if ctx.machine.is_none() {
        resolve_caller_pane(doc, ctx)
    } else {
        None
    };

    if current_flag {
        return caller.ok_or_else(|| {
            ApiErr::new(
                err::PANE_NOT_FOUND,
                "cannot resolve caller pane from HERDR_PANE_ID, HC_TERMINAL_ID, or HERDR_ACTIVE_PANE_ID",
            )
        });
    }

    caller
        .or_else(|| view_focused_pane(doc, view))
        .ok_or_else(|| ApiErr::new(err::PANE_NOT_FOUND, "no focused or caller pane available"))
}

pub fn resolve_caller_pane(doc: &Document, ctx: &CliContext) -> Option<String> {
    if let Some(pane_id) = ctx.env_var("HERDR_PANE_ID")
        && doc.pane(&pane_id).is_some()
    {
        return Some(pane_id);
    }
    if let Some(term_id) = ctx.env_var("HC_TERMINAL_ID")
        && let Some(loc) = doc.pane_of_terminal(&term_id)
    {
        return Some(loc.node.id.clone());
    }
    if let Some(pane_id) = ctx.env_var("HERDR_ACTIVE_PANE_ID")
        && doc.pane(&pane_id).is_some()
    {
        return Some(pane_id);
    }
    None
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(comp.as_os_str()),
            },
            Component::Normal(p) => out.push(p),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn resolve_local_path_with(raw: &str, home: &str, cwd: Option<&Path>) -> String {
    let expanded = terminal_env::expand(raw, home);
    let expanded_path = Path::new(&expanded);
    let joined = if expanded_path.is_absolute() {
        expanded_path.to_path_buf()
    } else if let Some(base) = cwd {
        base.join(expanded_path)
    } else {
        expanded_path.to_path_buf()
    };
    normalize_lexical(&joined).to_string_lossy().into_owned()
}

pub fn resolve_local_path(ctx: &CliContext, raw: &str) -> String {
    let home = ctx.env_var("HOME").unwrap_or_default();
    let cwd = std::env::current_dir().ok();
    resolve_local_path_with(raw, &home, cwd.as_deref())
}

pub fn resolve_new_cwd(
    ctx: &CliContext,
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    view: &ViewSnapshot,
    explicit_cwd: Option<&str>,
    source_pane: Option<&str>,
    workspace_id: Option<&str>,
) -> Option<String> {
    if let Some(cwd) = explicit_cwd.filter(|s| !s.trim().is_empty()) {
        if ctx.machine.is_some() {
            return Some(cwd.trim().to_owned());
        }
        return Some(resolve_local_path(ctx, cwd));
    }
    let home = (ctx.machine.is_none())
        .then(|| ctx.env_var("HOME"))
        .flatten();
    let folder = workspace_id
        .and_then(|id| doc.space(id))
        .map(|s| s.folder.clone())
        .filter(|f| !f.is_empty());
    let live_cwd = source_pane
        .map(str::to_owned)
        .or_else(|| view_focused_pane(doc, view))
        .and_then(|pid| {
            let addr = doc.pane(&pid)?.node.address()?;
            let term = terminals.get(addr)?;
            term.foreground
                .as_ref()
                .map(|f| f.cwd.clone())
                .filter(|c| !c.is_empty())
                .or_else(|| Some(term.cwd.clone()).filter(|c| !c.is_empty()))
        });
    match &ctx.config.terminal.new_cwd {
        NewCwd::Follow => live_cwd.or(folder).or(home),
        NewCwd::Home => home,
        NewCwd::Current => std::env::current_dir()
            .ok()
            .filter(|_| ctx.machine.is_none())
            .map(|p| p.to_string_lossy().into_owned())
            .or(home),
        NewCwd::Path(path) => {
            if ctx.machine.is_some() {
                Some(path.clone())
            } else {
                Some(resolve_local_path(ctx, path))
            }
        }
    }
}

pub struct ReadRequest<'a> {
    pub pane_id: &'a str,
    pub doc_addr: &'a str,
    pub source: CtlReadSource,
    pub lines: Option<usize>,
    pub format: CtlReadFormat,
}

pub async fn read_pane_snapshot(
    client: &hc::Client,
    backend: &ViewBackend,
    ctx: &CliContext,
    req: &ReadRequest<'_>,
) -> Result<CtlReadSnapshot, ApiErr> {
    if ctx.machine.is_none()
        && let Some(snap) = backend
            .read_pane(req.pane_id, req.source, req.lines, req.format)
            .await
    {
        return Ok(snap);
    }
    let hc_addr = hc_address(req.doc_addr, ctx.machine.as_deref());
    if matches!(req.source, CtlReadSource::Recent) && matches!(req.format, CtlReadFormat::Text) {
        let want = req.lines.unwrap_or(vt::DEFAULT_RECENT_LINES);
        let read = client
            .read(&hc_addr, want)
            .await
            .map_err(|e| ApiErr::new(err::HC_ERROR, format!("terminal.read failed: {e}")))?;
        return Ok(CtlReadSnapshot {
            text: read.text,
            truncated: !read.complete,
        });
    }
    let term_record = client
        .get(&hc_addr)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("terminal.get failed: {e}")))?;
    let cols = term_record.cols.max(2);
    let rows = term_record.rows.max(1);
    let history = req
        .lines
        .map_or(SHORT_ATTACH_HISTORY, |n| n.max(SHORT_ATTACH_HISTORY));
    let mut opts = AttachOptions::new(&hc_addr, cols, rows);
    opts.observe = true;
    opts.history = history;
    let attached = client
        .attach(&opts)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("attach failed: {e}")))?;
    let (mut reader, writer) = attached.split();
    let mut vt_term = vt::Terminal::new(cols, rows, vt::Options::default())
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("vt init failed: {e}")))?;
    drain_attach_replay(&mut reader, &mut vt_term, SHORT_ATTACH_EMPTY_MS).await;
    let _ = writer.close();
    let snap = vt_term.read_snapshot(req.source.to_vt(), req.lines, req.format.to_vt());
    Ok(CtlReadSnapshot {
        text: snap.text,
        truncated: snap.truncated,
    })
}

pub async fn write_pane_input(
    client: &hc::Client,
    backend: &ViewBackend,
    ctx: &CliContext,
    pane_id: &str,
    doc_addr: &str,
    input: PaneInput,
) -> Result<(), ApiErr> {
    if ctx.machine.is_none() && backend.write_pane(pane_id, input.clone()).await {
        return Ok(());
    }
    let hc_addr = hc_address(doc_addr, ctx.machine.as_deref());
    let term_record = client
        .get(&hc_addr)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("terminal.get failed: {e}")))?;
    let cols = term_record.cols.max(2);
    let rows = term_record.rows.max(1);
    let needs_vt = !matches!(input, PaneInput::RawText { .. });
    let mut opts = AttachOptions::new(&hc_addr, cols, rows);
    opts.resumed = true;
    opts.history = if needs_vt { 200 } else { 0 };
    let attached = client
        .attach(&opts)
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, format!("attach failed: {e}")))?;
    let (mut reader, writer) = attached.split();
    let bytes = match input {
        PaneInput::RawText { text } => text.into_bytes(),
        PaneInput::Keys { keys: key_specs } => {
            let events =
                keys::parse_keys(&key_specs).map_err(|e| ApiErr::new(err::INVALID_KEY, e))?;
            let mut vt_term = vt::Terminal::new(cols, rows, vt::Options::default())
                .map_err(|e| ApiErr::new(err::HC_ERROR, format!("vt init failed: {e}")))?;
            drain_attach_replay(&mut reader, &mut vt_term, 150).await;
            let mut out = Vec::new();
            for ev in &events {
                out.extend_from_slice(&vt_term.key(ev));
            }
            out
        }
        PaneInput::Paste { text, submit_enter } => {
            let mut vt_term = vt::Terminal::new(cols, rows, vt::Options::default())
                .map_err(|e| ApiErr::new(err::HC_ERROR, format!("vt init failed: {e}")))?;
            drain_attach_replay(&mut reader, &mut vt_term, 150).await;
            let mut out = vt_term.paste(&text);
            if submit_enter {
                out.extend_from_slice(&vt_term.key(&crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Enter,
                    crossterm::event::KeyModifiers::NONE,
                )));
            }
            out
        }
    };
    if !bytes.is_empty() {
        writer
            .input(bytes)
            .map_err(|e| ApiErr::new(err::HC_ERROR, format!("terminal input failed: {e}")))?;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let _ = writer.close();
    Ok(())
}

async fn drain_attach_replay(
    reader: &mut hc::AttachReader,
    vt_term: &mut vt::Terminal,
    empty_ms: u64,
) {
    let started = Instant::now();
    let mut got_bytes = false;
    loop {
        let wait = if got_bytes {
            Duration::from_millis(SHORT_ATTACH_IDLE_MS)
        } else {
            Duration::from_millis(empty_ms).saturating_sub(started.elapsed())
        };
        if wait.is_zero() {
            break;
        }
        match tokio::time::timeout(wait, reader.next()).await {
            Ok(Some(Output::Bytes(bytes))) => {
                vt_term.feed(&bytes);
                got_bytes = true;
            }
            Ok(Some(Output::Resize { cols: c, rows: r })) => {
                let _ = vt_term.resize(c.max(2), r.max(1), (8, 16));
            }
            Ok(Some(Output::Closed(_)) | None) | Err(_) => break,
        }
    }
}

pub async fn focus_pane_and_mark_seen(
    client: &hc::Client,
    backend: &ViewBackend,
    ctx: &CliContext,
    doc: &Document,
    pane_id: &str,
    terminal: Option<&hc::Terminal>,
) -> Result<(), ApiErr> {
    let (space_id, tab_id) = doc.pane(pane_id).map_or_else(
        || (String::new(), String::new()),
        |loc| (loc.space.id.clone(), loc.tab.id.clone()),
    );
    backend
        .apply_view(
            ViewMutation::FocusPane {
                space_id,
                tab_id,
                pane_id: pane_id.to_owned(),
            },
            doc,
        )
        .await
        .map_err(|e| ApiErr::new(err::HC_ERROR, e))?;
    if let Some(term) = terminal
        && term.is_live()
        && term.turn > 0
        && agents::seen_turn(term).is_none_or(|seen| seen < term.turn)
    {
        let hc_addr = hc_address(&term.address, ctx.machine.as_deref());
        let _ = client
            .label(&hc_addr, [(SEEN, term.turn.to_string())])
            .await;
    }
    Ok(())
}

pub fn workspace_label(
    space: &Space,
    terminals: &BTreeMap<String, hc::Terminal>,
    home: &str,
) -> String {
    let resolved = space
        .first_terminal()
        .and_then(Node::address)
        .and_then(|a| terminals.get(a))
        .and_then(|t| {
            t.foreground
                .as_ref()
                .map(|f| f.cwd.clone())
                .filter(|c| !c.is_empty())
                .or_else(|| Some(t.cwd.clone()).filter(|c| !c.is_empty()))
        });
    space.display_name(resolved.as_deref(), home)
}

pub fn tab_label(space: &Space, tab: &Tab) -> String {
    if !tab.name.trim().is_empty() {
        return tab.name.trim().to_owned();
    }
    let idx = space.tab_index(&tab.id).map_or(1, |i| i + 1);
    idx.to_string()
}

pub fn build_pane_info(
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    view: &ViewSnapshot,
    pane_id: &str,
    now_ms: u64,
) -> Option<PaneInfo> {
    let loc = doc.pane(pane_id)?;
    let doc_addr = loc.node.address().unwrap_or_default();
    let detection = terminals
        .get(doc_addr)
        .and_then(|t| agents::detect(t, None));
    build_pane_info_with_detection(doc, terminals, view, pane_id, now_ms, detection.as_ref())
}

fn build_pane_info_with_detection(
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    view: &ViewSnapshot,
    pane_id: &str,
    now_ms: u64,
    detection: Option<&Detection>,
) -> Option<PaneInfo> {
    let loc = doc.pane(pane_id)?;
    let focused_id = view_focused_pane(doc, view);
    let doc_addr = loc.node.address().unwrap_or_default().to_owned();
    let term = terminals.get(&doc_addr);
    let meta = term.map(metadata::parse_pane_meta).unwrap_or_default();
    let hook = term.and_then(metadata::parse_agent_hook);
    let session = term
        .and_then(metadata::parse_agent_session)
        .map(|s| s.to_info());
    let active_agent = detection.map(|d| d.kind.as_str());
    let hook_src = hook.as_ref().map(|h| h.source.as_str());
    let meta_title = meta.title.as_ref().filter(|g| {
        g.is_active(now_ms)
            && metadata::guarded_matches(
                g.agent.as_deref(),
                g.applies_to_source.as_deref(),
                active_agent,
                hook_src,
            )
    });
    let display_agent = meta
        .display_agent
        .as_ref()
        .filter(|g| {
            g.is_active(now_ms)
                && metadata::guarded_matches(
                    g.agent.as_deref(),
                    g.applies_to_source.as_deref(),
                    active_agent,
                    hook_src,
                )
        })
        .map(|g| g.value.clone());
    let state_labels = meta
        .state_labels
        .iter()
        .filter(|(_, g)| {
            g.is_active(now_ms)
                && metadata::guarded_matches(
                    g.agent.as_deref(),
                    g.applies_to_source.as_deref(),
                    active_agent,
                    hook_src,
                )
        })
        .map(|(k, g)| (k.clone(), g.value.clone()))
        .collect();
    let tokens = term
        .map(|t| metadata::effective_tokens(t, now_ms).0)
        .unwrap_or_default();
    let terminal_title = term.map(|t| t.title.clone()).filter(|t| !t.is_empty());
    let terminal_title_stripped = terminal_title
        .as_deref()
        .map(agents::strip_activity)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let cwd = term.map(|t| t.cwd.clone()).filter(|c| !c.is_empty());
    let foreground_cwd = term
        .and_then(|t| t.foreground.as_ref())
        .map(|f| f.cwd.clone())
        .filter(|c| !c.is_empty());
    let status = detection.map_or(AgentStatus::Unknown, |d| AgentStatus::from(d.state));
    let label = loc.node.title.clone().filter(|t| !t.is_empty());
    let title = meta_title
        .map(|g| g.value.clone())
        .or_else(|| label.clone());
    Some(PaneInfo {
        pane_id: loc.node.id.clone(),
        terminal_id: doc_addr,
        workspace_id: loc.space.id.clone(),
        tab_id: loc.tab.id.clone(),
        focused: focused_id.as_deref() == Some(loc.node.id.as_str()),
        cwd,
        foreground_cwd,
        restore_error: None,
        label,
        agent: active_agent.map(str::to_owned),
        title,
        terminal_title,
        terminal_title_stripped,
        display_agent,
        agent_status: status,
        state_labels,
        tokens,
        agent_session: session,
        scroll: None,
        revision: term.map_or(0, |t| t.turn),
    })
}

pub fn build_tab_info(
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    view: &ViewSnapshot,
    space: &Space,
    tab: &Tab,
) -> TabInfo {
    let active_space = view_active_space(doc, view);
    let active_tab_id = active_space
        .and_then(|s| view_active_tab(view, s))
        .map(|t| t.id.as_str());
    let rollup = agents::rollup(
        tab.addresses()
            .into_iter()
            .filter_map(|a| terminals.get(&a))
            .filter_map(|t| agents::state(t, None)),
    );
    TabInfo {
        tab_id: tab.id.clone(),
        workspace_id: space.id.clone(),
        number: space.tab_index(&tab.id).map_or(1, |i| i + 1),
        label: tab_label(space, tab),
        focused: active_tab_id == Some(tab.id.as_str()),
        pane_count: tab.panes().len(),
        agent_status: rollup.map_or(AgentStatus::Unknown, AgentStatus::from),
    }
}

pub struct WorkspaceBuildCtx<'a> {
    pub doc: &'a Document,
    pub terminals: &'a BTreeMap<String, hc::Terminal>,
    pub meta: &'a RodeoMetaDoc,
    pub view: &'a ViewSnapshot,
    pub home: &'a str,
    pub now_ms: u64,
}

pub fn build_workspace_info(
    bctx: &WorkspaceBuildCtx<'_>,
    space: &Space,
    number: usize,
    worktree: Option<WorkspaceWorktreeInfo>,
) -> WorkspaceInfo {
    let active_space = view_active_space(bctx.doc, bctx.view);
    let active_tab = view_active_tab(bctx.view, space);
    let pane_count: usize = space.tabs.iter().map(|t| t.panes().len()).sum();
    let rollup = agents::rollup(
        space
            .addresses()
            .into_iter()
            .filter_map(|a| bctx.terminals.get(&a))
            .filter_map(|t| agents::state(t, None)),
    );
    WorkspaceInfo {
        workspace_id: space.id.clone(),
        number,
        label: workspace_label(space, bctx.terminals, bctx.home),
        focused: active_space.is_some_and(|s| s.id == space.id),
        pane_count,
        tab_count: space.tabs.len(),
        active_tab_id: active_tab.map(|t| t.id.clone()).unwrap_or_default(),
        agent_status: rollup.map_or(AgentStatus::Unknown, AgentStatus::from),
        tokens: metadata::effective_workspace_tokens(bctx.meta, &space.id, bctx.now_ms),
        worktree,
    }
}

pub fn build_agent_info(
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    view: &ViewSnapshot,
    pane_id: &str,
    now_ms: u64,
) -> Option<AgentInfo> {
    let loc = doc.pane(pane_id)?;
    let doc_addr = loc.node.address()?;
    let term = terminals.get(doc_addr)?;
    let detection = agents::detect(term, None)?;
    let pane =
        build_pane_info_with_detection(doc, terminals, view, pane_id, now_ms, Some(&detection))?;
    let name = metadata::active_agent_name(term, &detection);
    let completion_seq = matches!(detection.state, State::Done | State::Idle).then_some(term.turn);
    Some(AgentInfo {
        terminal_id: doc_addr.to_owned(),
        name,
        agent: Some(detection.kind),
        title: pane.title,
        terminal_title: pane.terminal_title,
        terminal_title_stripped: pane.terminal_title_stripped,
        display_agent: pane.display_agent,
        agent_status: AgentStatus::from(detection.state),
        screen_detection_skipped: false,
        state_labels: pane.state_labels,
        tokens: pane.tokens,
        agent_session: pane.agent_session,
        workspace_id: pane.workspace_id,
        tab_id: pane.tab_id,
        pane_id: pane.pane_id,
        focused: pane.focused,
        launch_pending: false,
        interactive_ready: !matches!(detection.state, State::Blocked),
        state_change_seq: term.turn,
        completion_seq,
        cwd: pane.cwd,
        foreground_cwd: pane.foreground_cwd,
        revision: term.turn,
    })
}

pub fn build_tab_geom(config: &config::Config, view: &ViewSnapshot, tab: &Tab) -> TabGeom {
    let area = Rect::new(
        view.area_x,
        view.area_y,
        view.area_width.max(1),
        view.area_height.max(1),
    );
    let cell = Cell {
        width: u16::try_from(view.cell_width.max(1)).unwrap_or(8),
        height: u16::try_from(view.cell_height.max(1)).unwrap_or(16),
    };
    let focused = view
        .focus
        .get(&tab.id)
        .filter(|pid| tab.root.find(pid).is_some_and(Node::is_pane))
        .map(String::as_str)
        .or_else(|| tab.panes().first().map(|p| p.id.as_str()));
    let zoom = focused.filter(|_| view.zoomed.contains(&tab.id));
    layout::tab(tab, area, Chrome::from_ui(&config.ui), zoom, cell, &|_| {
        false
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneLayoutRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneLayoutPane {
    pub pane_id: String,
    pub focused: bool,
    pub rect: PaneLayoutRect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneLayoutSplit {
    pub id: String,
    pub direction: String,
    pub ratio: f32,
    pub rect: PaneLayoutRect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneLayoutSnapshot {
    pub workspace_id: String,
    pub tab_id: String,
    pub zoomed: bool,
    pub area: PaneLayoutRect,
    pub focused_pane_id: String,
    pub panes: Vec<PaneLayoutPane>,
    pub splits: Vec<PaneLayoutSplit>,
}

pub fn build_layout_snapshot(
    config: &config::Config,
    view: &ViewSnapshot,
    space: &Space,
    tab: &Tab,
) -> PaneLayoutSnapshot {
    let geom = build_tab_geom(config, view, tab);
    let focused_id = view
        .focus
        .get(&tab.id)
        .filter(|pid| tab.root.find(pid).is_some_and(Node::is_pane))
        .cloned()
        .or_else(|| tab.panes().first().map(|p| p.id.clone()))
        .unwrap_or_default();
    let panes = geom
        .panes
        .iter()
        .map(|p| PaneLayoutPane {
            pane_id: p.id.clone(),
            focused: p.id == focused_id,
            rect: PaneLayoutRect {
                x: p.rect.x,
                y: p.rect.y,
                width: p.rect.width,
                height: p.rect.height,
            },
        })
        .collect();
    let splits = geom
        .splits
        .iter()
        .map(|s| {
            let total = match s.axis {
                Axis::Row => f32::from(s.area.width.max(1)),
                Axis::Column => f32::from(s.area.height.max(1)),
            };
            let first_len = match s.axis {
                Axis::Row => f32::from(s.first.width),
                Axis::Column => f32::from(s.first.height),
            };
            let ratio = (first_len / total).clamp(0.0, 1.0);
            let dir = match s.axis {
                Axis::Row => "right",
                Axis::Column => "down",
            };
            PaneLayoutSplit {
                id: format!("{}:{}", s.container, s.index),
                direction: dir.to_owned(),
                ratio,
                rect: PaneLayoutRect {
                    x: s.area.x,
                    y: s.area.y,
                    width: s.area.width,
                    height: s.area.height,
                },
            }
        })
        .collect();
    PaneLayoutSnapshot {
        workspace_id: space.id.clone(),
        tab_id: tab.id.clone(),
        zoomed: geom.zoomed,
        area: PaneLayoutRect {
            x: view.area_x,
            y: view.area_y,
            width: view.area_width.max(1),
            height: view.area_height.max(1),
        },
        focused_pane_id: focused_id,
        panes,
        splits,
    }
}

pub fn parse_direction(raw: &str) -> Option<doc::Direction> {
    match raw.to_ascii_lowercase().as_str() {
        "left" => Some(doc::Direction::Left),
        "right" => Some(doc::Direction::Right),
        "up" => Some(doc::Direction::Up),
        "down" => Some(doc::Direction::Down),
        _ => None,
    }
}

pub fn parse_split_axis(raw: &str) -> Option<Axis> {
    match raw.to_ascii_lowercase().as_str() {
        "right" => Some(Axis::Row),
        "down" => Some(Axis::Column),
        _ => None,
    }
}

pub fn workspace_worktree_info(
    repo: &crate::worktree::Repo,
    checkout_path: &str,
    is_linked: bool,
) -> WorkspaceWorktreeInfo {
    WorkspaceWorktreeInfo {
        repo_key: repo.key(),
        repo_name: repo.name().to_owned(),
        repo_root: repo.main.clone(),
        checkout_path: checkout_path.to_owned(),
        is_linked_worktree: is_linked,
    }
}

pub async fn detect_workspace_worktree(
    client: &hc::Client,
    on: Option<&str>,
    space: &Space,
    terminals: &BTreeMap<String, hc::Terminal>,
) -> Option<WorkspaceWorktreeInfo> {
    let cwd = space_cwd(space, terminals)?;
    let exec = client
        .exec(&crate::worktree::look_params(
            cwd,
            on.map(str::to_owned),
            false,
        ))
        .await
        .ok()?;
    if !exec.success() {
        return None;
    }
    let repo = crate::worktree::parse_look(&String::from_utf8_lossy(&exec.stdout))?;
    let linked = repo.linked();
    Some(workspace_worktree_info(&repo, &repo.top, linked))
}

pub async fn detect_all_workspace_worktrees(
    client: &hc::Client,
    on: Option<&str>,
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
) -> HashMap<String, WorkspaceWorktreeInfo> {
    let mut set = tokio::task::JoinSet::new();
    for space in &doc.spaces {
        let Some(cwd) = space_cwd(space, terminals) else {
            continue;
        };
        let ws_id = space.id.clone();
        let client = client.clone();
        let on = on.map(str::to_owned);
        set.spawn(async move {
            let exec = client
                .exec(&crate::worktree::look_params(cwd, on, false))
                .await
                .ok()?;
            if !exec.success() {
                return None;
            }
            let repo = crate::worktree::parse_look(&String::from_utf8_lossy(&exec.stdout))?;
            let linked = repo.linked();
            Some((ws_id, workspace_worktree_info(&repo, &repo.top, linked)))
        });
    }
    let mut out = HashMap::new();
    while let Some(res) = set.join_next().await {
        if let Ok(Some((ws_id, info))) = res {
            out.insert(ws_id, info);
        }
    }
    out
}

/// Detect whether `workspace_id` is a main repo workspace that has open linked child worktree workspaces.
pub async fn find_workspace_group_members(
    client: &hc::Client,
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    on: Option<&str>,
    workspace_id: &str,
) -> Option<Vec<String>> {
    let target_space = doc.space(workspace_id)?;
    let target_cwd = space_cwd(target_space, terminals)?;
    let look = crate::worktree::look_params(target_cwd, on.map(str::to_owned), false);
    let exec = client.exec(&look).await.ok()?;
    if !exec.success() {
        return None;
    }
    let repo = crate::worktree::parse_look(&String::from_utf8_lossy(&exec.stdout))?;
    if repo.linked() {
        return None;
    }
    let key = repo.key();
    let mut set = tokio::task::JoinSet::new();
    for (idx, space) in doc.spaces.iter().enumerate() {
        if space.id == workspace_id {
            continue;
        }
        let Some(cwd) = space_cwd(space, terminals) else {
            continue;
        };
        let space_id = space.id.clone();
        let client = client.clone();
        let on = on.map(str::to_owned);
        let key = key.clone();
        set.spawn(async move {
            let p = crate::worktree::look_params(cwd, on, false);
            let exec = client.exec(&p).await.ok()?;
            if !exec.success() {
                return None;
            }
            let other = crate::worktree::parse_look(&String::from_utf8_lossy(&exec.stdout))?;
            (other.key() == key).then(|| (idx, space_id, other.linked()))
        });
    }
    let mut linked_members = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(Some((idx, space_id, linked))) = res {
            if !linked {
                // Multiple parent workspaces for the same repo close one at a time (matches groups::close_group).
                return None;
            }
            linked_members.push((idx, space_id));
        }
    }
    if linked_members.is_empty() {
        return None;
    }
    linked_members.sort_by_key(|(idx, _)| *idx);
    let mut members = Vec::with_capacity(linked_members.len() + 1);
    members.push(workspace_id.to_owned());
    members.extend(linked_members.into_iter().map(|(_, id)| id));
    Some(members)
}

pub fn space_cwd(space: &Space, terminals: &BTreeMap<String, hc::Terminal>) -> Option<String> {
    space
        .first_terminal()
        .and_then(Node::address)
        .and_then(|a| terminals.get(a))
        .and_then(|t| {
            t.foreground
                .as_ref()
                .map(|f| f.cwd.clone())
                .filter(|c| !c.is_empty())
                .or_else(|| Some(t.cwd.clone()).filter(|c| !c.is_empty()))
        })
        .or_else(|| (!space.folder.is_empty()).then(|| space.folder.clone()))
}

pub fn parse_agent_target(
    doc: &Document,
    terminals: &BTreeMap<String, hc::Terminal>,
    raw: &str,
    machine: Option<&str>,
) -> Result<String, ApiErr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiErr::new(
            err::AGENT_NOT_FOUND,
            "agent target cannot be empty",
        ));
    }
    let normalized = canonical_id(trimmed, machine)?;

    // 1. Live unique agent name stored in `rodeo.agent.name` (validated against owner_app / owner_pid).
    let mut name_matches = Vec::new();
    for (addr, term) in terminals {
        if let Some(det) = agents::detect(term, None)
            && metadata::active_agent_name(term, &det).as_deref() == Some(normalized.as_str())
            && let Some(loc) = doc.pane_of_terminal(addr)
        {
            name_matches.push(loc.node.id.clone());
        }
    }
    if name_matches.len() == 1 {
        return Ok(name_matches.remove(0));
    }
    if name_matches.len() > 1 {
        return Err(ApiErr::new(
            err::INVALID_TARGET,
            format!("agent name '{normalized}' is ambiguous across panes"),
        ));
    }

    // 2. Pane ID currently hosting an active agent.
    if let Some(loc) = doc.pane(&normalized) {
        if let Some(addr) = loc.node.address()
            && let Some(term) = terminals.get(addr)
            && agents::detect(term, None).is_some()
        {
            return Ok(loc.node.id.clone());
        }
        return Err(ApiErr::new(
            err::AGENT_NOT_FOUND,
            format!("pane '{normalized}' is not hosting an active agent"),
        ));
    }

    // Reject bare terminal IDs and bare kinds explicitly.
    Err(ApiErr::new(
        err::AGENT_NOT_FOUND,
        format!("agent '{raw}' not found (expected unique agent name or pane_id)"),
    ))
}

#[cfg(test)]
mod tests {
    use doc::{Axis, Tab};

    use super::*;

    fn test_ctx(vars: &[(&str, &str)]) -> CliContext {
        let mut env = hc::Env::new();
        for (k, v) in vars {
            env = env.with(*k, *v);
        }
        CliContext {
            session: "t".to_owned(),
            machine: None,
            paths: config::Paths::from_lookup(|_| None),
            env,
            config: config::Config::default(),
        }
    }

    fn test_doc() -> Document {
        let mut doc = Document::default();
        doc.new_space(
            "sp1",
            "one",
            "/tmp",
            Tab::new("tb1", "1", Node::terminal("p1", "t1")),
        )
        .unwrap();
        doc.split_pane("p1", Axis::Row, Node::terminal("p2", "t2"))
            .unwrap();
        doc.split_pane("p2", Axis::Row, Node::terminal("p3", "t3"))
            .unwrap();
        doc
    }

    #[test]
    fn resolve_caller_pane_precedence_and_validation() {
        let doc = test_doc();

        let all = test_ctx(&[
            ("HERDR_PANE_ID", "p1"),
            ("HC_TERMINAL_ID", "t2"),
            ("HERDR_ACTIVE_PANE_ID", "p3"),
        ]);
        assert_eq!(resolve_caller_pane(&doc, &all).as_deref(), Some("p1"));

        let term_and_active = test_ctx(&[
            ("HERDR_PANE_ID", "missing"),
            ("HC_TERMINAL_ID", "t2"),
            ("HERDR_ACTIVE_PANE_ID", "p3"),
        ]);
        assert_eq!(
            resolve_caller_pane(&doc, &term_and_active).as_deref(),
            Some("p2")
        );

        let active_only = test_ctx(&[("HERDR_ACTIVE_PANE_ID", "p3")]);
        assert_eq!(
            resolve_caller_pane(&doc, &active_only).as_deref(),
            Some("p3")
        );

        let invalid = test_ctx(&[("HERDR_ACTIVE_PANE_ID", "nope")]);
        assert_eq!(resolve_caller_pane(&doc, &invalid), None);
    }

    #[test]
    fn resolve_local_path_handles_relative_dot_parent_and_tilde() {
        let base = Path::new("/tmp/ws/repo");
        let home = "/tmp/home";
        assert_eq!(
            resolve_local_path_with(".", home, Some(base)),
            "/tmp/ws/repo"
        );
        assert_eq!(
            resolve_local_path_with("./sub", home, Some(base)),
            "/tmp/ws/repo/sub"
        );
        assert_eq!(
            resolve_local_path_with("../sib", home, Some(base)),
            "/tmp/ws/sib"
        );
        assert_eq!(
            resolve_local_path_with("a/b/../c", home, Some(base)),
            "/tmp/ws/repo/a/c"
        );
        assert_eq!(resolve_local_path_with("~", home, Some(base)), "/tmp/home");
        assert_eq!(
            resolve_local_path_with("~/proj", home, Some(base)),
            "/tmp/home/proj"
        );
        assert_eq!(
            resolve_local_path_with("/abs/dir/", home, Some(base)),
            "/abs/dir"
        );
        assert_eq!(
            resolve_local_path_with("  .  ", home, Some(base)),
            "/tmp/ws/repo"
        );
        assert_eq!(resolve_local_path_with("/..", home, Some(base)), "/");
        assert_eq!(
            resolve_local_path_with("../../rel", home, None),
            "../../rel"
        );
    }

    #[test]
    fn resolve_new_cwd_resolves_local_relative_and_tilde() {
        let doc = test_doc();
        let terminals = BTreeMap::new();
        let view = ViewSnapshot::default();
        let cur = std::env::current_dir().expect("cwd");
        let local = test_ctx(&[("HOME", "/tmp/test-home")]);

        assert_eq!(
            resolve_new_cwd(&local, &doc, &terminals, &view, Some("."), None, None),
            Some(normalize_lexical(&cur).to_string_lossy().into_owned())
        );
        assert_eq!(
            resolve_new_cwd(&local, &doc, &terminals, &view, Some("./sub"), None, None),
            Some(
                normalize_lexical(&cur.join("sub"))
                    .to_string_lossy()
                    .into_owned()
            )
        );
        assert_eq!(
            resolve_new_cwd(&local, &doc, &terminals, &view, Some("~/proj"), None, None),
            Some("/tmp/test-home/proj".to_owned())
        );

        let mut remote = test_ctx(&[("HOME", "/tmp/test-home")]);
        remote.machine = Some("box".to_owned());
        assert_eq!(
            resolve_new_cwd(&remote, &doc, &terminals, &view, Some("./sub"), None, None),
            Some("./sub".to_owned())
        );
        assert_eq!(
            resolve_new_cwd(&remote, &doc, &terminals, &view, Some("~/proj"), None, None),
            Some("~/proj".to_owned())
        );
    }

    #[tokio::test]
    async fn load_terminals_for_addrs_filters_finished_and_deduplicates() {
        let core = hc::TestCore::start().await;
        let client = core.client().await;
        let live1 = client
            .run(&RunParams {
                line: Some("sleep 30".into()),
                ..RunParams::default()
            })
            .await
            .expect("spawn live1");
        let live2 = client
            .run(&RunParams {
                line: Some("sleep 30".into()),
                ..RunParams::default()
            })
            .await
            .expect("spawn live2");
        let dead = client
            .run(&RunParams {
                line: Some("sleep 30".into()),
                ..RunParams::default()
            })
            .await
            .expect("spawn dead");
        client.kill(&dead.address).await.expect("kill dead");

        assert!(load_terminal(&client, None, &live1.address).await.is_some());
        assert!(load_terminal(&client, None, &dead.address).await.is_none());
        assert!(load_terminal(&client, None, "t99999").await.is_none());
        assert!(load_terminal(&client, None, "").await.is_none());

        let loaded = load_terminals_for_addrs(
            &client,
            None,
            [
                live1.address.as_str(),
                live1.address.as_str(),
                live2.address.as_str(),
                dead.address.as_str(),
                "t99999",
                "",
            ],
        )
        .await;
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains_key(&live1.address));
        assert!(loaded.contains_key(&live2.address));
        assert!(!loaded.contains_key(&dead.address));

        let single = load_terminal_map(&client, None, Some(&live1.address)).await;
        assert_eq!(single.len(), 1);
        assert!(single.contains_key(&live1.address));
        assert!(
            load_terminal_map(&client, None, Some(&dead.address))
                .await
                .is_empty()
        );

        let _ = client.kill(&live1.address).await;
        let _ = client.kill(&live2.address).await;
    }
}
