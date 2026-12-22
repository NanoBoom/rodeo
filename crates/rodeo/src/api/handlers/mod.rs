mod agent;
mod pane;
mod pane_io;
mod pane_layout;
mod tab;
mod workspace;
mod worktree;

use super::{ApiGroup, CliContext, CliOutcome};

pub async fn dispatch(ctx: &CliContext, group: ApiGroup, args: &[String]) -> CliOutcome {
    match group {
        ApiGroup::Workspace => workspace::handle(ctx, args).await,
        ApiGroup::Worktree => worktree::handle(ctx, args).await,
        ApiGroup::Tab => tab::handle(ctx, args).await,
        ApiGroup::Pane => pane::handle(ctx, args).await,
        ApiGroup::Agent => agent::handle(ctx, args).await,
    }
}
