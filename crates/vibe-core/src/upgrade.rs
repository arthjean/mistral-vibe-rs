use std::future::Future;
use std::time::Duration;

use crate::child::{ChildGroup, Rung};

const UPGRADE_TERMINATE_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

#[cfg(windows)]
const UPGRADE_SHELL: (&str, &str) = ("cmd", "/C");
#[cfg(not(windows))]
const UPGRADE_SHELL: (&str, &str) = ("sh", "-c");

pub async fn run_upgrade_commands<C>(commands: &[String], cancelled: C) -> UpgradeOutcome
where
    C: Future<Output = ()>,
{
    let mut any_succeeded = false;
    let mut cancelled = std::pin::pin!(cancelled);
    for command in commands {
        let mut builder = tokio::process::Command::new(UPGRADE_SHELL.0);
        builder.arg(UPGRADE_SHELL.1).arg(command);
        let Ok((mut child, _pipes)) = ChildGroup::spawn(&mut builder) else {
            continue;
        };
        let exit = tokio::select! {
            exit = child.wait() => exit,
            () = &mut cancelled => {
                let _ = child.shut_down(UPGRADE_TERMINATE_GRACE, Rung::Terminate).await;
                return UpgradeOutcome::Cancelled;
            }
        };
        any_succeeded |= exit.is_ok_and(|exit| exit.success);
    }
    if any_succeeded {
        UpgradeOutcome::Succeeded
    } else {
        UpgradeOutcome::Failed
    }
}

#[cfg(test)]
mod upgrade_tests;
