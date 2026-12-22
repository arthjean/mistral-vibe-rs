use std::time::Duration;

use serde_json::{Value, json};
use vibe_e2e::{Command, Outcome, Rpc, World, ensure};

pub const PROMPT: Duration = Duration::from_secs(30);

pub fn spawn(world: &World, flags: &[&str]) -> Outcome<Rpc> {
    spawn_command(world.command("vibe-acp")?.args(flags.iter().copied()))
}

pub fn spawn_command(command: Command) -> Outcome<Rpc> {
    Ok(Rpc::new(command.stdin_piped().spawn()?))
}

pub fn initialize(rpc: &mut Rpc, capabilities: Value) -> Outcome<Value> {
    rpc.call(
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": capabilities,
               "clientInfo": {"name": "vibe-e2e", "version": "0"}}),
    )
}

pub fn editor(world: &World, flags: &[&str]) -> Outcome<Rpc> {
    let mut rpc = spawn(world, flags)?;
    initialize(&mut rpc, json!({}))?;
    Ok(rpc)
}

pub fn new_session(rpc: &mut Rpc, world: &World) -> Outcome<String> {
    let result = rpc.call(
        "session/new",
        json!({"cwd": world.work(), "mcpServers": []}),
    )?;
    result["sessionId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("session/new answered {result}").into())
}

pub fn prompt(rpc: &mut Rpc, session: &str, text: &str) -> Outcome<Value> {
    let id = rpc.send(
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
    )?;
    rpc.response_within(id, PROMPT)
}

pub fn prompt_ends(rpc: &mut Rpc, session: &str, text: &str, stop_reason: &str) -> Outcome {
    let response = prompt(rpc, session, text)?;
    ensure(response["result"]["stopReason"] == stop_reason, || {
        format!("session/prompt answered {response}, expected stopReason {stop_reason}")
    })
}

pub fn update_kinds(rpc: &Rpc) -> Vec<String> {
    let mut kinds: Vec<String> = Vec::new();
    for message in rpc.notifications() {
        if message["method"] != "session/update" {
            continue;
        }
        let kind = message["params"]["update"]["sessionUpdate"]
            .as_str()
            .unwrap_or("?")
            .to_owned();
        if kinds.last() != Some(&kind) {
            kinds.push(kind);
        }
    }
    kinds
}
