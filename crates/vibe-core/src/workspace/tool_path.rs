use crate::tools::ToolError;

pub fn normalized(argument: &str, raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if !cfg!(windows) {
        return Ok(trimmed.to_owned());
    }
    let folded = fold_msys_drive(trimmed);
    if is_unanchored_windows_path(&folded) {
        return Err(ToolError::SchemaViolation {
            path: format!("/{argument}"),
            message: format!(
                "`{raw}` carries a drive without a root, or a root without a drive, which \
                 Windows resolves against the current drive; use a drive plus a root \
                 (`C:\\work`), a Git Bash path (`/c/work`), or a relative path, which starts \
                 from the working directory"
            ),
        });
    }
    Ok(folded)
}

pub(crate) fn fold_msys_drive(path: &str) -> String {
    let mut characters = path.chars();
    let (Some('/'), Some(letter)) = (characters.next(), characters.next()) else {
        return path.to_owned();
    };
    let rest = characters.as_str();
    if !letter.is_ascii_alphabetic() || !(rest.is_empty() || rest.starts_with(['/', '\\'])) {
        return path.to_owned();
    }
    let suffix = if rest.is_empty() {
        "/".to_owned()
    } else {
        rest.replace('\\', "/")
    };
    format!("{}:{suffix}", letter.to_ascii_uppercase())
}

fn is_unanchored_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let separator = |byte: Option<&u8>| matches!(byte, Some(b'/' | b'\\'));
    if separator(bytes.first()) && separator(bytes.get(1)) {
        return false;
    }
    let has_drive =
        bytes.get(1) == Some(&b':') && bytes.first().is_some_and(u8::is_ascii_alphabetic);
    let has_root = if has_drive {
        separator(bytes.get(2))
    } else {
        separator(bytes.first())
    };
    has_drive != has_root
}

#[cfg(test)]
mod tool_path_tests;
