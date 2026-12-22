use std::collections::BTreeMap;
use std::time::Duration;

use hc::ExecParams;

const ADJECTIVES: [&str; 8] = [
    "brave", "calm", "clear", "green", "lucky", "quiet", "rapid", "silver",
];
const NOUNS: [&str; 8] = [
    "river", "cloud", "field", "forest", "harbor", "meadow", "stone", "valley",
];

pub const LOOK_SCRIPT: &str = r#"dir=$1
case "$dir" in
  "~") dir=$HOME ;;
  "~/"*) dir="$HOME/${dir#??}" ;;
esac
cd "$dir" 2>/dev/null || exit 3
printf '%s\n' "$HOME"
git rev-parse --show-toplevel || exit 4
git rev-parse --path-format=absolute --git-common-dir || exit 4
git worktree list --porcelain"#;

pub const LOOK_TRUSTED_SCRIPT: &str = r#"dir=$1
case "$dir" in
  "~") dir=$HOME ;;
  "~/"*) dir="$HOME/${dir#??}" ;;
esac
cd "$dir" 2>/dev/null || exit 3
printf '%s\n' "$HOME"
top=$(git -c safe.directory='*' rev-parse --show-toplevel) || exit 4
printf '%s\n' "$top"
git -c safe.directory="$top" rev-parse --path-format=absolute --git-common-dir || exit 4
git -c safe.directory="$top" worktree list --porcelain"#;

pub const ADD_SCRIPT: &str = r#"if [ -n "$6" ]; then
  if git -c safe.directory="$1" -C "$1" show-ref --verify --quiet "refs/heads/$3"; then
    git -c safe.directory="$1" -C "$2" worktree add -- "$4" "$3"
  else
    git -c safe.directory="$1" -C "$2" worktree add -b "$3" -- "$4" "$5"
  fi
else
  if git -C "$1" show-ref --verify --quiet "refs/heads/$3"; then
    git -C "$2" worktree add -- "$4" "$3"
  else
    git -C "$2" worktree add -b "$3" -- "$4" "$5"
  fi
fi"#;

pub const SLOW_TIMEOUT: Duration = Duration::from_secs(600);
pub const LOOK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub path: String,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub prunable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub branch: Option<String>,
    pub label: String,
    pub status: &'static str,
    pub shown_in: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub home: String,
    pub top: String,
    pub main: String,
    pub checkouts: Vec<Checkout>,
}

impl Repo {
    pub fn name(&self) -> &str {
        folder_name(&self.main)
    }

    pub fn linked(&self) -> bool {
        self.top != self.main
    }

    pub fn key(&self) -> String {
        format!("{}/.git", self.main.trim_end_matches('/'))
    }
}

pub fn folder_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

pub fn generated_branch(seed: u64) -> String {
    let adjective = ADJECTIVES[usize::try_from(seed % 8).unwrap_or(0)];
    let noun = NOUNS[usize::try_from((seed / 8) % 8).unwrap_or(0)];
    format!("worktree/{adjective}-{noun}-{:04x}", seed & 0xffff)
}

pub fn slug(branch: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in branch.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "worktree".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn worktree_root(directory: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    let directory = directory.trim();
    let root = if directory.is_empty() || directory == "~" {
        home.to_owned()
    } else if let Some(rest) = directory.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else if directory.starts_with('/') {
        directory.to_owned()
    } else {
        format!("{home}/{directory}")
    };
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        "/".to_owned()
    } else {
        root.to_owned()
    }
}

pub fn checkout_path(root: &str, repo: &str, branch: &str) -> String {
    format!("{}/{repo}/{}", root.trim_end_matches('/'), slug(branch))
}

pub fn parse_porcelain(out: &str) -> Vec<Checkout> {
    let mut list = Vec::new();
    for block in out.split("\n\n") {
        let mut current: Option<Checkout> = None;
        for line in block.lines() {
            if let Some(path) = line.strip_prefix("worktree ") {
                current = Some(Checkout {
                    path: path.to_owned(),
                    branch: None,
                    bare: false,
                    detached: false,
                    prunable: false,
                });
                continue;
            }
            let Some(checkout) = current.as_mut() else {
                continue;
            };
            if let Some(branch) = line.strip_prefix("branch ") {
                checkout.branch = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_owned(),
                );
            } else if line == "bare" {
                checkout.bare = true;
            } else if line == "detached" {
                checkout.detached = true;
            } else if line.starts_with("prunable") {
                checkout.prunable = true;
            }
        }
        list.extend(current);
    }
    list
}

