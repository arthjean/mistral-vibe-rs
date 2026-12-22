use super::*;

#[derive(Clone)]
pub(super) struct TitleRouting {
    pub(super) routing: ModelRouting,
    pub(super) context: BackendContext,
}

impl TitleRouting {
    pub(super) fn selection(&self) -> Option<UtilitySelection> {
        utility::select(
            &self.routing,
            self.context.credentials.as_ref(),
            ModelAvailability::global(),
            Some(UtilityFeature::Title),
        )
        .ok()
    }
}

pub(super) fn title_routing(config: &LiveDriverConfig) -> ModelRouting {
    let mut providers = config.providers.clone();
    match providers
        .iter_mut()
        .find(|provider| provider.name == config.provider.name)
    {
        Some(entry) => *entry = config.provider.clone(),
        None => providers.push(config.provider.clone()),
    }
    let mut models = config.models.clone();
    if !models
        .iter()
        .any(|model| model.alias == config.model || model.name == config.model)
    {
        models.push(ModelConfig::new(&config.model, &config.provider.name));
    }
    ModelRouting {
        providers,
        models,
        active_alias: Some(config.model.clone()),
        allowed_models: config.allowed_models.clone(),
        api: config.api,
        utility_models: config.utility_models.clone(),
    }
}
