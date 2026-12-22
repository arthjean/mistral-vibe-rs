use serde_json::{Map, Value};

struct Model {
    keys: &'static [&'static str],
    lists: &'static [(&'static str, &'static Model)],
}

const fn flat(keys: &'static [&'static str]) -> Model {
    Model { keys, lists: &[] }
}

const TODO_ITEM: Model = flat(&["id", "content", "status", "priority"]);
const QUESTION_CHOICE: Model = flat(&["label", "description"]);
const QUESTION: Model = Model {
    keys: &["question", "header", "options", "multiSelect", "hideOther"],
    lists: &[("options", &QUESTION_CHOICE)],
};
const EDIT_CHANGE: Model = flat(&["oldString", "newString", "replaceAll"]);

fn input_model(kind: &str) -> Option<&'static Model> {
    const SHELL: Model = flat(&["command"]);
    const FILE_EDIT: Model = Model {
        keys: &[
            "filePath",
            "oldString",
            "newString",
            "replaceAll",
            "changes",
        ],
        lists: &[("changes", &EDIT_CHANGE)],
    };
    const FILE_SEARCH: Model = flat(&["pattern", "path", "maxMatches"]);
    const FILE_READ: Model = flat(&["filePath", "offset", "limit"]);
    const TODO: Model = Model {
        keys: &["action", "todos"],
        lists: &[("todos", &TODO_ITEM)],
    };
    const FILE_WRITE: Model = flat(&["filePath", "content"]);
    const USER_QUESTION: Model = Model {
        keys: &["questions", "footerNote"],
        lists: &[("questions", &QUESTION)],
    };
    const WEB_SEARCH: Model = flat(&["query"]);
    const WEB_FETCH: Model = flat(&["url", "timeout"]);
    const SKILL: Model = flat(&["name"]);
    const SUBAGENT: Model = flat(&["task", "agent"]);
    const WORKTREE: Model = flat(&["name", "branch", "path"]);
    Some(match kind {
        "shell" => &SHELL,
        "file_edit" => &FILE_EDIT,
        "file_search" => &FILE_SEARCH,
        "file_read" => &FILE_READ,
        "todo" => &TODO,
        "file_write" => &FILE_WRITE,
        "user_question" => &USER_QUESTION,
        "web_search" => &WEB_SEARCH,
        "web_fetch" => &WEB_FETCH,
        "skill" => &SKILL,
        "subagent" => &SUBAGENT,
        "worktree" => &WORKTREE,
        _ => return None,
    })
}

fn output_model(kind: &str) -> Option<&'static Model> {
    const SHELL: Model = flat(&["stdout", "stderr", "output", "truncated"]);
    const OCCURRENCE: Model = flat(&["startLine", "oldText", "newText"]);
    const FILE_EDIT: Model = Model {
        keys: &["file", "oldString", "newString", "occurrences"],
        lists: &[("occurrences", &OCCURRENCE)],
    };
    const MATCH: Model = flat(&["path", "line"]);
    const FILE_SEARCH: Model = Model {
        keys: &["matches", "matchCount", "wasTruncated", "parsedMatches"],
        lists: &[("parsedMatches", &MATCH)],
    };
    const FILE_READ: Model = flat(&[
        "filePath",
        "content",
        "numLines",
        "startLine",
        "requestedOffset",
        "requestedLimit",
        "totalLines",
        "wasTruncated",
    ]);
    const TODO: Model = Model {
        keys: &["todos"],
        lists: &[("todos", &TODO_ITEM)],
    };
    const FILE_WRITE: Model = flat(&["filePath", "content"]);
    const ANSWER: Model = flat(&["question", "answer", "isOther"]);
    const USER_QUESTION: Model = Model {
        keys: &["answers", "cancelled"],
        lists: &[("answers", &ANSWER)],
    };
    const SOURCE: Model = flat(&["title", "url"]);
    const WEB_SEARCH: Model = Model {
        keys: &["query", "answer", "sources"],
        lists: &[("sources", &SOURCE)],
    };
    const WEB_FETCH: Model = flat(&["url", "content", "contentType", "wasTruncated"]);
    const SKILL: Model = flat(&["name", "content", "skillDir"]);
    const SUBAGENT: Model = flat(&["response", "turnsUsed", "completed"]);
    Some(match kind {
        "shell" => &SHELL,
        "file_edit" => &FILE_EDIT,
        "file_search" => &FILE_SEARCH,
        "file_read" => &FILE_READ,
        "todo" => &TODO,
        "file_write" => &FILE_WRITE,
        "user_question" => &USER_QUESTION,
        "web_search" => &WEB_SEARCH,
        "web_fetch" => &WEB_FETCH,
        "skill" => &SKILL,
        "subagent" => &SUBAGENT,
        _ => return None,
    })
}

pub(super) fn arrange(entry: &mut Value) {
    let Some(entry_type) = entry.get("type").and_then(Value::as_str) else {
        return;
    };
    match entry_type {
        "effect" => {
            let kind = entry
                .get("detail")
                .and_then(|detail| detail.get("kind"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let Some(kind) = kind else {
                return;
            };
            if let (Some(input), Some(model)) = (
                entry
                    .get_mut("detail")
                    .and_then(|detail| detail.get_mut("input")),
                input_model(&kind),
            ) {
                apply(input, model);
            }
            if let (Some(output), Some(model)) = (
                entry
                    .get_mut("state")
                    .and_then(|state| state.get_mut("output")),
                output_model(&kind),
            ) {
                apply(output, model);
            }
        }
        "callback" => {
            let Some(effect) = entry
                .get_mut("detail")
                .and_then(|detail| detail.get_mut("effect"))
            else {
                return;
            };
            let kind = effect
                .get("kind")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let (Some(model), Some(input)) = (
                kind.as_deref().and_then(input_model),
                effect.get_mut("input"),
            ) {
                apply(input, model);
            }
        }
        _ => {}
    }
}

fn apply(value: &mut Value, model: &Model) {
    let Value::Object(fields) = value else {
        return;
    };
    let mut entries = std::mem::take(fields).into_iter().collect::<Vec<_>>();
    entries.sort_by_key(|(name, _)| {
        model
            .keys
            .iter()
            .position(|key| key == name)
            .unwrap_or(model.keys.len())
    });
    *fields = entries.into_iter().collect::<Map<_, _>>();
    for (field, item_model) in model.lists {
        if let Some(Value::Array(items)) = fields.get_mut(*field) {
            for item in items {
                apply(item, item_model);
            }
        }
    }
}

pub(super) fn move_after(value: &mut Value, key: &str, anchor: &str) {
    let Value::Object(fields) = value else {
        return;
    };
    let Some(moved) = fields.shift_remove(key) else {
        return;
    };
    let to = fields
        .keys()
        .position(|name| name == anchor)
        .map_or(fields.len(), |index| index + 1);
    fields.shift_insert(to, key.to_owned(), moved);
}
