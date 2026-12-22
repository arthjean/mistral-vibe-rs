#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use vibe_cli::tui::startup::PreparedInvocation;

#[tokio::main]
async fn main() -> ExitCode {
    vibe_cli::mark_process_start();
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if vibe_cli::mcp_command::intercepts(&arguments) {
        if let Err(code) = require_vibe_home(None) {
            return code;
        }
        let mut stdout = std::io::stdout().lock();
        let mut stderr = std::io::stderr().lock();
        let environment = vibe_cli::mcp_command::McpEnvironment::from_process();
        return ExitCode::from(
            vibe_cli::mcp_command::run(&arguments[1..], &environment, &mut stdout, &mut stderr)
                .await,
        );
    }
    let arguments = match vibe_cli::argv::parse_arguments(std::env::args_os()) {
        Ok(arguments) => arguments,
        Err(failure) => {
            if failure.use_stderr {
                let _ = write!(std::io::stderr().lock(), "{}", failure.rendered);
            } else {
                let _ = write!(std::io::stdout().lock(), "{}", failure.rendered);
            }
            return ExitCode::from(failure.exit);
        }
    };
    if let Err(code) = require_vibe_home(arguments.session_root.as_deref()) {
        return code;
    }
    vibe_cli::publish_dotenv(&arguments);
    vibe_cli::install_file_logging(&arguments);
    let _tracing = vibe_cli::install_tracing(&arguments);
    let prompt = arguments.prompt.clone();
    let invocation = match PreparedInvocation::prepare(arguments, &mut std::io::stderr().lock()) {
        Ok(invocation) => invocation,
        Err(error) => {
            let _ = writeln!(std::io::stdout().lock(), "Error: {error}");
            return ExitCode::FAILURE;
        }
    };
    match invocation {
        PreparedInvocation::CheckUpgrade(arguments) => {
            let mut stdout = std::io::stdout().lock();
            match vibe_cli::tui::startup::run_check_upgrade(
                &arguments,
                env!("CARGO_PKG_VERSION"),
                &mut stdout,
            )
            .await
            {
                Ok(false) => ExitCode::SUCCESS,
                Ok(true) => ExitCode::FAILURE,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        PreparedInvocation::Interactive(invocation) => {
            let workspace = invocation.workspace.clone();
            let worktree = workspace.worktree.clone();
            let outcome = match vibe_cli::tui::run_interactive(invocation).await {
                Ok(exit) => {
                    let initialization_error = exit.initialization_error;
                    if let Some(summary) = &exit.summary {
                        let mut stdout = std::io::stdout().lock();
                        for line in vibe_cli::tui::exit::session_resume_lines(summary) {
                            let _ = writeln!(stdout, "{line}");
                        }
                    }
                    if vibe_cli::tui::startup::cleanup_is_offered(
                        worktree.as_ref(),
                        prompt.as_deref(),
                        exit.exit_code,
                    ) && let Some(worktree) = worktree
                        && let Err(error) =
                            vibe_cli::tui::startup::cleanup_worktree_terminal(worktree)
                    {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "Could not clean up worktree: {error}"
                        );
                    }
                    if let Some(error) = initialization_error {
                        eprintln!("Startup closed after initialization failure: {error}");
                    }
                    match exit.exit_code {
                        Some(code) => ExitCode::from(code),
                        None => ExitCode::SUCCESS,
                    }
                }
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::from(error.exit_code())
                }
            };
            workspace.release_holder();
            outcome
        }
        PreparedInvocation::Programmatic(invocation) => {
            let mut stdout = std::io::stdout().lock();
            let mut stderr = std::io::stderr().lock();
            let workspace = invocation.workspace;
            let outcome = match vibe_cli::run(invocation.arguments, &mut stdout, &mut stderr).await
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    let _ = writeln!(stderr, "{error}");
                    ExitCode::from(error.exit_code())
                }
            };
            workspace.release_holder();
            outcome
        }
    }
}

fn require_vibe_home(session_root: Option<&Path>) -> Result<(), ExitCode> {
    if session_root.is_some() {
        return Ok(());
    }
    let working_directory = std::env::current_dir().unwrap_or_default();
    vibe_core::platform::vibe_home(&working_directory)
        .map(drop)
        .map_err(|error| {
            let _ = writeln!(std::io::stderr().lock(), "Error: {error}");
            ExitCode::FAILURE
        })
}
