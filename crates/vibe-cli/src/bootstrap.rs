use std::path::{Path, PathBuf};
use std::sync::Arc;

use vibe_app_server::client::{LiveDriverConfig, SessionOptions};
use vibe_app_server::harness::HarnessSelection;
use vibe_app_server::resources::{
    CoreResourceBackend, production_mcp_authentication, production_mcp_factory,
};
use vibe_app_server::server::AppServer;
use vibe_app_server::workspace::WorkspaceService;
use vibe_core::config::DotenvValues;
use vibe_core::mcp::SamplingHandler;
use vibe_core::provider::config::{BackendKind, ModelRouting, ProviderConfig};
use vibe_core::tools::builtins::WebSearchAccess;

use secrecy::SecretString;
use url::Url;

use crate::{Arguments, CliError, price_per_million_micros};

const SYSTEM_PROMPT: &str = "You are Mistral Vibe.";

pub(crate) fn dotenv_values(arguments: &Arguments) -> DotenvValues {
    let working_directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    DotenvValues::global(&crate::tui::startup::vibe_home_directory(
        arguments,
        &working_directory,
    ))
}

pub(crate) fn launch_provider(
    arguments: &Arguments,
    routing: &ModelRouting,
) -> Result<ProviderConfig, CliError> {
    let mut provider = routing
        .launch_provider(
            arguments.provider_style(),
            arguments.api_base(),
            arguments.credential_environment(),
        )
        .ok_or_else(|| {
            CliError::Configuration(format!(
                "`{}` is not a provider style this build speaks",
                arguments.provider_style()
            ))
        })?;
    if !provider_arguments_given(arguments)
        && let Some(configured) = routing
            .model(None)
            .ok()
            .and_then(|model| routing.provider_for(&model).ok())
            .filter(|configured| configured.backend == provider.backend)
    {
        provider.api_base = configured.api_base;
    }
    Ok(provider)
}

pub(crate) fn model_routing(workspace: &WorkspaceService) -> Result<ModelRouting, CliError> {
    let snapshot = workspace
        .layered_config()
        .load()
        .map_err(|error| CliError::Configuration(error.to_string()))?;
    Ok(ModelRouting::from_effective(
        &snapshot.effective,
        snapshot.active_model_alias(),
    ))
}

pub(crate) const DEFAULT_PROVIDER_STYLE: &str = "mistral";
pub(crate) const DEFAULT_API_BASE: &str = "https://api.mistral.ai/v1";
pub(crate) const DEFAULT_CREDENTIAL_ENVIRONMENT: &str = "MISTRAL_API_KEY";
pub(crate) const DEFAULT_INPUT_PRICE: f64 = 1.5;
pub(crate) const DEFAULT_OUTPUT_PRICE: f64 = 7.5;

#[derive(Debug, Clone)]
pub(crate) struct ProgrammaticRoute {
    pub(crate) model: String,
    pub(crate) provider: ProviderConfig,
    pub(crate) input_price: f64,
    pub(crate) output_price: f64,
    pub(crate) mistral: Option<ProviderConfig>,
}

fn provider_arguments_given(arguments: &Arguments) -> bool {
    arguments.provider_style.is_some()
        || arguments.api_base.is_some()
        || arguments.credential_environment.is_some()
}

pub(crate) fn programmatic_route(
    arguments: &Arguments,
    workspace: &WorkspaceService,
) -> Result<ProgrammaticRoute, CliError> {
    let snapshot = workspace
        .layered_config()
        .load()
        .map_err(|error| CliError::Configuration(error.to_string()))?;
    let routing = ModelRouting::from_effective(&snapshot.effective, snapshot.active_model_alias());
    let model = match &arguments.model {
        Some(model) => model.clone(),
        None => routing
            .active_alias
            .clone()
            .unwrap_or_else(|| arguments.model().to_owned()),
    };
    let configured = routing.model(Some(&model)).ok();
    let configured_provider = configured
        .as_ref()
        .and_then(|entry| routing.provider_for(entry).ok());
    let provider = match configured_provider {
        Some(provider) if !provider_arguments_given(arguments) => provider,
        _ => launch_provider(arguments, &routing)?,
    };
    let prices = configured
        .as_ref()
        .and_then(|entry| model_prices(&snapshot.effective, &entry.alias));
    let prices_given = arguments.input_price.is_some() || arguments.output_price.is_some();
    let (input_price, output_price) = match prices {
        Some(prices) if !prices_given => prices,
        _ => (arguments.input_price(), arguments.output_price()),
    };
    let mistral = if provider.backend == BackendKind::Mistral {
        Some(provider.clone())
    } else {
        routing
            .providers
            .iter()
            .find(|candidate| candidate.backend == BackendKind::Mistral)
            .cloned()
    };
    Ok(ProgrammaticRoute {
        model,
        provider,
        input_price,
        output_price,
        mistral,
    })
}

