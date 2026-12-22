use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use clap::error::ErrorKind;
use clap::{Arg, ArgAction, ArgMatches, Command};
use toml::Table;
use url::Url;
#[cfg(test)]
use vibe_core::auth::KeyringBackend;
use vibe_core::auth::{AuthUrlSink, McpOAuthStore, open_system_browser};
use vibe_core::config::mcp::normalize_mcp_server_url_with;
use vibe_core::config::{ConfigError, ConfigPaths, ConfigSource, LayeredConfig};
use vibe_core::mcp::{
    DEFAULT_MCP_API_KEY_FORMAT, DEFAULT_MCP_API_KEY_HEADER, DEFAULT_MCP_STARTUP_TIMEOUT_MS,
    DEFAULT_MCP_TOOL_TIMEOUT_MS, McpAuthConfig, McpAuthenticationService, McpOAuthConfig,
    McpServerConfig, McpServerRemoveError, McpStaticAuth, McpTransportConfig,
};

use crate::argparse::{self, Refusal, USAGE_EXIT};

const PROG: &str = "vibe mcp";

const DEFAULT_TRANSPORT: &str = "streamable-http";

#[must_use]
pub fn intercepts(arguments: &[String]) -> bool {
    arguments.first().map(String::as_str) == Some("mcp")
}

#[must_use]
pub(crate) fn declaration() -> Command {
    let mut command = Command::new(PROG)
        .long_about("Configure the MCP servers a session may reach.")
        .disable_help_subcommand(true)
        .args_override_self(true)
        .subcommand(add_declaration())
        .subcommand(remove_declaration());
    command.build();
    command
}

fn help_argument() -> Arg {
    Arg::new("help")
        .short('h')
        .long("help")
        .action(ArgAction::Help)
        .help("Print this help text and exit.")
}

fn add_declaration() -> Command {
    Command::new("add")
        .about("Store an MCP server in the user configuration.")
        .disable_help_flag(true)
        .arg(help_argument())
        .arg(
            Arg::new("name")
                .value_name("NAME")
                .required(true)
                .help("Name the server is configured under."),
        )
        .arg(
            Arg::new("transport")
                .long("transport")
                .value_name("{http,streamable-http,stdio}")
                .value_parser(["http", "streamable-http", "stdio"])
                .default_value(DEFAULT_TRANSPORT)
                .help("Wire protocol the server speaks."),
        )
        .arg(
            Arg::new("url")
                .long("url")
                .value_name("URL")
                .help("Endpoint a remote transport connects to."),
        )
        .arg(
            Arg::new("command")
                .long("command")
                .value_name("COMMAND")
                .help("Executable a stdio server is launched from."),
        )
        .arg(
            Arg::new("arg")
                .long("arg")
                .value_name("VALUE")
                .action(ArgAction::Append)
                .help("Argument passed to the stdio command; repeatable."),
        )
        .arg(
            Arg::new("env")
                .long("env")
                .value_name("NAME=VALUE")
                .action(ArgAction::Append)
                .help("Variable set for the stdio command; repeatable."),
        )
        .arg(
            Arg::new("header")
                .long("header")
                .value_name("NAME=VALUE")
                .action(ArgAction::Append)
                .help("Header sent with every request; repeatable."),
        )
        .arg(
            Arg::new("api_key_env")
                .long("api-key-env")
                .visible_alias("bearer-token-env-var")
                .value_name("VAR")
                .help("Variable holding the API key."),
        )
        .arg(
            Arg::new("api_key_header")
                .long("api-key-header")
                .value_name("HEADER")
                .help("Header the API key is sent in."),
        )
        .arg(
            Arg::new("api_key_format")
                .long("api-key-format")
                .value_name("FORMAT")
                .help("Template the API key is formatted with."),
        )
        .arg(
            Arg::new("no_login")
                .long("no-login")
                .action(ArgAction::SetTrue)
                .help("Store the server without an OAuth login."),
        )
        .arg(
            Arg::new("allow_insecure_http")
                .long("allow-insecure-http")
                .action(ArgAction::SetTrue)
                .help(
                    "Accept a plain http:// URL on a host other than this machine. Nothing \
                     sent to it, credentials included, is encrypted.",
                ),
        )
        .arg(
            Arg::new("startup_timeout_sec")
                .long("startup-timeout-sec")
                .value_name("SECONDS")
                .value_parser(crate::argv::python_float)
                .help("Seconds allowed for the server to start."),
        )
        .arg(
            Arg::new("tool_timeout_sec")
                .long("tool-timeout-sec")
                .value_name("SECONDS")
                .value_parser(crate::argv::python_float)
                .help("Seconds allowed for one tool call."),
        )
}

