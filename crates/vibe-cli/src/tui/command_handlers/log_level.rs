use vibe_core::observability::{LogLevel, LogLevelChain};

use super::Effect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) enum Badge {
    Session,
    Config,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::tui) struct Applied {
    pub session: Option<LogLevel>,
    pub config: Option<LogLevel>,
    pub config_cleared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::tui) struct Picker {
    chain: LogLevelChain,
    session: Option<LogLevel>,
    config: Option<LogLevel>,
    highlighted: LogLevel,
    focused: Badge,
}

impl Picker {
    #[must_use]
    pub(in crate::tui) fn new(chain: LogLevelChain) -> Self {
        Self {
            session: chain.session,
            config: chain.config,
            highlighted: chain.session.unwrap_or(chain.effective),
            focused: Badge::Session,
            chain,
        }
    }

    pub(in crate::tui) const fn highlighted(&self) -> LogLevel {
        self.highlighted
    }

    pub(in crate::tui) const fn focused(&self) -> Badge {
        self.focused
    }

    pub(in crate::tui) const fn session(&self) -> Option<LogLevel> {
        self.session
    }

    pub(in crate::tui) const fn config(&self) -> Option<LogLevel> {
        self.config
    }

    pub(in crate::tui) fn highlight(&mut self, level: LogLevel) {
        self.highlighted = level;
    }

    pub(in crate::tui) fn focus(&mut self, badge: Badge) {
        self.focused = badge;
    }

    pub(in crate::tui) fn toggle(&mut self) {
        let level = Some(self.highlighted);
        let slot = match self.focused {
            Badge::Session => &mut self.session,
            Badge::Config => &mut self.config,
        };
        *slot = if *slot == level { None } else { level };
    }

    #[must_use]
    pub(in crate::tui) fn effective(&self) -> LogLevel {
        self.session
            .or(self.chain.env)
            .or(self.config)
            .unwrap_or(LogLevel::DEFAULT)
    }

    #[must_use]
    pub(in crate::tui) fn subtitle(&self) -> String {
        let source = if let Some(session) = self.session {
            format!("session override: {}", session.as_str())
        } else if let Some(env) = self.chain.env {
            format!("env LOG_LEVEL: {}", env.as_str())
        } else if let Some(config) = self.config {
            format!("config.toml: {}", config.as_str())
        } else {
            "default".to_owned()
        };
        format!("Effective: {}  ({source})", self.effective().as_str())
    }

    #[must_use]
    pub(in crate::tui) fn applied(&self) -> Applied {
        Applied {
            session: self.session,
            config: self.config,
            config_cleared: self.chain.config.is_some() && self.config.is_none(),
        }
    }
}

pub(in crate::tui) trait LogLevelBackend {
    fn chain(&self) -> LogLevelChain;
    fn set_session_override(&mut self, level: Option<LogLevel>);
    fn persist(&mut self, level: Option<LogLevel>) -> Result<(), String>;
    fn emit(&mut self, effect: Effect);
}

pub(in crate::tui) fn apply(applied: Applied, backend: &mut impl LogLevelBackend) {
    let mut parts = Vec::new();
    let previous = backend.chain();
    backend.set_session_override(applied.session);
    match applied.session {
        Some(level) => parts.push(format!("session override → {}", level.as_str())),
        None if previous.session.is_some() => parts.push("session override cleared".to_owned()),
        None => {}
    }
    let written = if let Some(level) = applied.config {
        Some(
            backend
                .persist(Some(level))
                .map(|()| format!("config.toml → {}", level.as_str())),
        )
    } else if applied.config_cleared {
        Some(
            backend
                .persist(None)
                .map(|()| "config.toml cleared".to_owned()),
        )
    } else {
        None
    };
    match written {
        Some(Err(error)) => {
            backend.emit(Effect::ClosePanel);
            backend.emit(Effect::Error(format!(
                "Failed to persist log-level config: {error}"
            )));
            return;
        }
        Some(Ok(feedback)) => parts.push(feedback),
        None => {}
    }
    let effective = backend.chain().effective;
    let feedback = if parts.is_empty() {
        format!("Log level unchanged  (effective: {})", effective.as_str())
    } else {
        format!("{}  (effective: {})", parts.join("  "), effective.as_str())
    };
    backend.emit(Effect::ClosePanel);
    backend.emit(Effect::Message(feedback));
}
