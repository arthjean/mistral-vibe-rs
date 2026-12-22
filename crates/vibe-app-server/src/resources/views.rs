use super::*;

pub(super) fn read_only<const N: usize>(entries: [(&str, Value); N]) -> ResourceDispatch {
    ResourceDispatch {
        result: entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
        signals: ResourceSignals::default(),
    }
}

pub(super) fn runtime_mutation<const N: usize>(
    entries: [(&str, Value); N],
    diagnostics: Vec<String>,
) -> ResourceDispatch {
    ResourceDispatch {
        result: entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
        signals: ResourceSignals {
            runtime_updated: true,
            warnings: diagnostics,
            auth_required: Vec::new(),
            integrations: None,
        },
    }
}
