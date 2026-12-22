use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use tokio::sync::{mpsc, oneshot};
use toml::Table;
use vibe_core::auth::{
    HttpSignInGateway, SignInErrorCode, SignInEvent, SignInService, SystemSignInRuntime,
};

use super::model::{
    KeyPress, ModelEffect, ModelEvent, OnboardingModel, OnboardingOutcome, OnboardingPorts,
    SIGN_IN_URL_HELP_DELAY_SECONDS, SUCCESS_EXIT_DELAY_SECONDS,
};
use super::render;
use crate::CliError;
use crate::tui::clipboard::{SystemClipboard, SystemClipboardPort};
use crate::tui::terminal::FullScreen;

pub struct OnboardingRun {
    pub outcome: OnboardingOutcome,
    pub selected_theme: &'static str,
}

struct SignInWorker {
    cancel: oneshot::Sender<()>,
}

impl SignInWorker {
    fn cancel(self) {
        let _ = self.cancel.send(());
    }
}

fn terminal_error(error: impl std::fmt::Display) -> CliError {
    CliError::Terminal(error.to_string())
}

pub async fn run_flow(
    context: super::context::OnboardingContext,
    ports: &mut dyn OnboardingPorts,
) -> Result<OnboardingRun, CliError> {
    let mut model = OnboardingModel::new(context);
    let mut screen = FullScreen::enter().map_err(CliError::Terminal)?;
    let mut events = EventStream::new();
    let (event_sender, mut forwarded) = mpsc::unbounded_channel::<ModelEvent>();
    let mut animation = render::Animation::default();
    let mut worker: Option<SignInWorker> = None;
    let mut ticker = tokio::time::interval(Duration::from_millis(40));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut needs_redraw = true;
    let outcome = 'flow: loop {
        if needs_redraw {
            screen
                .terminal
                .draw(|frame| render::draw(frame, &model, &animation))
                .map_err(terminal_error)?;
            needs_redraw = false;
        }
        let event = tokio::select! {
            _ = ticker.tick() => {
                let typing_finished = animation.advance();
                needs_redraw = render::animates(&model);
                (typing_finished && !model.typing_done())
                    .then_some(ModelEvent::WelcomeTypingFinished)
            }
            terminal_event = events.next() => match terminal_event {
                Some(Ok(Event::Key(key)))
                    if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                {
                    key_press(key.code, key.modifiers).map(ModelEvent::Key)
                }
                Some(Ok(Event::Resize(_, _))) => {
                    needs_redraw = true;
                    None
                }
                Some(Ok(_)) => None,
                Some(Err(error)) => break 'flow Err(terminal_error(error)),
                None => break 'flow Ok(OnboardingOutcome::Cancelled),
            },
            event = forwarded.recv() => event,
        };
        let Some(event) = event else {
            continue;
        };
        needs_redraw = true;
        for effect in model.handle(event, ports) {
            match effect {
                ModelEffect::StartSignIn { attempt } => {
                    worker = Some(spawn_sign_in(attempt, model.provider(), &event_sender));
                }
                ModelEffect::CancelSignIn => {
                    if let Some(worker) = worker.take() {
                        worker.cancel();
                    }
                }
                ModelEffect::CopyUrl { url } => {
                    let _ = SystemClipboardPort::copy_text(&SystemClipboard, &url);
                }
                ModelEffect::ScheduleUrlHelp { attempt } => {
                    let sender = event_sender.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs_f64(SIGN_IN_URL_HELP_DELAY_SECONDS))
                            .await;
                        let _ = sender.send(ModelEvent::UrlHelpElapsed { attempt });
                    });
                }
                ModelEffect::ScheduleSuccessExit => {
                    let sender = event_sender.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs_f64(SUCCESS_EXIT_DELAY_SECONDS))
                            .await;
                        let _ = sender.send(ModelEvent::SuccessDelayElapsed);
                    });
                }
                ModelEffect::Exit(outcome) => break 'flow Ok(outcome),
            }
        }
    };
    if let Some(worker) = worker.take() {
        worker.cancel();
    }
    screen.restore().map_err(CliError::Terminal)?;
    Ok(OnboardingRun {
        outcome: outcome?,
        selected_theme: model.selected_theme(),
    })
}

fn key_press(code: KeyCode, modifiers: KeyModifiers) -> Option<KeyPress> {
    if modifiers.contains(KeyModifiers::CONTROL) {
        return matches!(code, KeyCode::Char('c')).then_some(KeyPress::CtrlC);
    }
    match code {
        KeyCode::Enter => Some(KeyPress::Enter),
        KeyCode::Esc => Some(KeyPress::Escape),
        KeyCode::Up => Some(KeyPress::Up),
        KeyCode::Down => Some(KeyPress::Down),
        KeyCode::Backspace => Some(KeyPress::Backspace),
        KeyCode::Tab => Some(KeyPress::Tab),
        KeyCode::BackTab => Some(KeyPress::BackTab),
        KeyCode::Char(character) => Some(KeyPress::Char(character)),
        _ => None,
    }
}

fn spawn_sign_in(
    attempt: u64,
    provider: &Table,
    events: &mpsc::UnboundedSender<ModelEvent>,
) -> SignInWorker {
    let (cancel_sender, cancel_receiver) = oneshot::channel::<()>();
    let events = events.clone();
    let gateway = HttpSignInGateway::for_provider(provider);
    tokio::spawn(async move {
        let Some(gateway) = gateway else {
            let _ = events.send(ModelEvent::SignInFailed {
                attempt,
                code: Some(SignInErrorCode::StartFailed),
                message: SignInErrorCode::StartFailed.message().to_owned(),
            });
            return;
        };
        let mut service = SignInService::new(gateway, SystemSignInRuntime);
        let event_sender = events.clone();
        let mut sink = move |event: SignInEvent| {
            let mapped = match event {
                SignInEvent::AttemptStarted { sign_in_url, .. } => ModelEvent::SignInStarted {
                    attempt,
                    sign_in_url,
                },
                SignInEvent::StatusChanged(status) => ModelEvent::SignInStatus { attempt, status },
            };
            let _ = event_sender.send(mapped);
        };
        let result = tokio::select! {
            result = service.authenticate(&mut sink) => Some(result),
            _ = cancel_receiver => None,
        };
        service.close().await;
        match result {
            Some(Ok(api_key)) => {
                let _ = events.send(ModelEvent::SignInCompleted { attempt, api_key });
            }
            Some(Err(error)) => {
                let _ = events.send(ModelEvent::SignInFailed {
                    attempt,
                    code: Some(error.code),
                    message: error.message().to_owned(),
                });
            }
            None => {}
        }
    });
    SignInWorker {
        cancel: cancel_sender,
    }
}