fn remove_declaration() -> Command {
    Command::new("remove")
        .about("Drop an MCP server from the user configuration.")
        .disable_help_flag(true)
        .arg(help_argument())
        .arg(
            Arg::new("name")
                .value_name("NAME")
                .required(true)
                .help("Name of the server to drop."),
        )
}

pub(crate) type LoginFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + 'a>>;

pub(crate) trait McpOAuthLogin {
    fn login<'a>(
        &'a self,
        authentication: &'a McpAuthenticationService,
        name: &'a str,
        on_url: AuthUrlSink,
    ) -> LoginFuture<'a, ()>;

    fn open(&self, url: &str) -> Result<(), String>;
}

struct ProcessOAuthLogin;

impl McpOAuthLogin for ProcessOAuthLogin {
    fn login<'a>(
        &'a self,
        authentication: &'a McpAuthenticationService,
        name: &'a str,
        on_url: AuthUrlSink,
    ) -> LoginFuture<'a, ()> {
        Box::pin(async move {
            authentication
                .login(name, on_url, &None)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
    }

    fn open(&self, url: &str) -> Result<(), String> {
        let _ = open_system_browser(url);
        Ok(())
    }
}

pub struct McpEnvironment {
    vibe_home: PathBuf,
    working_directory: PathBuf,
    authentication: McpAuthenticationService,
    login: Box<dyn McpOAuthLogin>,
}

