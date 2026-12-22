use std::io;
use std::path::Path;

use super::repr::repr_str;

#[must_use]
pub fn os_error(error: &io::Error, path: Option<&Path>) -> String {
    let described = error.to_string();
    let Some(code) = error.raw_os_error() else {
        return described;
    };
    let strerror = described
        .strip_suffix(&format!(" (os error {code})"))
        .unwrap_or(&described);
    match path {
        Some(path) => format!(
            "[Errno {code}] {strerror}: {}",
            repr_str(&path.to_string_lossy())
        ),
        None => format!("[Errno {code}] {strerror}"),
    }
}
