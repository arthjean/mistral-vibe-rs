use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};
use vibe_core::clock::now_millis;
use vibe_core::session_id::random_hex;

use super::calls::compact;
use super::conversation::{ConversationMessage, client_message_position, tagged};
use super::{CallbackEvent, Publication, TurnRequest};
use crate::gate::CallbackBook;
use crate::state::{Advance, HarnessState, Observation, Projector, TransitionTurn};
use crate::tools::vibe::VibeTools;

#[derive(Debug)]
pub struct SessionCore {
    pub projector: Projector,
    pub conversation: Vec<ConversationMessage>,
    pub vibe: VibeTools,
    pub inputs: u64,
    pub pins: BTreeMap<String, String>,
    pub callbacks: CallbackBook,
    pub processes: Arc<crate::processes::ProcessManager>,
    pub subagents: Arc<crate::subagents::SubagentManager>,
    pub loops: Arc<crate::loops::ScheduledLoops>,
    pub pending_steer: Vec<(Vec<Value>, Option<String>)>,
    pub without_plugins: bool,
}

impl SessionCore {
    #[must_use]
    pub fn new(state: HarnessState, scratchpad: std::path::PathBuf) -> Self {
        Self {
            projector: Projector::new(state, 0),
            conversation: Vec::new(),
            vibe: VibeTools::new(scratchpad),
            inputs: 0,
            pins: BTreeMap::new(),
            callbacks: CallbackBook::default(),
            processes: crate::processes::ProcessManager::new(),
            subagents: crate::subagents::SubagentManager::new(),
            loops: Arc::new(crate::loops::ScheduledLoops::new()),
            pending_steer: Vec::new(),
            without_plugins: false,
        }
    }

    pub fn steer(&mut self, turn_id: &str, request: &TurnRequest) -> Advance {
        let input = self.next_input();
        let advance = self.projector.apply(
            input,
            &[Observation::TurnSteeringReceived {
                turn_id: turn_id.to_owned(),
                content: request.content.clone(),
                client_message_id: request.client_message_id.clone(),
                user_display_content: request.user_display_content.clone(),
            }],
            Some(&TransitionTurn::Running(turn_id.to_owned())),
            now_millis(),
        );
        self.pending_steer
            .push((request.content.clone(), request.client_message_id.clone()));
        advance
    }

    pub(super) fn deliver_steering(&mut self, turn_id: &str) -> Option<Advance> {
        if self.pending_steer.is_empty() {
            return None;
        }
        let steering = std::mem::take(&mut self.pending_steer);
        let observations: Vec<Observation> = steering
            .iter()
            .map(|(_, client_message_id)| Observation::TurnSteered {
                turn_id: turn_id.to_owned(),
                client_message_id: client_message_id.clone(),
            })
            .collect();
        let input = self.inputs;
        let advance = self.projector.apply(
            input,
            &observations,
            Some(&TransitionTurn::Running(turn_id.to_owned())),
            now_millis(),
        );
        for (content, client_message_id) in steering {
            self.conversation.push(ConversationMessage::User {
                content: tagged(&content, client_message_id.as_deref()),
                injected: false,
            });
        }
        Some(advance)
    }

    pub(super) fn keep_pending_steering(&mut self) {
        for (content, client_message_id) in std::mem::take(&mut self.pending_steer) {
            self.conversation.push(ConversationMessage::User {
                content: tagged(&content, client_message_id.as_deref()),
                injected: false,
            });
        }
    }

    pub(super) fn deliver_notifications(&mut self) {
        let mut notifications: Vec<String> = self
            .processes
            .take_notifications()
            .iter()
            .map(|notification| format!("Runtime notification:\n{}", compact(notification)))
            .collect();
        notifications.extend(self.subagents.take_notifications());
        if notifications.is_empty() {
            return;
        }
        let text = notifications.join("\n\n");
        self.conversation.push(ConversationMessage::User {
            content: vec![json!({"type": "text", "text": text})],
            injected: true,
        });
    }