pub fn parse_look(out: &str) -> Option<Repo> {
    let mut lines = out.splitn(4, '\n');
    let home = lines.next()?.trim_end().to_owned();
    let top = lines.next()?.trim_end().to_owned();
    let common = lines.next()?.trim_end().trim_end_matches('/');
    let main = common.strip_suffix("/.git").unwrap_or(common).to_owned();
    let checkouts = parse_porcelain(lines.next().unwrap_or(""));
    (!top.is_empty() && !main.is_empty()).then_some(Repo {
        home,
        top,
        main,
        checkouts,
    })
}

pub fn inside(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
    path == dir
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn shown_in<'a>(
    checkout: &str,
    all: &[Checkout],
    places: &'a [(String, String)],
) -> Option<&'a str> {
    places
        .iter()
        .find(|(_, at)| {
            inside(at, checkout)
                && !all.iter().any(|other| {
                    other.path != checkout
                        && other.path.len() > checkout.len()
                        && inside(at, &other.path)
                })
        })
        .map(|(key, _)| key.as_str())
}

pub fn entries(repo: &Repo, places: &[(String, String)]) -> Vec<Entry> {
    repo.checkouts
        .iter()
        .filter(|c| !c.bare && !c.prunable)
        .map(|c| {
            let shown = shown_in(&c.path, &repo.checkouts, places).map(str::to_owned);
            let status = if shown.is_some() {
                "open"
            } else if c.branch.is_some() {
                ""
            } else if c.detached && c.path != repo.main {
                "detached"
            } else {
                "root"
            };
            Entry {
                label: c
                    .branch
                    .clone()
                    .unwrap_or_else(|| folder_name(&c.path).to_owned()),
                path: c.path.clone(),
                branch: c.branch.clone(),
                status,
                shown_in: shown,
            }
        })
        .collect()
}

pub fn is_force_needed(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    (lower.contains("contains modified or untracked files") && lower.contains("use --force"))
        || lower.contains("working trees containing submodules cannot be moved or removed")
        || lower.contains("is not a working tree")
        || lower.contains("is not a worktree")
}

pub fn validate_git_arg(flag: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{flag} cannot be empty"));
    }
    if value.starts_with('-') {
        return Err(format!("{flag} cannot start with '-': '{value}'"));
    }
    Ok(())
}

pub fn git_env() -> BTreeMap<String, String> {
    BTreeMap::from([("LC_ALL".to_owned(), "C".to_owned())])
}

pub fn exec_failure(exec: &hc::Exec, what: &str) -> String {
    let stderr = String::from_utf8_lossy(&exec.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&exec.stdout).trim().to_owned();
    [stderr, stdout]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{what} failed"))
}

pub fn look_params(cwd: String, on: Option<String>, trust_repository: bool) -> ExecParams {
    let script = if trust_repository {
        LOOK_TRUSTED_SCRIPT
    } else {
        LOOK_SCRIPT
    };
    ExecParams {
        argv: vec!["sh".into(), "-c".into(), script.into(), "sh".into(), cwd],
        on,
        env: git_env(),
        timeout: Some(LOOK_TIMEOUT),
        ..ExecParams::default()
    }
}

pub fn add_params(
    main: String,
    top: String,
    branch: String,
    path: String,
    base: Option<String>,
    on: Option<String>,
    trust_repository: bool,
) -> ExecParams {
    let trust = if trust_repository { "1" } else { "" };
    ExecParams {
        argv: vec![
            "sh".into(),
            "-c".into(),
            ADD_SCRIPT.into(),
            "sh".into(),
            main,
            top,
            branch,
            path,
            base.unwrap_or_else(|| "HEAD".to_owned()),
            trust.to_owned(),
        ],
        on,
        env: git_env(),
        timeout: Some(SLOW_TIMEOUT),
        ..ExecParams::default()
    }
}

