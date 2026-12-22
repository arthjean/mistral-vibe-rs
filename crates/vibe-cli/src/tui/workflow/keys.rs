use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::super::chat_input::ChatInputState;
use super::super::controls::ControlState;
use super::super::interaction::RemoteProjectField;
use super::super::interaction::{
    AuthAction, AuthActionKind, OverlayAction, OverlayKind, RemoteProjectAction, TeleportPushAction,
};
use super::super::pickers::remote_project_create_overlay;
use super::super::session_picker::{SessionPickerEffect, reduce_key as reduce_session_picker_key};
use super::super::setup::ResolvedTheme;
use super::super::state::TuiState;
use super::super::{InteractiveRuntime, move_overlay_selection, preview_theme};
use super::config::persisted_theme;
use super::log_level::handle_log_level_key;
use super::mcp::{
    McpEffect, auth_panel_context, reduce_auth_action, refresh_mcp_view, set_selected_mcp,
};
use super::overlay::select_overlay_item;
use super::{
    OverlayEffect, OverlayKeyResult, delete_selected_session, handle_rewind_key,
    reset_selected_config, resume_selected_session,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverlayPolicy {
    escape: Escape,
    activates: bool,
    previews: bool,
    chords: Chords,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Escape {
    Close,
    RefusePush,
    CancelRemoteProject,
    RestoreTheme,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chords {
    None,
    Mcp { detail: bool },
    McpAuth,
    ConfigReset,
}

const fn policy(kind: OverlayKind) -> OverlayPolicy {
    const LIST: OverlayPolicy = OverlayPolicy {
        escape: Escape::Close,
        activates: true,
        previews: false,
        chords: Chords::None,
    };
    match kind {
        OverlayKind::Debug
        | OverlayKind::Status
        | OverlayKind::DataRetention
        | OverlayKind::Skills
        | OverlayKind::Todos
        | OverlayKind::LogLevel
        | OverlayKind::Plugins => OverlayPolicy {
            activates: false,
            ..LIST
        },
        OverlayKind::Theme => OverlayPolicy {
            escape: Escape::RestoreTheme,
            previews: true,
            ..LIST
        },
        OverlayKind::TeleportApproval => OverlayPolicy {
            escape: Escape::RefusePush,
            ..LIST
        },
        OverlayKind::RemoteProjects => OverlayPolicy {
            escape: Escape::CancelRemoteProject,
            ..LIST
        },
        OverlayKind::Mcp => OverlayPolicy {
            chords: Chords::Mcp { detail: false },
            ..LIST
        },
        OverlayKind::McpDetail => OverlayPolicy {
            chords: Chords::Mcp { detail: true },
            ..LIST
        },
        OverlayKind::McpAuth => OverlayPolicy {
            chords: Chords::McpAuth,
            ..LIST
        },
        OverlayKind::Config => OverlayPolicy {
            chords: Chords::ConfigReset,
            ..LIST
        },
        OverlayKind::ConfigChoice
        | OverlayKind::ConfigTarget
        | OverlayKind::Model
        | OverlayKind::Thinking
        | OverlayKind::Sessions
        | OverlayKind::Voice
        | OverlayKind::VoiceModel
        | OverlayKind::Proxy
        | OverlayKind::RemoteProjectCreate => LIST,
    }
}

pub(in crate::tui) async fn handle_overlay_key(
    key: KeyEvent,
    runtime: &mut Option<InteractiveRuntime>,
    state: &mut TuiState,
    controls: &mut ControlState,
    composer: &mut ChatInputState,
    theme: &mut ResolvedTheme,
) -> OverlayKeyResult {
    if state.rewind.is_some() {
        handle_rewind_key(key, runtime, state, controls, composer);
        return OverlayKeyResult::Handled;
    }
    let Some(kind) = state.overlay.as_ref().map(|overlay| overlay.kind) else {
        return OverlayKeyResult::Unhandled;
    };
    match kind {
        OverlayKind::RemoteProjectCreate => handle_remote_project_create_key(key, runtime, state),
        OverlayKind::Sessions => {
            handle_session_picker_key(key, runtime, state, controls);
            OverlayKeyResult::Handled
        }
        OverlayKind::LogLevel => {
            handle_log_level_key(key, runtime, state);
            OverlayKeyResult::Handled
        }
        OverlayKind::Plugins => {
            super::super::plugins::handle_plugins_key(key, runtime, state);
            OverlayKeyResult::Handled
        }
        kind => reduce_list_key(policy(kind), key, runtime, state, controls, composer, theme).await,
    }
}

fn handle_session_picker_key(
    key: KeyEvent,
    runtime: &mut Option<InteractiveRuntime>,
    state: &mut TuiState,
    controls: &mut ControlState,
) {
    let current_session_id = runtime
        .as_ref()
        .map_or("", |runtime| runtime.session_id.as_str());
    let Some(overlay) = state.overlay.as_mut() else {
        return;
    };
    match reduce_session_picker_key(overlay, &mut state.session_delete, current_session_id, key) {
        SessionPickerEffect::None => {}
        SessionPickerEffect::Close => state.overlay = None,
        SessionPickerEffect::Resume(session_id) => {
            if let Some(runtime) = runtime.as_mut() {
                resume_selected_session(runtime, state, controls, &session_id);
            }
        }
        SessionPickerEffect::Delete(session_id) => {
            delete_selected_session(runtime, state, &session_id);
        }
    }
}

pub(in crate::tui) fn handle_remote_project_create_key(
    key: KeyEvent,
    runtime: &mut Option<InteractiveRuntime>,
    state: &mut TuiState,
) -> OverlayKeyResult {
    let Some(runtime) = runtime.as_mut() else {
        state.overlay = None;
        return OverlayKeyResult::Handled;
    };
    let Some(mut draft) = runtime.remote_project_draft.clone() else {
        state.push_diagnostic("Remote project draft is unavailable");
        state.overlay.clone_from(&runtime.remote_project_overlay);
        return OverlayKeyResult::Handled;
    };
    let selected = state
        .overlay
        .as_ref()
        .and_then(|overlay| overlay.selected_item())
        .and_then(|item| RemoteProjectField::from_id(&item.id));
    match key.code {
        KeyCode::Esc => {
            runtime.remote_project_draft = None;
            state.overlay.clone_from(&runtime.remote_project_overlay);
            return OverlayKeyResult::Handled;
        }
        KeyCode::Up | KeyCode::BackTab => {
            move_overlay_selection(state, -1);
            return OverlayKeyResult::Handled;
        }
        KeyCode::Down | KeyCode::Tab | KeyCode::Enter
            if selected != Some(RemoteProjectField::Submit) =>
        {
            move_overlay_selection(state, 1);
            return OverlayKeyResult::Handled;
        }
        KeyCode::Enter => {
            return OverlayKeyResult::Effect(OverlayEffect::RemoteProject(
                RemoteProjectAction::Create {
                    name: draft.name.trim().to_owned(),
                    default_branch: draft.default_branch.trim().to_owned(),
                },
            ));
        }
        KeyCode::Backspace | KeyCode::Char(_) if key.modifiers.is_empty() => {
            let Some(edited) = selected.and_then(|field| field.edited(&mut draft)) else {
                return OverlayKeyResult::Handled;
            };
            match key.code {
                KeyCode::Backspace => {
                    edited.pop();
                }
                KeyCode::Char(character) => edited.push(character),
                _ => return OverlayKeyResult::Handled,
            }
        }
        _ => return OverlayKeyResult::Handled,
    }
    let mut overlay = remote_project_create_overlay(&draft);
    if let Some(field) = selected {
        overlay.select_by_id(field.id());
    }
    runtime.remote_project_draft = Some(draft);
    state.overlay = Some(overlay);
    OverlayKeyResult::Handled
}

async fn reduce_list_key(
    policy: OverlayPolicy,
    key: KeyEvent,
    runtime: &mut Option<InteractiveRuntime>,
    state: &mut TuiState,
    controls: &mut ControlState,
    composer: &mut ChatInputState,
    theme: &mut ResolvedTheme,
) -> OverlayKeyResult {
    if let Some(result) = reduce_chord(policy.chords, key, runtime, state) {
        return result;
    }
    match key.code {
        KeyCode::Esc => return dismiss(policy.escape, runtime, state, theme),
        KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
            move_overlay_selection(state, -1);
        }
        KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
            move_overlay_selection(state, 1);
        }
        KeyCode::Backspace if key.modifiers.is_empty() => {
            if let Some(overlay) = state.overlay.as_mut() {
                overlay.pop_query();
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') if policy.activates && key.modifiers.is_empty() => {
            if let Some(effect) =
                select_overlay_item(runtime, state, controls, composer, theme).await
            {
                return OverlayKeyResult::Effect(effect);
            }
            return OverlayKeyResult::Handled;
        }
        KeyCode::Char(character) if key.modifiers.is_empty() => {
            if let Some(overlay) = state.overlay.as_mut() {
                overlay.push_query(character);
            }
        }
        _ => return OverlayKeyResult::Handled,
    }
    if policy.previews {
        preview_selected(state, theme);
    }
    OverlayKeyResult::Handled
}

fn preview_selected(state: &TuiState, theme: &mut ResolvedTheme) {
    if let Some(selected) = state
        .overlay
        .as_ref()
        .and_then(super::super::interaction::Overlay::selected_item)
    {
        preview_theme(&selected.id, theme);
    }
}

fn dismiss(
    escape: Escape,
    runtime: &mut Option<InteractiveRuntime>,
    state: &mut TuiState,
    theme: &mut ResolvedTheme,
) -> OverlayKeyResult {
    match escape {
        Escape::RefusePush => {
            let refusal = state.overlay.as_ref().and_then(|overlay| {
                overlay.items.iter().find_map(|item| match &item.action {
                    OverlayAction::TeleportPush(action) => Some(TeleportPushAction {
                        operation_id: action.operation_id.clone(),
                        approved: false,
                    }),
                    _ => None,
                })
            });
            return refusal.map_or(OverlayKeyResult::Handled, |action| {
                OverlayKeyResult::Effect(OverlayEffect::TeleportPush(action))
            });
        }
        Escape::CancelRemoteProject => {
            return OverlayKeyResult::Effect(OverlayEffect::RemoteProject(
                RemoteProjectAction::Cancel,
            ));
        }
        Escape::RestoreTheme => {
            if let Some(runtime) = runtime.as_mut() {
                preview_theme(&persisted_theme(runtime), theme);
            }
        }
        Escape::Close => {
            if state
                .overlay
                .as_ref()
                .is_some_and(|overlay| overlay.kind == OverlayKind::Skills)
            {
                super::super::push_local_document(state, "Skills browser closed.".to_owned());
            }
        }
    }
    state.overlay = None;
    OverlayKeyResult::Handled
}

fn reduce_chord(
    chords: Chords,
    key: KeyEvent,
    runtime: &mut Option<InteractiveRuntime>,
    state: &mut TuiState,
) -> Option<OverlayKeyResult> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let bare = key.modifiers.is_empty();
    match (chords, key.code) {
        (Chords::Mcp { detail: true }, KeyCode::Backspace) if bare => Some(
            OverlayKeyResult::Effect(OverlayEffect::Mcp(McpEffect::Show { filter: None })),
        ),
        (Chords::Mcp { .. }, KeyCode::Char('r')) if bare => {
            Some(mcp_effect(refresh_mcp_view(state)))
        }
        (Chords::Mcp { .. }, KeyCode::Char('d')) if bare => {
            Some(mcp_effect(set_selected_mcp(state, false)))
        }
        (Chords::Mcp { .. }, KeyCode::Char('e')) if bare => {
            Some(mcp_effect(set_selected_mcp(state, true)))
        }
        (Chords::McpAuth, KeyCode::Char('r' | 'R')) if !control => {
            Some(mcp_effect(auth_panel_context(state).and_then(|panel| {
                reduce_auth_action(&AuthAction {
                    action: AuthActionKind::Refresh,
                    ..panel
                })
            })))
        }
        (Chords::McpAuth, KeyCode::Esc | KeyCode::Backspace) if bare => Some(mcp_effect(
            auth_panel_context(state).map_or(Some(McpEffect::Show { filter: None }), |panel| {
                reduce_auth_action(&AuthAction {
                    action: AuthActionKind::Close,
                    ..panel
                })
            }),
        )),
        (Chords::ConfigReset, KeyCode::Char('r')) if control => {
            reset_selected_config(runtime, state);
            Some(OverlayKeyResult::Handled)
        }
        _ => None,
    }
}

fn mcp_effect(effect: Option<McpEffect>) -> OverlayKeyResult {
    effect.map_or(OverlayKeyResult::Handled, |effect| {
        OverlayKeyResult::Effect(OverlayEffect::Mcp(effect))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::interaction::{Overlay, OverlayItem};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn open(kind: OverlayKind, items: Vec<OverlayItem>) -> TuiState {
        let mut state = TuiState::new("session");
        state.overlay = Some(Overlay::new(kind, "title", items));
        state
    }

    async fn press(kind: OverlayKind, items: Vec<OverlayItem>, code: KeyCode) -> OverlayKeyResult {
        let mut state = open(kind, items);
        let mut theme = ResolvedTheme {
            theme: crate::tui::setup::Theme::Dark,
            colors_enabled: false,
        };
        handle_overlay_key(
            key(code),
            &mut None,
            &mut state,
            &mut ControlState::new("session"),
            &mut ChatInputState::default(),
            &mut theme,
        )
        .await
    }

    #[tokio::test]
    async fn closing_the_skills_browser_says_so() {
        let mut state = open(OverlayKind::Skills, Vec::new());
        let mut theme = ResolvedTheme {
            theme: crate::tui::setup::Theme::Dark,
            colors_enabled: false,
        };
        handle_overlay_key(
            key(KeyCode::Esc),
            &mut None,
            &mut state,
            &mut ControlState::new("session"),
            &mut ChatInputState::default(),
            &mut theme,
        )
        .await;
        assert!(state.overlay.is_none());
        assert_eq!(
            state.entries.last().map(|entry| entry.text.as_str()),
            Some("Skills browser closed.")
        );
    }

    #[tokio::test]
    async fn dismissing_the_project_picker_cancels_the_selection() {
        assert_eq!(
            press(
                OverlayKind::RemoteProjects,
                vec![OverlayItem::new("p1", "project", "", false)],
                KeyCode::Esc,
            )
            .await,
            OverlayKeyResult::Effect(OverlayEffect::RemoteProject(RemoteProjectAction::Cancel))
        );
    }

    #[tokio::test]
    async fn dismissing_the_push_approval_refuses_the_push() {
        let item = OverlayItem::new("push", "Push", "", false).with_action(
            OverlayAction::TeleportPush(TeleportPushAction {
                operation_id: "op-1".to_owned(),
                approved: true,
            }),
        );
        assert_eq!(
            press(OverlayKind::TeleportApproval, vec![item], KeyCode::Esc).await,
            OverlayKeyResult::Effect(OverlayEffect::TeleportPush(TeleportPushAction {
                operation_id: "op-1".to_owned(),
                approved: false,
            }))
        );
    }

    #[tokio::test]
    async fn a_read_only_panel_activates_nothing() {
        for kind in [
            OverlayKind::Debug,
            OverlayKind::Status,
            OverlayKind::DataRetention,
        ] {
            assert!(!policy(kind).activates, "{kind:?} is read-only");
            assert_eq!(
                press(
                    kind,
                    vec![OverlayItem::new("a", "a", "", false)],
                    KeyCode::Enter
                )
                .await,
                OverlayKeyResult::Handled
            );
        }
    }

    #[tokio::test]
    async fn backspace_leaves_the_server_detail_and_filters_elsewhere() {
        let item = || vec![OverlayItem::new("a", "a", "", false)];
        assert_eq!(
            press(OverlayKind::McpDetail, item(), KeyCode::Backspace).await,
            OverlayKeyResult::Effect(OverlayEffect::Mcp(McpEffect::Show { filter: None }))
        );
        assert_eq!(
            press(OverlayKind::Mcp, item(), KeyCode::Backspace).await,
            OverlayKeyResult::Handled
        );
    }

    #[test]
    fn the_theme_catalog_is_the_only_previewing_overlay() {
        for kind in [
            OverlayKind::Config,
            OverlayKind::Model,
            OverlayKind::Mcp,
            OverlayKind::Sessions,
            OverlayKind::Proxy,
        ] {
            assert!(!policy(kind).previews, "{kind:?} previews nothing");
        }
        assert!(policy(OverlayKind::Theme).previews);
    }

    #[tokio::test]
    async fn an_open_overlay_swallows_the_keys_it_does_not_claim() {
        assert_eq!(
            press(
                OverlayKind::Debug,
                vec![OverlayItem::new("a", "a", "", false)],
                KeyCode::F(5),
            )
            .await,
            OverlayKeyResult::Handled
        );
    }

    #[tokio::test]
    async fn a_closed_overlay_claims_nothing() {
        let mut state = TuiState::new("session");
        let mut theme = ResolvedTheme {
            theme: crate::tui::setup::Theme::Dark,
            colors_enabled: false,
        };
        assert_eq!(
            handle_overlay_key(
                key(KeyCode::Enter),
                &mut None,
                &mut state,
                &mut ControlState::new("session"),
                &mut ChatInputState::default(),
                &mut theme,
            )
            .await,
            OverlayKeyResult::Unhandled
        );
    }
}
