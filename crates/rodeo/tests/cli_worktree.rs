use std::path::Path;

use hc::TestCore;
use rodeo::api::{ApiGroup, CliContext, CliOutcome, err, run_cli};

fn ctx_for(core: &TestCore) -> CliContext {
    let paths = config::Paths::from_lookup(|k| core.env().get(k).map(ToOwned::to_owned));
    CliContext {
        session: "t".to_owned(),
        machine: None,
        env: core.env().clone(),
        paths,
        config: config::Config::default(),
    }
}

fn s(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

fn git(core: &TestCore, dir: &Path, args: &[&str]) -> String {
    let out = core
        .command("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test]
async fn worktree_list_create_open_and_remove_preserves_branch() {
    let core = TestCore::start().await;
    let ctx = ctx_for(&core);

    let repo = core.root().join("myrepo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&core, &repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(&core, &repo, &["add", "."]);
    git(&core, &repo, &["commit", "-qm", "init"]);

    // Non-git directory returns not_git_worktree
    let non_git = core.root().join("plain");
    std::fs::create_dir_all(&non_git).unwrap();
    let ng = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&["list", "--cwd", &non_git.display().to_string(), "--json"]),
    )
    .await;
    assert!(matches!(
        ng,
        CliOutcome::ApiError { code, .. } if code == err::NOT_GIT_WORKTREE
    ));

    // list from repo cwd
    let CliOutcome::Json { result: listed, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&["list", "--cwd", &repo.display().to_string(), "--json"]),
    )
    .await
    else {
        panic!("worktree list failed");
    };
    assert_eq!(listed["type"], "worktree_list");
    assert_eq!(listed["worktrees"].as_array().unwrap().len(), 1);

    // create linked worktree (default --no-focus)
    let custom_path = core.root().join("wt-feature");
    let CliOutcome::Json {
        result: created, ..
    } = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&[
            "create",
            "--cwd",
            &repo.display().to_string(),
            "--branch",
            "feat/cli",
            "--path",
            &custom_path.display().to_string(),
            "--trust-repository",
        ]),
    )
    .await
    else {
        panic!("worktree create failed");
    };
    assert_eq!(created["type"], "worktree_created");
    let wt_ws = created["workspace"]["workspace_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(custom_path.join("README.md").exists());

    // open existing already-open worktree returns already_open=true
    let CliOutcome::Json { result: opened, .. } = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&[
            "open",
            "--cwd",
            &repo.display().to_string(),
            "--branch",
            "feat/cli",
        ]),
    )
    .await
    else {
        panic!("worktree open failed");
    };
    assert_eq!(opened["type"], "worktree_opened");
    assert_eq!(opened["already_open"], true);
    assert_eq!(opened["workspace"]["workspace_id"], wt_ws);

    // linked worktree as source fails with linked_worktree_source
    let from_linked = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&["list", "--workspace", &wt_ws]),
    )
    .await;
    assert!(matches!(
        from_linked,
        CliOutcome::ApiError { code, .. } if code == err::LINKED_WORKTREE_SOURCE
    ));

    // dirty worktree remove without --force fails with worktree_dirty
    std::fs::write(custom_path.join("dirty.txt"), "x").unwrap();
    let dirty_rm = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&["remove", "--workspace", &wt_ws]),
    )
    .await;
    assert!(matches!(
        dirty_rm,
        CliOutcome::ApiError { code, .. } if code == err::WORKTREE_DIRTY
    ));

    // remove with --force succeeds and never deletes the branch
    let CliOutcome::Json {
        result: removed, ..
    } = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&["remove", "--workspace", &wt_ws, "--force"]),
    )
    .await
    else {
        panic!("worktree remove --force failed");
    };
    assert_eq!(removed["type"], "worktree_removed");
    assert_eq!(removed["forced"], true);
    assert!(!custom_path.exists());
    let branches = git(&core, &repo, &["branch", "--list", "feat/cli"]);
    assert!(
        branches.contains("feat/cli"),
        "branch must never be deleted"
    );

    // Regression: workspace + cwd mutual exclusion and option-like branch rejected (exit 2).
    let both = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&[
            "list",
            "--workspace",
            "sp1",
            "--cwd",
            &repo.display().to_string(),
        ]),
    )
    .await;
    assert_eq!(both.exit_code(), 2);

    let bad_branch = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&[
            "create",
            "--cwd",
            &repo.display().to_string(),
            "--branch",
            "--upload-pack=bad",
        ]),
    )
    .await;
    assert_eq!(bad_branch.exit_code(), 2);

    // Regression: worktree open on closed checkout returns already_open=false and populates workspace.worktree.
    let wt_open_path = core.root().join("wt-open");
    git(
        &core,
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "feat/reopen",
            &wt_open_path.display().to_string(),
        ],
    );
    let CliOutcome::Json {
        result: newly_opened,
        ..
    } = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&[
            "open",
            "--cwd",
            &repo.display().to_string(),
            "--path",
            &wt_open_path.display().to_string(),
        ]),
    )
    .await
    else {
        panic!("worktree open closed failed");
    };
    assert_eq!(newly_opened["already_open"], false);
    assert_eq!(
        newly_opened["workspace"]["worktree"]["is_linked_worktree"],
        true
    );

    // Regression: workspace get populates worktree field for git workspace.
    let main_ws_out = run_cli(
        ctx.clone(),
        ApiGroup::Workspace,
        s(&["create", "--cwd", &repo.display().to_string()]),
    )
    .await;
    let CliOutcome::Json { result: mws, .. } = main_ws_out else {
        panic!("main ws create failed");
    };
    let main_ws_id = mws["workspace"]["workspace_id"].as_str().unwrap();
    assert_eq!(mws["workspace"]["worktree"]["is_linked_worktree"], false);

    // Regression: worktree remove on main repo fails with not_linked_worktree.
    let rm_main = run_cli(
        ctx.clone(),
        ApiGroup::Worktree,
        s(&["remove", "--workspace", main_ws_id]),
    )
    .await;
    assert!(matches!(
        rm_main,
        CliOutcome::ApiError { code, .. } if code == err::NOT_LINKED_WORKTREE
    ));
}
