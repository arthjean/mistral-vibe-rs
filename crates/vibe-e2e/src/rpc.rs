use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::process::{Child, Output};
use crate::{DEFAULT_DEADLINE, Failure, Outcome, scaled};

const FOLLOW_UP_PREFIX: &str = "e2e-client-";

#[derive(Debug, Clone)]
pub struct Answer {
    reply: Result<Value, Value>,
    then: Vec<(String, Value)>,
}

impl Answer {
    pub fn result(result: Value) -> Self {
        Self {
            reply: Ok(result),
            then: Vec::new(),
        }
    }

    pub fn error(code: i64, message: &str) -> Self {
        Self {
            reply: Err(json!({"code": code, "message": message})),
            then: Vec::new(),
        }
    }

    #[must_use]
    pub fn then(mut self, method: &str, params: Value) -> Self {
        self.then.push((method.to_owned(), params));
        self
    }
}

#[derive(Debug, Clone)]
pub struct Exchange {
    pub method: String,
    pub params: Value,
    pub answer: Value,
    pub follow_up_ids: Vec<String>,
    pub follow_ups: Vec<Value>,
}

type Responder = Box<dyn FnMut(&Value) -> Answer>;

pub struct Rpc {
    child: Child,
    next_id: u64,
    next_follow_up: u64,
    deadline: Duration,
    inbox: VecDeque<Value>,
    requests: VecDeque<Value>,
    notifications: Vec<Value>,
    responders: Vec<(String, Responder)>,
    exchanges: Vec<Exchange>,
}

impl Rpc {
    pub fn new(child: Child) -> Self {
        Self {
            child,
            next_id: 0,
            next_follow_up: 0,
            deadline: DEFAULT_DEADLINE,
            inbox: VecDeque::new(),
            requests: VecDeque::new(),
            notifications: Vec::new(),
            responders: Vec::new(),
            exchanges: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    pub fn respond(&mut self, method: &str, responder: impl FnMut(&Value) -> Answer + 'static) {
        self.responders
            .push((method.to_owned(), Box::new(responder)));
    }

    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn into_child(self) -> Child {
        self.child
    }

    pub fn hang_up(self) -> Outcome<Output> {
        let mut child = self.child;
        child.close_stdin();
        child.wait_within(Duration::from_secs(15))
    }

    pub fn notifications(&self) -> &[Value] {
        &self.notifications
    }

    pub fn exchanges(&self) -> &[Exchange] {
        &self.exchanges
    }

    pub fn write(&mut self, message: &Value) -> Outcome {
        self.child.write_line(&message.to_string())
    }

    pub fn send(&mut self, method: &str, params: Value) -> Outcome<u64> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        Ok(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Outcome {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    pub fn response(&mut self, id: u64) -> Outcome<Value> {
        self.response_within(id, self.deadline)
    }

    pub fn response_within(&mut self, id: u64, deadline: Duration) -> Outcome<Value> {
        let what = format!("the response to request {id}");
        self.take(deadline, &what, |message| {
            message.get("method").is_none() && message.get("id").and_then(Value::as_u64) == Some(id)
        })
    }

    pub fn request(&mut self, method: &str, params: Value) -> Outcome<Value> {
        let id = self.send(method, params)?;
        self.response(id)
    }

    pub fn call(&mut self, method: &str, params: Value) -> Outcome<Value> {
        let response = self.request(method, params)?;
        match response.get("result") {
            Some(result) if response.get("error").is_none() => Ok(result.clone()),
            _ => Err(Failure(format!("{method} answered {response}"))),
        }
    }

    pub fn await_notification(
        &mut self,
        predicate: impl Fn(&Value) -> bool,
        deadline: Duration,
    ) -> Outcome<Value> {
        self.take(deadline, "a matching notification", |message| {
            message.get("method").is_some() && message.get("id").is_none() && predicate(message)
        })
    }

    pub fn await_method(&mut self, method: &str, deadline: Duration) -> Outcome<Value> {
        self.await_notification(|message| message["method"] == method, deadline)
    }

    pub fn await_request(
        &mut self,
        predicate: impl Fn(&Value) -> bool,
        deadline: Duration,
    ) -> Outcome<Value> {
        let until = Instant::now() + scaled(deadline);
        loop {
            if let Some(index) = self.requests.iter().position(&predicate) {
                return self
                    .requests
                    .remove(index)
                    .ok_or_else(|| Failure::new("the request vanished"));
            }
            self.pump(until, "a matching request from the child")?;
        }
    }

    pub fn reply(&mut self, request: &Value, result: Value) -> Outcome {
        self.write(&json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
    }

    pub fn write_raw(&mut self, bytes: impl AsRef<[u8]>) -> Outcome {
        self.child.write(bytes)
    }

    pub fn raw_line(&mut self, deadline: Duration) -> Outcome<String> {
        self.child.next_line(deadline)
    }

    fn take(
        &mut self,
        deadline: Duration,
        what: &str,
        matches: impl Fn(&Value) -> bool,
    ) -> Outcome<Value> {
        let until = Instant::now() + scaled(deadline);
        loop {
            if let Some(index) = self.inbox.iter().position(&matches) {
                return self
                    .inbox
                    .remove(index)
                    .ok_or_else(|| Failure::new("the message vanished"));
            }
            self.pump(until, what)?;
        }
    }

    fn pump(&mut self, until: Instant, what: &str) -> Outcome {
        let line = self
            .child
            .next_line_until(until)
            .map_err(|Failure(message)| Failure(format!("waiting for {what}: {message}")))?;
        if line.trim().is_empty() {
            return Ok(());
        }
        let message: Value = serde_json::from_str(&line).map_err(|error| {
            Failure(format!(
                "the child wrote a line that is not JSON ({error}): {line}"
            ))
        })?;
        let is_request = message.get("method").is_some() && message.get("id").is_some();
        let is_notification = message.get("method").is_some() && message.get("id").is_none();
        if is_request {
            return self.dispatch(message);
        }
        if is_notification {
            self.notifications.push(message.clone());
        } else if let Some(id) = message
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| id.starts_with(FOLLOW_UP_PREFIX))
        {
            let id = id.to_owned();
            if let Some(exchange) = self
                .exchanges
                .iter_mut()
                .find(|exchange| exchange.follow_up_ids.contains(&id))
            {
                exchange.follow_ups.push(message);
            }
            return Ok(());
        }
        self.inbox.push_back(message);
        Ok(())
    }

    fn dispatch(&mut self, request: Value) -> Outcome {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let Some((_, responder)) = self.responders.iter_mut().find(|(pattern, _)| {
            pattern == &method
                || pattern
                    .strip_suffix('*')
                    .is_some_and(|prefix| method.starts_with(prefix))
        }) else {
            self.requests.push_back(request);
            return Ok(());
        };
        let answer = responder(&request["params"]);
        let response = match answer.reply {
            Ok(result) => json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": request["id"], "error": error}),
        };
        self.write(&response)?;
        let mut ids = Vec::new();
        for (follow_up, params) in answer.then {
            self.next_follow_up += 1;
            let id = format!("{FOLLOW_UP_PREFIX}{}", self.next_follow_up);
            self.write(
                &json!({"jsonrpc": "2.0", "id": id, "method": follow_up, "params": params}),
            )?;
            ids.push(id);
        }
        self.exchanges.push(Exchange {
            method,
            params: request["params"].clone(),
            answer: response,
            follow_up_ids: ids,
            follow_ups: Vec::new(),
        });
        Ok(())
    }
}

#[cfg(test)]
mod rpc_tests;