fn model_prices(effective: &toml::Table, alias: &str) -> Option<(f64, f64)> {
    let entry = match effective.get("models")? {
        toml::Value::Table(models) => models.get(alias)?.as_table()?,
        toml::Value::Array(models) => {
            models
                .iter()
                .filter_map(toml::Value::as_table)
                .find(|entry| {
                    entry
                        .get("alias")
                        .or_else(|| entry.get("name"))
                        .and_then(toml::Value::as_str)
                        == Some(alias)
                })?
        }
        _ => return None,
    };
    let price = |key: &str| {
        entry
            .get(key)
            .and_then(|value| {
                value
                    .as_float()
                    .or_else(|| value.as_integer().map(|n| n as f64))
            })
            .unwrap_or(0.0)
    };
    Some((price("input_price"), price("output_price")))
}

pub(crate) fn programmatic_credential(
    arguments: &Arguments,
    provider: &ProviderConfig,
) -> Result<String, CliError> {
    let variable = &provider.api_key_env_var;
    if variable.is_empty() {
        return Ok(String::new());
    }
    let working_directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let vibe_home = crate::tui::startup::vibe_home_directory(arguments, &working_directory);
    crate::tui::setup::persisted_credential(&vibe_home, variable).ok_or_else(|| {
        CliError::MissingApiKey {
            variable: variable.clone(),
            provider: provider.name.clone(),
        }
    })
}

pub(crate) fn route_driver_config(
    route: &ProgrammaticRoute,
    workspace: &WorkspaceService,
) -> Result<LiveDriverConfig, CliError> {
    driver_config(
        workspace,
        model_routing(workspace)?,
        route.provider.clone(),
        route.model.clone(),
        (route.input_price, route.output_price),
    )
}

pub(crate) fn route_resource_server(
    arguments: &Arguments,
    workspace: WorkspaceService,
    route: &ProgrammaticRoute,
    credential: String,
    sampling: Option<Arc<dyn SamplingHandler>>,
) -> Result<AppServer, CliError> {
    let mut launch = arguments.clone();
    launch.api_base = Some(route.provider.api_base.clone());
    let web_search = match &route.mistral {
        Some(mistral) if *mistral == route.provider => Some((mistral, credential.clone())),
        Some(mistral) => programmatic_credential(arguments, mistral)
            .ok()
            .map(|key| (mistral, key)),
        None => None,
    }
    .filter(|(_, key)| !key.is_empty())
    .map(|(mistral, key)| {
        let mut target = arguments.clone();
        target.api_base = Some(mistral.api_base.clone());
        web_search_access(&target, key)
    });
    Ok(resource_server(&launch, workspace, credential, sampling)?
        .using_web_search_access(web_search))
}

pub(crate) fn live_driver_config(
    arguments: &Arguments,
    model: &str,
    workspace: &WorkspaceService,
) -> Result<LiveDriverConfig, CliError> {
    let routing = model_routing(workspace)?;
    let provider = launch_provider(arguments, &routing)?;
    driver_config(
        workspace,
        routing,
        provider,
        model.to_owned(),
        (arguments.input_price(), arguments.output_price()),
    )
}

