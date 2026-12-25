use std::io::IsTerminal;
use std::os::fd::AsFd;
use std::process::ExitCode;

use rodeo::app::{Msg, Options};
use rodeo::cli::{self, Command, USAGE};
use rodeo::runtime::Runner;
use rodeo::{host, logging};

fn main() -> ExitCode {
    let command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("rodeo: {error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let paths = config::Paths::from_env();
    match command {
        Command::Help => {
            println!("{}", cli::help(colored()));
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("{}", cli::version());
            ExitCode::SUCCESS
        }
        Command::DefaultConfig => {
            print!("{}", config::default_config_text());
            ExitCode::SUCCESS
        }
        Command::ConfigCheck => check(&paths),
        Command::ResetKeys => reset_keys(&paths),
        Command::Run { session } => run(&paths, session.as_deref()),
        Command::Api {
            session,
            machine,
            group,
            args,
        } => run_api(paths, session, machine, group, args),
    }
}

fn run_api(
    paths: config::Paths,
    session: Option<String>,
    machine: Option<String>,
    group: rodeo::api::ApiGroup,
    args: Vec<String>,
) -> ExitCode {
    use rodeo::api::{CliContext, CliOutcome};
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("rodeo: {error}");
            return ExitCode::FAILURE;
        }
    };
    let ctx = CliContext::from_env(paths, session, machine);
    let outcome = runtime.block_on(rodeo::api::run_cli(ctx, group, args));
    let code = ExitCode::from(outcome.exit_code());
    match outcome {
        CliOutcome::Json { id, result } => {
            let payload = serde_json::json!({ "id": id, "result": result });
            println!("{payload}");
        }
        CliOutcome::RawText(text) => {
            print!("{text}");
        }
        CliOutcome::Silent => {}
        CliOutcome::Help(text) => {
            println!("{text}");
        }
        CliOutcome::ApiError { id, code, message } => {
            let payload = serde_json::json!({
                "id": id,
                "error": { "code": code, "message": message }
            });
            eprintln!("{payload}");
        }
        CliOutcome::Failure { stdout, stderr } => {
            if let Some(out) = stdout {
                print!("{out}");
            }
            if let Some(err) = stderr {
                eprint!("{err}");
            }
        }
        CliOutcome::UsageError(message) => {
            eprintln!("{message}");
        }
    }
    code
}

fn colored() -> bool {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    std::io::stdout().is_terminal() && !no_color
}

fn check(paths: &config::Paths) -> ExitCode {
    match config::check(&paths.config) {
        Ok(()) => {
            println!("config: ok ({})", paths.config.display());
            ExitCode::SUCCESS
        }
        Err(diagnostics) => {
            println!("config: issues found ({})", paths.config.display());
            for diagnostic in diagnostics {
                println!("  {diagnostic}");
            }
            ExitCode::FAILURE
        }
    }
}

fn reset_keys(paths: &config::Paths) -> ExitCode {
    match config::reset_keys(&paths.config) {
        Ok(config::ResetKeys::NoFile) => {
            println!("no config file at {}", paths.config.display());
            ExitCode::SUCCESS
        }
        Ok(config::ResetKeys::NoKeys) => {
            println!("no key settings in {}", paths.config.display());
            ExitCode::SUCCESS
        }
        Ok(config::ResetKeys::Reset { backup }) => {
            println!(
                "reset keys in {}; backup at {}",
                paths.config.display(),
                backup.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("rodeo: cannot reset keys: {error}");
            ExitCode::FAILURE
        }
    }
}

fn hostname() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .split('.')
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn options(paths: &config::Paths, session: Option<&str>) -> Result<Options, ExitCode> {
    let mut notes = Vec::new();
    match paths.migrate() {
        Ok(Some(migration)) => {
            let note = format!(
                "copied {} to {}",
                migration.from.display(),
                migration.to.display()
            );
            eprintln!("rodeo: {note}");
            notes.push(note);
        }
        Ok(None) => {}
        Err(error) => eprintln!("rodeo: cannot copy the Herdr config: {error}"),
    }
    let loaded = config::Config::load(&paths.config);
    let caller = std::env::var("HC_TERMINAL_ID")
        .ok()
        .filter(|id| !id.is_empty());
    if let Some(id) = &caller
        && !loaded.config.experimental.allow_nested
    {
        eprintln!(
            "rodeo: this shell runs inside hc terminal {id}; set experimental.allow_nested = true in {} to open rodeo here",
            paths.config.display()
        );
        return Err(ExitCode::FAILURE);
    }
    let mut env = hc::Env::current();
    let session_name = rodeo::api::resolve_session(session, |k| std::env::var(k).ok());
    env.set("HC_SESSION", &session_name);
    Ok(Options {
        env,
        config_path: paths.config.clone(),
        prefs_path: paths.preferences(&session_name),
        loaded,
        host: rodeo::app::HostInfo::default(),
        caller,
        notes,
        hostname: hostname(),
        launch_dir: std::env::current_dir()
            .ok()
            .map(|d| d.to_string_lossy().into_owned()),
    })
}

fn run(paths: &config::Paths, session: Option<&str>) -> ExitCode {
    let mut options = match options(paths, session) {
        Ok(options) => options,
        Err(code) => return code,
    };
    logging::init(&paths.state);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "rodeo starting");
    host::install_panic_hook();
    let guard = match host::enter() {
        Ok(guard) => guard,
        Err(error) => {
            host::restore();
            eprintln!("rodeo: cannot set up the terminal: {error}");
            return ExitCode::FAILURE;
        }
    };
    options.host = host::probe();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            drop(guard);
            eprintln!("rodeo: {error}");
            return ExitCode::FAILURE;
        }
    };
    let local = tokio::task::LocalSet::new();
    let result = local.block_on(&runtime, drive(options));
    drop(guard);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rodeo: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn drive(options: Options) -> std::io::Result<()> {
    let pending = rodeo::backend::Pending::default();
    let backend = rodeo::backend::HostBackend::new(pending.clone());
    let stdout = std::fs::File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
    let host = rodeo::backend::Synced::new(pending, stdout);
    let mut runner = Runner::new(options, backend, Box::new(host))?
        .with_input_source(Box::new(rodeo::input_source::SystemInputSource::default()));
    rodeo::host_input::start(runner.sender());
    let signals = runner.sender();
    tokio::task::spawn_local(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hup), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
            signal(SignalKind::interrupt()),
        ) else {
            return;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = hup.recv() => {}
            _ = int.recv() => {}
        }
        let _ = signals.send(Msg::Quit);
    });
    runner.run().await;
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    Ok(())
}
