pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");

const INSTALLER_BRANCH: &str = "main";

#[must_use]
fn installer_script_url(script: &str) -> Option<String> {
    let slug = REPOSITORY_URL
        .strip_prefix("https://github.com/")?
        .trim_end_matches('/')
        .trim_end_matches(".git");
    let segments: Vec<&str> = slug.split('/').collect();
    (segments.len() == 2 && segments.iter().all(|segment| !segment.is_empty())).then(|| {
        format!("https://raw.githubusercontent.com/{slug}/{INSTALLER_BRANCH}/scripts/{script}")
    })
}

#[must_use]
pub fn upgrade_commands() -> Vec<String> {
    let command = if cfg!(windows) {
        installer_script_url("install.ps1").map(|url| {
            format!("powershell -NoProfile -ExecutionPolicy Bypass -Command \"irm {url} | iex\"")
        })
    } else {
        installer_script_url("install.sh").map(|url| format!("curl -fsSL {url} | sh"))
    };
    command.into_iter().collect()
}

#[cfg(test)]
mod action_parity_tests;
#[cfg(test)]
mod completion_parity_tests;
#[cfg(test)]
mod release_parity_tests;
