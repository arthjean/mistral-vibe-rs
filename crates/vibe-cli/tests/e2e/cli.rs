use serde_json::Value;
use vibe_e2e::{Entry, Outcome, Output, World, ensure};

pub fn vibe(world: &World, arguments: &[&str]) -> Outcome<Output> {
    world.command("vibe")?.args(arguments.iter().copied()).run()
}

pub fn exits(output: &Output, code: i32) -> Outcome {
    ensure(output.code() == Some(code), || {
        format!(
            "expected exit code {code}, got {:?}\nstdout:\n{}\nstderr:\n{}",
            output.code(),
            output.stdout,
            output.stderr
        )
    })
}

pub fn chats(world: &World) -> Vec<Entry> {
    world.platform().chat_requests()
}

pub fn chat_count(world: &World, count: usize) -> Outcome<Vec<Entry>> {
    let requests = chats(world);
    ensure(requests.len() == count, || {
        format!(
            "expected {count} chat request(s), the platform received {}",
            requests.len()
        )
    })?;
    Ok(requests)
}

pub fn body_str<'a>(entry: &'a Entry, field: &str) -> Option<&'a str> {
    entry.body.get(field).and_then(Value::as_str)
}

pub fn content_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(other @ Value::Array(_)) => other.to_string(),
        _ => String::new(),
    }
}

pub fn system_text(entry: &Entry) -> String {
    entry
        .messages()
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        .map(content_text)
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn with_role<'a>(entry: &'a Entry, role: &str) -> Vec<&'a Value> {
    entry
        .messages()
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some(role))
        .collect()
}

pub fn last_user(entry: &Entry) -> String {
    with_role(entry, "user")
        .last()
        .map(|m| content_text(m))
        .unwrap_or_default()
}

pub fn stream_entries(stdout: &str) -> Outcome<Vec<Value>> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|error| format!("a streaming line is not JSON ({error}): {line}").into())
        })
        .collect()
}

pub fn interrupted_entries(stdout: &str) -> Outcome<Vec<Value>> {
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    let parsed: Vec<Value> = lines
        .iter()
        .map_while(|line| serde_json::from_str(line).ok())
        .collect();
    let rest = &lines[parsed.len()..];
    ensure(
        rest.iter()
            .all(|line| serde_json::from_str::<Value>(line).is_err()),
        || format!("JSON follows a line that is not JSON: {rest:?}"),
    )?;
    Ok(parsed)
}

pub fn session_id(stdout: &str) -> Outcome<String> {
    let history: Value = serde_json::from_str(stdout)
        .map_err(|error| format!("the json output does not parse ({error}): {stdout}"))?;
    history
        .pointer("/0/sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("the json output names no session: {stdout}").into())
}

pub fn extra_model(alias: &str, name: &str) -> String {
    format!(
        "[[models]]\nname = \"{name}\"\nprovider = \"e2e-provider\"\nalias = \"{alias}\"\n\
         input_price = 0.0\noutput_price = 0.0\n"
    )
}

pub fn edit_config(world: &World, edit: impl FnOnce(String) -> String) -> Outcome {
    let path = world.vibe_home().join("config.toml");
    let text = std::fs::read_to_string(&path)?;
    std::fs::write(&path, edit(text))?;
    Ok(())
}