impl McpEnvironment {
    #[must_use]
    pub fn from_process() -> Self {
        let working_directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let vibe_home =
            crate::tui::startup::workspace_paths_for(None, &working_directory).vibe_home;
        Self {
            vibe_home,
            working_directory,
            authentication: McpAuthenticationService::new(Some(Arc::new(McpOAuthStore::native()))),
            login: Box::new(ProcessOAuthLogin),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn for_home(
        vibe_home: impl Into<PathBuf>,
        working_directory: impl Into<PathBuf>,
        keyring: Arc<dyn KeyringBackend>,
        login: Box<dyn McpOAuthLogin>,
    ) -> Self {
        Self {
            vibe_home: vibe_home.into(),
            working_directory: working_directory.into(),
            authentication: McpAuthenticationService::new(Some(Arc::new(McpOAuthStore::new(
                keyring, false,
            )))),
            login,
        }
    }

    fn store(&self) -> LayeredConfig {
        LayeredConfig::new(
            ConfigPaths {
                vibe_home: self.vibe_home.clone(),
                working_directory: self.working_directory.clone(),
            },
            Table::new(),
        )
        .with_sources(BTreeSet::from([ConfigSource::User]))
    }

    async fn bind(&self, store: &LayeredConfig) -> Result<(), String> {
        let servers = store
            .load()
            .and_then(|snapshot| snapshot.mcp_servers(&self.working_directory))
            .map_err(mcp_failure)?;
        self.authentication.bind_catalog(&servers, None).await;
        Ok(())
    }
}

#[must_use]
pub async fn run(
    arguments: &[String],
    environment: &McpEnvironment,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let root = declaration();
    match arguments.split_first() {
        None => print_help(&root, stdout),
        Some((first, _))
            if first == "-h" || (first.len() > 2 && "--help".starts_with(first.as_str())) =>
        {
            print_help(&root, stdout)
        }
        Some((first, rest)) => match (Subcommand::named(first), root.find_subcommand(first)) {
            (Some(subcommand), Some(sub)) => {
                dispatch(&root, subcommand, sub, rest, environment, stdout, stderr).await
            }
            _ if first.starts_with('-') => fail(
                &root,
                PROG,
                &Refusal::Unrecognized(first.clone()).to_string(),
                stderr,
            ),
            _ => fail(
                &root,
                PROG,
                &Refusal::InvalidChoice {
                    argument: "mcp_command".to_owned(),
                    value: first.clone(),
                    choices: argparse::subcommand_names(&root),
                }
                .to_string(),
                stderr,
            ),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Add,
    Remove,
}

impl Subcommand {
    fn named(name: &str) -> Option<Self> {
        match name {
            "add" => Some(Self::Add),
            "remove" => Some(Self::Remove),
            _ => None,
        }
    }
}

async fn dispatch(
    root: &Command,
    subcommand: Subcommand,
    sub: &Command,
    rest: &[String],
    environment: &McpEnvironment,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let prog = format!("{PROG} {}", sub.get_name());
    let argv = std::iter::once(prog.clone())
        .chain(rest.iter().cloned())
        .map(std::ffi::OsString::from)
        .collect();
    let reading = crate::argv::reading::read(sub, argv, &[]);
    let parsed = sub.clone().try_get_matches_from(reading.argv);
    if let (Ok(_), Some(refusal)) = (&parsed, &reading.refusal) {
        return fail(sub, &prog, &refusal.to_string(), stderr);
    }
    let matches = match parsed {
        Ok(matches) => matches,
        Err(error) if error.kind() == ErrorKind::DisplayHelp => {
            return print_help(sub, stdout);
        }
        Err(error) => {
            let (scope, message) = translate(&error, sub);
            return match scope {
                Scope::Root => fail(root, PROG, &message, stderr),
                Scope::Sub => fail(sub, &prog, &message, stderr),
            };
        }
    };
    match subcommand {
        Subcommand::Remove => {
            let requested = matches
                .get_one::<String>("name")
                .cloned()
                .unwrap_or_default();
            match remove(&requested, environment).await {
                Ok(message) => write_line(stdout, &message),
                Err(message) => fail(sub, &prog, &message, stderr),
            }
        }
        Subcommand::Add => match add(&matches, environment, stdout, stderr).await {
            Ok(code) => code,
            Err(message) => fail(root, PROG, &message, stderr),
        },
    }
}

struct AddCommand {
    config: McpServerConfig,
    login: bool,
}

async fn add(
    matches: &ArgMatches,
    environment: &McpEnvironment,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<u8, String> {
    let command = parse_add(matches)?;
    let store = environment.store();
    let addition = store
        .persist_mcp_server(&command.config)
        .map_err(mcp_failure)?;
    environment.bind(&store).await?;
    let message = if addition.created {
        format!("Added MCP server `{}`.", addition.server.alias)
    } else {
        format!(
            "MCP server `{}` is already configured.",
            addition.server.alias
        )
    };
    if !matches!(addition.server.auth, McpAuthConfig::Oauth(_)) {
        return Ok(write_line(stdout, &message));
    }
    if !command.login {
        return Ok(write_line(
            stdout,
            &format!(
                "{message}\nRun `/mcp login {}` to authenticate.",
                addition.server.alias
            ),
        ));
    }
    let _ = writeln!(stdout, "{message}");
    match authenticate(&addition.server.alias, environment, stdout, stderr).await {
        Ok(()) => Ok(write_line(stdout, "OAuth login completed.")),
        Err(error) => {
            let _ = writeln!(stderr, "{PROG} add: OAuth login failed: {error}");
            let _ = writeln!(
                stderr,
                "Run `/mcp login {}` to authenticate.",
                addition.server.alias
            );
            Ok(1)
        }
    }
}

async fn authenticate(
    name: &str,
    environment: &McpEnvironment,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<(), String> {
    let (sender, mut urls) =
        tokio::sync::mpsc::unbounded_channel::<(String, tokio::sync::oneshot::Sender<()>)>();
    let on_url: AuthUrlSink = Arc::new(move |url| {
        let (shown, wait) = tokio::sync::oneshot::channel();
        let sent = sender.send((url, shown)).is_ok();
        Box::pin(async move {
            if sent {
                let _ = wait.await;
            }
        })
    });
    let login = environment
        .login
        .login(&environment.authentication, name, on_url);
    tokio::pin!(login);
    loop {
        tokio::select! {
            biased;
            Some((url, shown)) = urls.recv() => {
                let _ = writeln!(stdout, "Open this URL in your browser:\n\n  {url}");
                if let Err(reason) = environment.login.open(&url) {
                    let _ = writeln!(stderr, "Could not open the browser: {reason}");
                }
                let _ = shown.send(());
            }
            outcome = &mut login => return outcome,
        }
    }
}

fn parse_add(matches: &ArgMatches) -> Result<AddCommand, String> {
    let alias = vibe_core::config::mcp::normalize_mcp_server_name(
        matches.get_one::<String>("name").map_or("", String::as_str),
    );
    let transport = matches
        .get_one::<String>("transport")
        .map_or(DEFAULT_TRANSPORT, String::as_str);
    if transport == "stdio" {
        return Ok(AddCommand {
            config: stdio_add(matches, alias)?,
            login: false,
        });
    }
    remote_add(matches, alias, transport)
}

fn stdio_add(matches: &ArgMatches, alias: String) -> Result<McpServerConfig, String> {
    let remote_only = named(&[
        ("--url", text(matches, "url").is_some()),
        ("--header", !texts(matches, "header").is_empty()),
        ("--api-key-env", text(matches, "api_key_env").is_some()),
        (
            "--api-key-header",
            text(matches, "api_key_header").is_some(),
        ),
        (
            "--api-key-format",
            text(matches, "api_key_format").is_some(),
        ),
        ("--no-login", matches.get_flag("no_login")),
        (
            "--allow-insecure-http",
            matches.get_flag("allow_insecure_http"),
        ),
    ]);
    if !remote_only.is_empty() {
        return Err(format!("--transport stdio does not accept {remote_only}."));
    }
    let Some(command) = text(matches, "command") else {
        return Err("--transport stdio needs --command.".to_owned());
    };
    Ok(server(
        alias,
        McpTransportConfig::Stdio {
            command: command.to_owned(),
            arguments: texts(matches, "arg")
                .into_iter()
                .map(str::to_owned)
                .collect(),
            environment: pairs(&texts(matches, "env"), "--env", Case::Sensitive)?,
            working_directory: None,
        },
        McpAuthConfig::default(),
        matches,
    ))
}

fn remote_add(matches: &ArgMatches, alias: String, transport: &str) -> Result<AddCommand, String> {
    let stdio_only = named(&[
        ("--command", text(matches, "command").is_some()),
        ("--arg", !texts(matches, "arg").is_empty()),
        ("--env", !texts(matches, "env").is_empty()),
    ]);
    if !stdio_only.is_empty() {
        return Err(format!("only --transport stdio accepts {stdio_only}."));
    }
    let Some(requested) = text(matches, "url") else {
        return Err("--url is what an http or streamable-http server is reached at.".to_owned());
    };
    let headers = pairs(&texts(matches, "header"), "--header", Case::Insensitive)?;
    let api_key_env = text(matches, "api_key_env");
    let api_key_header = text(matches, "api_key_header");
    let api_key_format = text(matches, "api_key_format");
    let statics = !headers.is_empty()
        || api_key_env.is_some()
        || api_key_header.is_some()
        || api_key_format.is_some();
    let no_login = matches.get_flag("no_login");
    if statics && no_login {
        return Err(
            "--no-login asks for OAuth, which the static authentication options replace."
                .to_owned(),
        );
    }
    let auth = if statics {
        McpAuthConfig::Static(static_auth(
            &headers,
            api_key_env,
            api_key_header,
            api_key_format,
        )?)
    } else {
        McpAuthConfig::Oauth(McpOAuthConfig::default())
    };
    let normalized =
        normalize_mcp_server_url_with(requested, matches.get_flag("allow_insecure_http"))
            .map_err(mcp_failure)?;
    let url = Url::parse(&normalized)
        .map_err(|_| "--url is not an address a server can be reached at.".to_owned())?;
    let transport = if transport == "http" {
        McpTransportConfig::Http { url, headers }
    } else {
        McpTransportConfig::StreamableHttp { url, headers }
    };
    let login = matches!(auth, McpAuthConfig::Oauth(_)) && !no_login;
    Ok(AddCommand {
        config: server(alias, transport, auth, matches),
        login,
    })
}

fn static_auth(
    headers: &BTreeMap<String, String>,
    api_key_env: Option<&str>,
    api_key_header: Option<&str>,
    api_key_format: Option<&str>,
) -> Result<McpStaticAuth, String> {
    if api_key_header.is_some() && api_key_env.is_none() {
        return Err("--api-key-header needs --api-key-env.".to_owned());
    }
    if api_key_format.is_some() && api_key_env.is_none() {
        return Err("--api-key-format needs --api-key-env.".to_owned());
    }
    let carrier = api_key_header.unwrap_or(DEFAULT_MCP_API_KEY_HEADER);
    if api_key_env.is_some()
        && headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case(carrier))
    {
        return Err(format!(
            "--header already defines the API key header `{carrier}`."
        ));
    }
    Ok(McpStaticAuth {
        api_key_env: api_key_env.unwrap_or_default().to_owned(),
        api_key_header: carrier.to_owned(),
        api_key_format: api_key_format
            .unwrap_or(DEFAULT_MCP_API_KEY_FORMAT)
            .to_owned(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    Sensitive,
    Insensitive,
}

fn pairs(values: &[&str], flag: &str, case: Case) -> Result<BTreeMap<String, String>, String> {
    let mut parsed = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for value in values {
        let Some((name, value)) = value.split_once('=') else {
            return Err(format!("{flag} values are spelled NAME=VALUE."));
        };
        let name = name.trim();
        let key = match case {
            Case::Sensitive => name.to_owned(),
            Case::Insensitive => name.to_lowercase(),
        };
        if !seen.insert(key) {
            return Err(format!("{flag} names `{name}` twice."));
        }
        parsed.insert(name.to_owned(), value.trim().to_owned());
    }
    Ok(parsed)
}

fn server(
    alias: String,
    transport: McpTransportConfig,
    auth: McpAuthConfig,
    matches: &ArgMatches,
) -> McpServerConfig {
    McpServerConfig {
        alias,
        transport,
        enabled: true,
        disabled_tools: BTreeSet::new(),
        startup_timeout_ms: milliseconds(
            matches,
            "startup_timeout_sec",
            DEFAULT_MCP_STARTUP_TIMEOUT_MS,
        ),
        tool_timeout_ms: milliseconds(matches, "tool_timeout_sec", DEFAULT_MCP_TOOL_TIMEOUT_MS),
        auth,
        prompt: None,
        sampling_enabled: true,
        declared: None,
    }
}

fn milliseconds(matches: &ArgMatches, id: &str, default_ms: u64) -> u64 {
    matches
        .get_one::<f64>(id)
        .map_or(default_ms, |seconds| (seconds * 1_000.0) as u64)
}

fn named(flags: &[(&str, bool)]) -> String {
    flags
        .iter()
        .filter(|(_, given)| *given)
        .map(|(flag, _)| *flag)
        .collect::<Vec<_>>()
        .join(", ")
}

fn text<'a>(matches: &'a ArgMatches, id: &str) -> Option<&'a str> {
    matches
        .get_one::<String>(id)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
}

fn texts<'a>(matches: &'a ArgMatches, id: &str) -> Vec<&'a str> {
    matches
        .get_many::<String>(id)
        .map(|values| values.map(String::as_str).collect())
        .unwrap_or_default()
}

fn mcp_failure(error: ConfigError) -> String {
    match error {
        ConfigError::InvalidMcp(message) => message,
        other => other.to_string(),
    }
}

async fn remove(name: &str, environment: &McpEnvironment) -> Result<String, String> {
    let store = environment.store();
    environment.bind(&store).await?;
    let removal = environment
        .authentication
        .remove_with_credentials(&store, name, &None)
        .await
        .map_err(|error| match error {
            McpServerRemoveError::Config(error) => mcp_failure(error),
            McpServerRemoveError::Credentials(error) => {
                format!("Failed to remove OAuth credentials for `{name}`: {error}")
            }
        })?;
    Ok(if removal.removed {
        format!("Removed MCP server `{}`.", removal.name)
    } else {
        format!(
            "MCP server `{}` is not configured in the user config.",
            removal.name
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Root,
    Sub,
}

fn translate(error: &clap::Error, sub: &Command) -> (Scope, String) {
    let scope = if error.kind() == ErrorKind::UnknownArgument {
        Scope::Root
    } else {
        Scope::Sub
    };
    let message = argparse::refusal(error, sub, |_| Some("float")).map_or_else(
        || {
            error
                .to_string()
                .lines()
                .next()
                .unwrap_or("invalid arguments")
                .trim_start_matches("error: ")
                .to_owned()
        },
        |refusal| refusal.to_string(),
    );
    (scope, message)
}

fn fail(command: &Command, prog: &str, message: &str, stderr: &mut dyn Write) -> u8 {
    let _ = write!(
        stderr,
        "{}",
        argparse::error_block(&argparse::usage_line(command), prog, message)
    );
    USAGE_EXIT
}

fn print_help(command: &Command, stdout: &mut dyn Write) -> u8 {
    argparse::print_help(command, stdout);
    0
}

fn write_line(stdout: &mut dyn Write, message: &str) -> u8 {
    let _ = writeln!(stdout, "{message}");
    0
}

#[cfg(test)]
mod mcp_command_tests;
