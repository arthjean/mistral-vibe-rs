#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
#[must_use]
pub fn background_creation_flags() -> u32 {
    if has_console() { 0 } else { CREATE_NO_WINDOW }
}

#[cfg(windows)]
fn has_console() -> bool {
    static ATTACHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ATTACHED.get_or_init(|| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONOUT$")
            .is_ok()
    })
}

pub trait BackgroundCommand {
    fn in_background(&mut self) -> &mut Self;
}

impl BackgroundCommand for std::process::Command {
    fn in_background(&mut self) -> &mut Self {
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(self, background_creation_flags());
        self
    }
}

impl BackgroundCommand for tokio::process::Command {
    fn in_background(&mut self) -> &mut Self {
        #[cfg(windows)]
        self.creation_flags(background_creation_flags());
        self
    }
}

pub fn unicode_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
}