pub fn remove_params(
    main: String,
    path: String,
    force: bool,
    on: Option<String>,
    trust_repository: bool,
) -> ExecParams {
    let mut argv = vec!["git".into()];
    if trust_repository {
        argv.push("-c".into());
        argv.push(format!("safe.directory={main}"));
    }
    argv.extend(["-C".into(), main, "worktree".into(), "remove".into()]);
    if force {
        argv.push("--force".into());
    }
    argv.push("--".into());
    argv.push(path);
    ExecParams {
        argv,
        on,
        env: git_env(),
        timeout: Some(SLOW_TIMEOUT),
        ..ExecParams::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_look_and_porcelain_work() {
        let out = "/h\n/w/wt/repo/a\n/r/.git\nworktree /r\nbranch refs/heads/main\n\nworktree /w/wt/repo/a\nbranch refs/heads/a\n\nworktree /w/bare\nbare\n\nworktree /w/gone\nprunable gone\n";
        let repo = parse_look(out).expect("repo");
        assert_eq!(repo.home, "/h");
        assert_eq!(repo.main, "/r");
        assert!(repo.linked());
        assert_eq!(repo.checkouts.len(), 4);
        assert!(repo.checkouts[2].bare);
        assert!(repo.checkouts[3].prunable);
        let list = entries(&repo, &[("sp1".into(), "/w/wt/repo/a/sub".into())]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].shown_in.as_deref(), Some("sp1"));
        assert_eq!(list[1].status, "open");
    }

    #[test]
    fn branch_slug_and_paths() {
        assert_eq!(slug("feat/my branch!"), "feat-my-branch");
        assert_eq!(slug("///"), "worktree");
        assert_eq!(worktree_root("~/wt", "/home/u"), "/home/u/wt");
        assert_eq!(
            checkout_path("/home/u/wt", "app", "feat/x"),
            "/home/u/wt/app/feat-x"
        );
        assert!(generated_branch(42).starts_with("worktree/"));
    }

    #[test]
    fn trust_repository_uses_scoped_safe_directory_only() {
        let untrusted = remove_params("/repo".into(), "/wt/a".into(), false, None, false);
        assert!(!untrusted.argv.iter().any(|a| a.contains("safe.directory")));
        let trusted = remove_params("/repo".into(), "/wt/a".into(), true, None, true);
        assert!(
            trusted
                .argv
                .windows(2)
                .any(|w| w[0] == "-c" && w[1] == "safe.directory=/repo")
        );
        assert!(trusted.argv.contains(&"--force".to_owned()));
        let look_t = look_params("/repo".into(), None, true);
        assert!(look_t.argv[2].contains("safe.directory"));
        let add_t = add_params(
            "/repo".into(),
            "/repo".into(),
            "feat".into(),
            "/wt/feat".into(),
            Some("origin/main".into()),
            None,
            true,
        );
        assert_eq!(add_t.argv[8], "origin/main");
        assert_eq!(add_t.argv[9], "1");
    }

    #[test]
    fn force_needed_detects_dirty_messages() {
        assert!(is_force_needed(
            "fatal: '/wt' contains modified or untracked files, use --force to delete it"
        ));
        assert!(!is_force_needed("fatal: unknown error"));
    }

    #[test]
    fn look_scripts_expand_tilde_in_posix_sh() {
        let base = std::env::temp_dir().join(format!(
            "rodeo-look-tilde-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        let status = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .arg(&repo)
            .status()
            .expect("git init");
        assert!(status.success());

        let canonical_repo = std::fs::canonicalize(&repo).unwrap();
        let canonical_home = std::fs::canonicalize(&base).unwrap();

        for (label, script) in [
            ("LOOK_SCRIPT", LOOK_SCRIPT),
            ("LOOK_TRUSTED_SCRIPT", LOOK_TRUSTED_SCRIPT),
        ] {
            for target in ["~/repo", "~"] {
                let mut cmd = std::process::Command::new("/bin/sh");
                cmd.args(["-c", script, "sh", target])
                    .env("HOME", &base)
                    .env("LC_ALL", "C");
                let out = cmd.output().expect("sh runs");
                if target == "~/repo" {
                    assert!(
                        out.status.success(),
                        "{label} {target} failed: {:?}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    let parsed =
                        parse_look(&String::from_utf8_lossy(&out.stdout)).expect("parse_look");
                    assert_eq!(std::path::PathBuf::from(&parsed.home), base);
                    assert_eq!(std::fs::canonicalize(&parsed.top).unwrap(), canonical_repo);
                    assert_eq!(std::fs::canonicalize(&parsed.main).unwrap(), canonical_repo);
                } else {
                    // "~" is not a git repo, so cd succeeds and git rev-parse exits 4 (not 3).
                    assert_eq!(
                        out.status.code(),
                        Some(4),
                        "{label} {target} expected exit 4 after cd $HOME, got {:?}, stdout={:?}",
                        out.status.code(),
                        String::from_utf8_lossy(&out.stdout)
                    );
                    let first_line = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    assert_eq!(std::fs::canonicalize(&first_line).unwrap(), canonical_home);
                }
            }
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