fn driver_config(
    workspace: &WorkspaceService,
    routing: ModelRouting,
    provider: ProviderConfig,
    model: String,
    (input_price, output_price): (f64, f64),
) -> Result<LiveDriverConfig, CliError> {
    Ok(LiveDriverConfig {
        compaction_prompts: workspace.compaction_prompts(),
        provider,
        providers: routing.providers,
        allowed_models: routing.allowed_models,
        utility_models: routing.utility_models,
        models: routing.models,
        model,
        api: routing.api,
        system_prompt: SYSTEM_PROMPT.to_owned(),
        session_root: workspace.logged_session_root(),
        input_price_per_million_micros: price_per_million_micros(input_price)?,
        output_price_per_million_micros: price_per_million_micros(output_price)?,
    })
}

pub(crate) fn resource_server(
    arguments: &Arguments,
    workspace: WorkspaceService,
    credential: String,
    sampling: Option<Arc<dyn SamplingHandler>>,
) -> Result<AppServer, CliError> {
    let resource_backend = CoreResourceBackend::default()
        .with_config(workspace.layered_config())
        .with_mcp_factory(production_mcp_factory(sampling))
        .with_mcp_authentication(production_mcp_authentication());
    let harness =
        HarnessSelection::resolve(arguments.experimental_harness, arguments.legacy_harness);
    Ok(AppServer::with_resource_backend(Arc::new(resource_backend))
        .using_workspace_service(workspace)
        .using_web_search_access(Some(web_search_access(arguments, credential)))
        .using_utility_provider(crate::tui::startup::utility_provider(arguments))
        .using_harness_selection(harness))
}

fn web_search_access(arguments: &Arguments, credential: String) -> WebSearchAccess {
    let endpoint = Url::parse(arguments.api_base())
        .ok()
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|| WebSearchAccess::DEFAULT_ENDPOINT.to_owned());
    WebSearchAccess {
        endpoint,
        api_key: SecretString::from(credential),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Launch {
    Interactive,
    Programmatic,
}

const HEADLESS_WITHHELD_TOOLS: [&str; 2] = ["ask_user_question", "exit_plan_mode"];

pub(crate) fn session_options(
    arguments: &Arguments,
    working_directory: &Path,
    model: String,
    mode: Option<String>,
    reasoning_effort: Option<String>,
    launch: Launch,
) -> SessionOptions {
    let headless = launch == Launch::Programmatic;
    let budgets = if headless {
        Budgets::of(arguments)
    } else {
        Budgets::default()
    };
    let (agent, auto_approve) = agent_selection(arguments);
    SessionOptions {
        working_directory: working_directory.to_string_lossy().into_owned(),
        session_id: arguments.resume.clone(),
        add_directories: arguments
            .add_directories
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        trusted: arguments.trust,
        agent,
        tool_filters: arguments.tool_filters.clone(),
        enabled_tools: arguments.enabled_tools.clone(),
        disabled_tools: disabled_tools(&arguments.disabled_tools, headless),
        mcp_servers: Vec::new(),
        model: Some(model),
        max_turns: budgets.max_turns,
        max_tokens: budgets.max_tokens,
        max_price_micros: budgets.max_price_micros,
        mode,
        thinking: reasoning_effort.is_some(),
        reasoning_effort,
        auto_approve,
        headless,
        resume: arguments.resume.clone(),
        continue_session: arguments.continue_session,
    }
}

fn agent_selection(arguments: &Arguments) -> (Option<String>, bool) {
    if arguments.auto_approve && arguments.agent.is_none() {
        return (Some("auto-approve".to_owned()), false);
    }
    (arguments.agent.clone(), arguments.auto_approve)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Budgets {
    pub(crate) max_turns: Option<i64>,
    pub(crate) max_tokens: Option<i64>,
    pub(crate) max_price_micros: Option<i64>,
}

impl Budgets {
    pub(crate) fn of(arguments: &Arguments) -> Self {
        Self {
            max_turns: arguments.max_turns,
            max_tokens: arguments.max_tokens,
            max_price_micros: arguments
                .max_price
                .filter(|price| !price.is_nan())
                .map(|price| (price * 1_000_000.0).round() as i64),
        }
    }
}

fn disabled_tools(requested: &[String], headless: bool) -> Vec<String> {
    let mut names = requested.to_vec();
    if headless {
        for withheld in HEADLESS_WITHHELD_TOOLS {
            if !names.iter().any(|name| name == withheld) {
                names.push(withheld.to_owned());
            }
        }
    }
    names
}

#[cfg(test)]
mod bootstrap_tests;
