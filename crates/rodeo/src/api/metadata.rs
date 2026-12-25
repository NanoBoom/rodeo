use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::err;
use super::schema::{AgentSessionInfo, AgentSessionRefKind, MetaTokenEntry, RodeoMetaDoc};

pub const LABEL_AGENT_NAME: &str = "rodeo.agent.name";
pub const LABEL_AGENT_HOOK: &str = "rodeo.agent.hook";
pub const LABEL_AGENT_SESSION: &str = "rodeo.agent.session";
pub const LABEL_META: &str = "rodeo.meta";

pub const MAX_SOURCE_LEN: usize = 80;
pub const MAX_TOKEN_KEY_LEN: usize = 32;
pub const MAX_TOKEN_PATCH_KEYS: usize = 16;
pub const MAX_TOKENS_PER_RESOURCE: usize = 32;
pub const MAX_SEQ_SOURCES: usize = 32;
pub const MAX_TEXT_CHARS: usize = 80;
pub const MIN_TTL_MS: u64 = 1;
pub const MAX_TTL_MS: u64 = 86_400_000;

const RESERVED_TOKEN_KEYS: &[&str] = &["where"];

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaError {
    pub code: &'static str,
    pub message: String,
}

impl MetaError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: err::INVALID_ARGUMENT,
            message: message.into(),
        }
    }

    fn source_limit() -> Self {
        Self {
            code: err::METADATA_SEQUENCE_SOURCE_LIMIT,
            message: format!(
                "resource reached limit of {MAX_SEQ_SOURCES} sequenced metadata sources"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentNameLabel {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookLabel {
    pub source: String,
    pub agent: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    pub updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionLabel {
    pub source: String,
    pub agent: String,
    pub kind: AgentSessionRefKind,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_start_source: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

impl AgentSessionLabel {
    pub fn to_info(&self) -> AgentSessionInfo {
        AgentSessionInfo {
            source: self.source.clone(),
            agent: self.agent.clone(),
            kind: self.kind,
            value: self.value.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardedValue<T> {
    pub value: T,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
}

impl<T> GuardedValue<T> {
    pub fn is_active(&self, now_ms: u64) -> bool {
        self.expires_ms.is_none_or(|exp| exp > now_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenMetaEntry {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneMetaEnvelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<GuardedValue<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_agent: Option<GuardedValue<String>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub state_labels: HashMap<String, GuardedValue<String>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tokens: HashMap<String, TokenMetaEntry>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub seqs: HashMap<String, u64>,
}

pub fn validate_source_id(raw: &str) -> Result<String, MetaError> {
    if raw.is_empty() || raw.len() > MAX_SOURCE_LEN {
        return Err(MetaError::invalid(format!(
            "source id length must be 1..={MAX_SOURCE_LEN}"
        )));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
    {
        return Err(MetaError::invalid(format!(
            "invalid source id '{raw}': allowed [A-Za-z0-9:._-]"
        )));
    }
    Ok(raw.to_owned())
}

pub fn validate_token_key(key: &str) -> Result<String, MetaError> {
    if key.is_empty() || key.len() > MAX_TOKEN_KEY_LEN {
        return Err(MetaError::invalid(format!(
            "token key length must be 1..={MAX_TOKEN_KEY_LEN}"
        )));
    }
    if !key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(MetaError::invalid(format!(
            "invalid token key '{key}': allowed [A-Za-z0-9_-]"
        )));
    }
    if RESERVED_TOKEN_KEYS.contains(&key) {
        return Err(MetaError::invalid(format!(
            "token key '{key}' is reserved by rodeo"
        )));
    }
    Ok(key.to_owned())
}

pub fn validate_agent_name(name: &str) -> Result<String, MetaError> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return Err(MetaError::invalid(
            "agent name must match ^[a-z][a-z0-9_-]{0,31}$",
        ));
    }
    if !bytes[0].is_ascii_lowercase()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(MetaError::invalid(format!(
            "invalid agent name '{name}': must match ^[a-z][a-z0-9_-]{{0,31}}$"
        )));
    }
    Ok(name.to_owned())
}

pub fn validate_ttl_ms(ttl_ms: u64) -> Result<u64, MetaError> {
    if !(MIN_TTL_MS..=MAX_TTL_MS).contains(&ttl_ms) {
        return Err(MetaError::invalid(format!(
            "--ttl-ms must be within {MIN_TTL_MS}..={MAX_TTL_MS}"
        )));
    }
    Ok(ttl_ms)
}

pub fn validate_resume_argv(argv: &[String]) -> Result<(), MetaError> {
    if argv.is_empty() {
        return Ok(());
    }
    let first = &argv[0];
    if first.is_empty()
        || first.contains('/')
        || first
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(MetaError::invalid(
            "resume command must start with a plain command name on PATH",
        ));
    }
    if argv.iter().any(|arg| arg.contains('\'')) {
        return Err(MetaError::invalid(
            "resume command arguments cannot contain single quotes",
        ));
    }
    Ok(())
}

pub fn normalize_text(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_TEXT_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn check_and_record_seq(
    seqs: &mut HashMap<String, u64>,
    source: &str,
    seq: Option<u64>,
) -> Result<bool, MetaError> {
    let Some(seq) = seq else {
        return Ok(true);
    };
    if let Some(&last) = seqs.get(source) {
        if seq <= last {
            return Ok(false);
        }
        seqs.insert(source.to_owned(), seq);
        return Ok(true);
    }
    if seqs.len() >= MAX_SEQ_SOURCES {
        return Err(MetaError::source_limit());
    }
    seqs.insert(source.to_owned(), seq);
    Ok(true)
}

pub fn parse_pane_meta(terminal: &hc::Terminal) -> PaneMetaEnvelope {
    terminal
        .label(LABEL_META)
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

pub fn parse_agent_name(terminal: &hc::Terminal) -> Option<AgentNameLabel> {
    let raw = terminal.label(LABEL_AGENT_NAME)?;
    serde_json::from_str(raw).ok()
}

pub fn active_agent_name(
    terminal: &hc::Terminal,
    detection: &crate::agents::Detection,
) -> Option<String> {
    let label = parse_agent_name(terminal)?;
    if let Some(owner_app) = &label.owner_app
        && crate::agents::canonical(&owner_app.to_ascii_lowercase()) != detection.kind
    {
        return None;
    }
    if let (Some(owner_pid), Some(fg_pid)) =
        (label.owner_pid, terminal.foreground.as_ref().map(|f| f.pid))
        && owner_pid != fg_pid
    {
        return None;
    }
    Some(label.name)
}

pub fn parse_agent_hook(terminal: &hc::Terminal) -> Option<AgentHookLabel> {
    let raw = terminal.label(LABEL_AGENT_HOOK)?;
    serde_json::from_str(raw).ok()
}

pub fn parse_agent_session(terminal: &hc::Terminal) -> Option<AgentSessionLabel> {
    let raw = terminal.label(LABEL_AGENT_SESSION)?;
    serde_json::from_str(raw).ok()
}

/// Returns active pane tokens and any expired bare label keys to clear.
pub fn effective_tokens(
    terminal: &hc::Terminal,
    now_ms: u64,
) -> (HashMap<String, String>, Vec<String>) {
    let env = parse_pane_meta(terminal);
    let mut active = HashMap::new();
    let mut expired = Vec::new();
    for (k, entry) in &env.tokens {
        if entry.expires_ms.is_some_and(|exp| exp <= now_ms) {
            expired.push(k.clone());
        } else if let Some(val) = terminal.label(k)
            && !val.is_empty()
        {
            active.insert(k.clone(), val.to_owned());
        }
    }
    // Also expose plain non-namespaced user labels if not reserved or tracked as expired.
    for (k, v) in &terminal.labels {
        if v.is_empty()
            || k.contains('.')
            || RESERVED_TOKEN_KEYS.contains(&k.as_str())
            || env.tokens.contains_key(k)
        {
            continue;
        }
        active.entry(k.clone()).or_insert_with(|| v.clone());
    }
    (active, expired)
}

pub fn effective_workspace_tokens(
    meta: &RodeoMetaDoc,
    workspace_id: &str,
    now_ms: u64,
) -> HashMap<String, String> {
    let Some(entry) = meta.workspaces.get(workspace_id) else {
        return HashMap::new();
    };
    entry
        .tokens
        .iter()
        .filter(|(_, v)| v.expires_ms.is_none_or(|exp| exp > now_ms))
        .map(|(k, v)| (k.clone(), v.value.clone()))
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct PaneMetaPatch {
    pub source: String,
    pub agent: Option<String>,
    pub applies_to_source: Option<String>,
    pub title: Option<Option<String>>,
    pub display_agent: Option<Option<String>>,
    pub state_labels: Vec<(String, String)>,
    pub clear_state_labels: bool,
    pub tokens: Vec<(String, Option<String>)>,
    pub seq: Option<u64>,
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct PaneMetaUpdate {
    pub envelope: PaneMetaEnvelope,
    pub label_updates: Vec<(String, String)>,
    pub applied: bool,
}

fn apply_guarded_fields(
    env: &mut PaneMetaEnvelope,
    patch: &PaneMetaPatch,
    source: &str,
    applies_to: Option<&str>,
    expires_ms: Option<u64>,
) {
    if let Some(title) = &patch.title {
        env.title = title
            .as_deref()
            .and_then(normalize_text)
            .map(|value| GuardedValue {
                value,
                source: source.to_owned(),
                agent: patch.agent.clone(),
                applies_to_source: applies_to.map(str::to_owned),
                expires_ms,
            });
    }
    if let Some(display_agent) = &patch.display_agent {
        env.display_agent = display_agent
            .as_deref()
            .and_then(normalize_text)
            .map(|value| GuardedValue {
                value,
                source: source.to_owned(),
                agent: patch.agent.clone(),
                applies_to_source: applies_to.map(str::to_owned),
                expires_ms,
            });
    }
    if patch.clear_state_labels {
        env.state_labels.clear();
    }
    for (status, text) in &patch.state_labels {
        if let Some(value) = normalize_text(text) {
            env.state_labels.insert(
                status.clone(),
                GuardedValue {
                    value,
                    source: source.to_owned(),
                    agent: patch.agent.clone(),
                    applies_to_source: applies_to.map(str::to_owned),
                    expires_ms,
                },
            );
        } else {
            env.state_labels.remove(status);
        }
    }
}

pub fn apply_pane_meta_patch(
    terminal: &hc::Terminal,
    patch: &PaneMetaPatch,
    now_ms: u64,
) -> Result<PaneMetaUpdate, MetaError> {
    let source = validate_source_id(&patch.source)?;
    let applies_to = patch
        .applies_to_source
        .as_deref()
        .map(validate_source_id)
        .transpose()?;
    let expires_ms = patch
        .ttl_ms
        .map(validate_ttl_ms)
        .transpose()?
        .map(|ttl| now_ms.saturating_add(ttl));
    if patch.tokens.len() > MAX_TOKEN_PATCH_KEYS {
        return Err(MetaError::invalid(format!(
            "cannot patch more than {MAX_TOKEN_PATCH_KEYS} tokens at once"
        )));
    }
    let mut normalized_tokens = Vec::with_capacity(patch.tokens.len());
    for (k, v) in &patch.tokens {
        let key = validate_token_key(k)?;
        let val = v.as_deref().and_then(normalize_text);
        normalized_tokens.push((key, val));
    }

    let mut env = parse_pane_meta(terminal);
    if !check_and_record_seq(&mut env.seqs, &source, patch.seq)? {
        return Ok(PaneMetaUpdate {
            envelope: env,
            label_updates: Vec::new(),
            applied: false,
        });
    }

    let mut label_updates = Vec::new();
    let expired_keys: Vec<String> = env
        .tokens
        .iter()
        .filter(|(_, entry)| entry.expires_ms.is_some_and(|exp| exp <= now_ms))
        .map(|(k, _)| k.clone())
        .collect();
    for k in expired_keys {
        env.tokens.remove(&k);
        label_updates.push((k, String::new()));
    }
    if env.title.as_ref().is_some_and(|g| !g.is_active(now_ms)) {
        env.title = None;
    }
    if env
        .display_agent
        .as_ref()
        .is_some_and(|g| !g.is_active(now_ms))
    {
        env.display_agent = None;
    }
    env.state_labels.retain(|_, g| g.is_active(now_ms));

    apply_guarded_fields(&mut env, patch, &source, applies_to.as_deref(), expires_ms);

    // Tokens are intentionally NOT guarded by agent / applies_to_source.
    for (key, value) in normalized_tokens {
        if let Some(val) = value {
            if !env.tokens.contains_key(&key) && env.tokens.len() >= MAX_TOKENS_PER_RESOURCE {
                return Err(MetaError::invalid(format!(
                    "resource reached limit of {MAX_TOKENS_PER_RESOURCE} active tokens"
                )));
            }
            env.tokens.insert(
                key.clone(),
                TokenMetaEntry {
                    source: source.clone(),
                    expires_ms,
                },
            );
            label_updates.push((key, val));
        } else {
            env.tokens.remove(&key);
            label_updates.push((key, String::new()));
        }
    }

    let json = serde_json::to_string(&env)
        .map_err(|e| MetaError::invalid(format!("cannot encode pane metadata: {e}")))?;
    label_updates.push((LABEL_META.to_owned(), json));

    Ok(PaneMetaUpdate {
        envelope: env,
        label_updates,
        applied: true,
    })
}

pub fn apply_workspace_meta_patch(
    doc: &mut RodeoMetaDoc,
    workspace_id: &str,
    source: &str,
    tokens: &[(String, Option<String>)],
    seq: Option<u64>,
    ttl_ms: Option<u64>,
    now_ms: u64,
) -> Result<bool, MetaError> {
    let source = validate_source_id(source)?;
    let expires_ms = ttl_ms
        .map(validate_ttl_ms)
        .transpose()?
        .map(|ttl| now_ms.saturating_add(ttl));
    if tokens.len() > MAX_TOKEN_PATCH_KEYS {
        return Err(MetaError::invalid(format!(
            "cannot patch more than {MAX_TOKEN_PATCH_KEYS} tokens at once"
        )));
    }
    let mut normalized = Vec::with_capacity(tokens.len());
    for (k, v) in tokens {
        let key = validate_token_key(k)?;
        let val = v.as_deref().and_then(normalize_text);
        normalized.push((key, val));
    }

    let entry = doc.workspaces.entry(workspace_id.to_owned()).or_default();
    if !check_and_record_seq(&mut entry.seqs, &source, seq)? {
        return Ok(false);
    }
    entry
        .tokens
        .retain(|_, v| v.expires_ms.is_none_or(|exp| exp > now_ms));

    for (key, value) in normalized {
        match value {
            Some(val) => {
                if !entry.tokens.contains_key(&key) && entry.tokens.len() >= MAX_TOKENS_PER_RESOURCE
                {
                    return Err(MetaError::invalid(format!(
                        "resource reached limit of {MAX_TOKENS_PER_RESOURCE} active tokens"
                    )));
                }
                entry.tokens.insert(
                    key,
                    MetaTokenEntry {
                        value: val,
                        expires_ms,
                    },
                );
            }
            None => {
                entry.tokens.remove(&key);
            }
        }
    }
    Ok(true)
}

pub fn remove_workspace_meta(doc: &mut RodeoMetaDoc, workspace_id: &str) -> bool {
    doc.workspaces.remove(workspace_id).is_some()
}

pub fn guarded_matches(
    guard_agent: Option<&str>,
    guard_source: Option<&str>,
    active_agent: Option<&str>,
    active_hook_source: Option<&str>,
) -> bool {
    if let Some(expected_agent) = guard_agent {
        let norm = crate::agents::canonical(&expected_agent.to_ascii_lowercase());
        if active_agent != Some(norm.as_str()) {
            return false;
        }
    }
    if let Some(expected_source) = guard_source
        && active_hook_source != Some(expected_source)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_sources_tokens_reserved_where_and_agent_names() {
        assert!(validate_source_id("claude-hook:1.0_a").is_ok());
        assert!(validate_source_id("").is_err());
        assert!(validate_source_id("bad space").is_err());
        assert!(validate_source_id(&"a".repeat(81)).is_err());

        assert!(validate_token_key("env_1-a").is_ok());
        assert!(validate_token_key("where").is_err());
        assert!(validate_token_key("herdr.space").is_err());
        assert!(validate_token_key(&"k".repeat(33)).is_err());

        assert!(validate_agent_name("reviewer_1-a").is_ok());
        assert!(validate_agent_name("Reviewer").is_err());
        assert!(validate_agent_name("1bot").is_err());

        assert!(validate_ttl_ms(0).is_err());
        assert!(validate_ttl_ms(1).is_ok());
        assert!(validate_ttl_ms(86_400_000).is_ok());
        assert!(validate_ttl_ms(86_400_001).is_err());

        assert!(validate_resume_argv(&["claude".into(), "--resume".into(), "abc".into()]).is_ok());
        assert!(validate_resume_argv(&["/usr/bin/claude".into()]).is_err());
        assert!(validate_resume_argv(&["claude".into(), "it's".into()]).is_err());
    }

    #[test]
    fn text_normalization_trims_strips_controls_and_truncates() {
        assert_eq!(
            normalize_text("  hi\x07\nthere  "),
            Some("hithere".to_owned())
        );
        assert_eq!(normalize_text("   \x1b\t  "), None);
        let long = "x".repeat(120);
        assert_eq!(normalize_text(&long).unwrap().chars().count(), 80);
    }

    #[test]
    fn pane_meta_handles_ttl_expiry_seq_dedup_and_32_source_limit() {
        let mut term = hc::Terminal::default();
        let patch = PaneMetaPatch {
            source: "ci".into(),
            tokens: vec![("env".into(), Some("staging".into()))],
            seq: Some(5),
            ttl_ms: Some(1000),
            ..PaneMetaPatch::default()
        };
        let u = apply_pane_meta_patch(&term, &patch, 100).unwrap();
        assert!(u.applied);
        for (k, v) in u.label_updates {
            if v.is_empty() {
                term.labels.remove(&k);
            } else {
                term.labels.insert(k, v);
            }
        }
        let (active, expired) = effective_tokens(&term, 500);
        assert_eq!(active.get("env").map(String::as_str), Some("staging"));
        assert!(expired.is_empty());

        // Guarded metadata matches canonicalized agent name and prunes expired entries on patch.
        assert!(guarded_matches(
            Some("claude-code"),
            None,
            Some("claude"),
            None
        ));
        assert!(!guarded_matches(Some("codex"), None, Some("claude"), None));
        let gp = PaneMetaPatch {
            source: "ci".into(),
            title: Some(Some("temp".into())),
            ttl_ms: Some(100),
            ..PaneMetaPatch::default()
        };
        let gu = apply_pane_meta_patch(&term, &gp, 100).unwrap();
        term.labels.insert(
            LABEL_META.into(),
            gu.label_updates
                .iter()
                .find(|(k, _)| k == LABEL_META)
                .unwrap()
                .1
                .clone(),
        );
        let noop = PaneMetaPatch {
            source: "ci".into(),
            ..PaneMetaPatch::default()
        };
        let pruned = apply_pane_meta_patch(&term, &noop, 500).unwrap();
        assert!(pruned.envelope.title.is_none());

        // active_agent_name invalidates stale owner_app / owner_pid.
        let det = crate::agents::Detection {
            state: crate::agents::State::Idle,
            kind: "claude".into(),
            authority: crate::agents::SourceAuthority::Osc7501,
            warning: None,
        };
        let mut owned = hc::Terminal {
            foreground: Some(hc::Foreground {
                pid: 42,
                name: "claude".into(),
                argv: vec!["claude".into()],
                cwd: "/tmp".into(),
            }),
            ..hc::Terminal::default()
        };
        owned.labels.insert(
            LABEL_AGENT_NAME.into(),
            r#"{"name":"bot","owner_app":"claude-code","owner_pid":42}"#.into(),
        );
        assert_eq!(active_agent_name(&owned, &det).as_deref(), Some("bot"));
        owned.foreground.as_mut().unwrap().pid = 99;
        assert_eq!(active_agent_name(&owned, &det), None);
        owned.foreground.as_mut().unwrap().pid = 42;
        owned.labels.insert(
            LABEL_AGENT_NAME.into(),
            r#"{"name":"bot","owner_app":"codex","owner_pid":42}"#.into(),
        );
        assert_eq!(active_agent_name(&owned, &det), None);

        let (active_after, expired_after) = effective_tokens(&term, 1100);
        assert!(!active_after.contains_key("env"));
        assert_eq!(expired_after, vec!["env".to_owned()]);

        // Stale seq is silently ignored.
        let stale = PaneMetaPatch {
            source: "ci".into(),
            tokens: vec![("env".into(), Some("prod".into()))],
            seq: Some(5),
            ..PaneMetaPatch::default()
        };
        assert!(!apply_pane_meta_patch(&term, &stale, 200).unwrap().applied);

        // 32-source lifetime limit.
        let mut doc = RodeoMetaDoc::default();
        for i in 0..32 {
            assert!(
                apply_workspace_meta_patch(
                    &mut doc,
                    "sp1",
                    &format!("src{i}"),
                    &[],
                    Some(1),
                    None,
                    100
                )
                .unwrap()
            );
        }
        let err = apply_workspace_meta_patch(&mut doc, "sp1", "src32", &[], Some(1), None, 100)
            .unwrap_err();
        assert_eq!(err.code, err::METADATA_SEQUENCE_SOURCE_LIMIT);

        // GC removes workspace entry.
        assert!(remove_workspace_meta(&mut doc, "sp1"));
        assert!(doc.workspaces.is_empty());
    }
}
