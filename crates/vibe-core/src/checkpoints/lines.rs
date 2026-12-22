use std::sync::Arc;

use crate::pycompat;
use crate::workspace::text_file::decode;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileState {
    data: Option<Arc<[u8]>>,
}

impl FileState {
    #[must_use]
    pub const fn absent() -> Self {
        Self { data: None }
    }

    #[must_use]
    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            data: Some(Arc::from(bytes.into().into_boxed_slice())),
        }
    }

    #[must_use]
    pub fn from_text(text: &str) -> Self {
        Self::from_bytes(text.as_bytes())
    }

    #[must_use]
    pub fn data(&self) -> Option<&[u8]> {
        self.data.as_deref()
    }

    #[must_use]
    pub const fn exists(&self) -> bool {
        self.data.is_some()
    }

    #[must_use]
    pub fn is_binary(&self) -> bool {
        self.data
            .as_ref()
            .is_some_and(|bytes| bytes.contains(&b'\0'))
    }
}

#[must_use]
pub fn decode_lines(state: &FileState) -> Option<Vec<String>> {
    let Some(bytes) = state.data() else {
        return Some(Vec::new());
    };
    if state.is_binary() {
        return None;
    }
    Some(
        pycompat::splitlines(&decode(bytes).text, true)
            .into_iter()
            .map(str::to_owned)
            .collect(),
    )
}