    pub fn refresh_processes(&mut self) {
        self.projector.state.background_processes = self.processes.public();
    }

    #[must_use]
    pub fn publication(&self, advance: Advance, event: Option<CallbackEvent>) -> Publication {
        Publication {
            state: self.projector.state.clone(),
            advance,
            callbacks: self.callbacks.open.clone(),
            event,
        }
    }

    pub(super) fn latest_input_entry_id(&self) -> Option<String> {
        self.projector
            .state
            .latest_turn
            .as_ref()
            .and_then(|turn| turn.input_entry_id.clone())
    }

    pub(super) fn input_entry_of(&self, turn_id: &str) -> Option<String> {
        self.projector
            .state
            .latest_turn
            .as_ref()
            .filter(|turn| turn.id == turn_id)
            .and_then(|turn| turn.input_entry_id.clone())
    }

    pub(super) fn next_input(&mut self) -> u64 {
        self.inputs += 1;
        self.inputs
    }

    pub fn begin_turn(&mut self, request: &TurnRequest) -> (String, HarnessState) {
        self.begin_turn_as(request, fresh_turn_id())
    }

    pub fn begin_queued_turn(
        &mut self,
        request: &TurnRequest,
        queue_item_id: &str,
        context: &[Vec<Value>],
    ) -> (String, HarnessState) {
        for content in context {
            self.conversation.push(ConversationMessage::User {
                content: content.clone(),
                injected: true,
            });
        }
        self.start_turn(request, fresh_turn_id(), false, Some(queue_item_id))
    }

    pub fn begin_turn_as(
        &mut self,
        request: &TurnRequest,
        turn_id: String,
    ) -> (String, HarnessState) {
        self.start_turn(request, turn_id, request.injected, None)
    }

    fn start_turn(
        &mut self,
        request: &TurnRequest,
        turn_id: String,
        injected: bool,
        queue_item_id: Option<&str>,
    ) -> (String, HarnessState) {
        let input = self.next_input();
        self.projector.apply(
            input,
            &[Observation::TurnStarted {
                turn_id: turn_id.clone(),
                content: request.content.clone(),
                injected,
                queue_item_id: queue_item_id.map(ToOwned::to_owned),
                client_message_id: request.client_message_id.clone(),
                user_display_content: request.user_display_content.clone(),
            }],
            Some(&TransitionTurn::Running(turn_id.clone())),
            now_millis(),
        );
        self.conversation.push(ConversationMessage::User {
            content: tagged(&request.content, request.client_message_id.as_deref()),
            injected: false,
        });
        (turn_id, self.projector.state.clone())
    }

    pub fn rewind(&mut self, entry_id: &str, now: u64) -> Result<Advance, String> {
        let position = client_message_position(&self.conversation, entry_id)
            .ok_or_else(|| format!("Cannot find user entry: {entry_id}"))?;
        self.conversation.truncate(position);
        let session_id = self.projector.state.session.id.clone();
        let entries = &mut self.projector.state.entries;
        if let Some(index) = entries.iter().position(|entry| entry["id"] == entry_id) {
            entries.truncate(index);
        }
        entries.push(json!({
            "type": "checkpoint",
            "id": format!("checkpoint-rewind-{entry_id}"),
            "sessionId": session_id,
            "turnId": null,
            "createdAt": now,
            "updatedAt": now,
            "generationStatus": "completed",
            "relatedEntryId": null,
            "inputEntryId": null,
            "kind": "rewind",
            "message": "Conversation rewound",
            "details": {"entryId": entry_id, "inplace": true, "restoreFiles": false},
        }));
        self.projector.state.latest_turn = None;
        self.vibe.todos.clear();
        self.next_input();
        Ok(self.projector.touch(now))
    }
}

fn fresh_turn_id() -> String {
    format!("turn-{}", random_hex::<16>())
}
