mod agent;
mod api_cmd;
mod completion;
mod machine;
mod notification;
mod pane;
mod pane_io;
mod pane_layout;
mod server;
mod status;
mod tab;
mod terminal;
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
        ApiGroup::Terminal => terminal::handle(ctx, args).await,
        ApiGroup::Notification => notification::handle(ctx, args).await,
        ApiGroup::Status => status::handle(ctx, args).await,
        ApiGroup::Api => api_cmd::handle(ctx, args).await,
        ApiGroup::Completion => completion::handle(ctx, args),
        ApiGroup::Server => server::handle(ctx, args).await,
        ApiGroup::Machine => machine::handle(ctx, args).await,
    }
}
