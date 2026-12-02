use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use crate::{ChatRequest, Provider, ProviderError, ProviderStream};

#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: Arc<RwLock<HashMap<String, Arc<dyn Provider>>>>,
    allowed_models: Arc<HashMap<String, Arc<[String]>>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_allowed_models(mut self, lists: HashMap<String, Vec<String>>) -> Self {
        self.allowed_models = Arc::new(
            lists
                .into_iter()
                .map(|(id, models)| (id, models.into()))
                .collect(),
        );
        self
    }

    fn allowed_models(&self, id: &str) -> Option<Arc<[String]>> {
        self.allowed_models
            .get(id)
            .cloned()
            .or_else(|| (id == "openrouter").then(|| Arc::from([])))
    }

    pub fn allowed_models_for(&self, id: &str) -> Option<Vec<String>> {
        self.allowed_models(id).map(|models| models.iter().cloned().collect())
    }

    pub fn ensure_model_allowed(&self, id: &str, model: &str) -> Result<(), ProviderError> {
        match self.allowed_models(id) {
            Some(allowed) => ensure_allowed(id, model, &allowed),
            None => Ok(()),
        }
    }

    pub fn catalog_disabled(&self, id: &str) -> bool {
        self.allowed_models(id)
            .is_some_and(|allowed| allowed.is_empty())
    }

    pub fn filter_models(&self, id: &str, models: &mut Vec<String>) {
        if let Some(allowed) = self.allowed_models(id) {
            models.retain(|model| allowed.contains(model));
        }
    }

    pub fn register(&self, provider: Arc<dyn Provider>) {
        self.providers
            .write()
            .unwrap()
            .insert(provider.id().to_string(), provider);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Provider>> {
        let provider = self.providers.read().unwrap().get(id).cloned()?;
        match self.allowed_models(id) {
            Some(allowed) => Some(Arc::new(RestrictedProvider { provider, allowed })),
            None => Some(provider),
        }
    }

    /// Shared catalogs are cached without project-specific filtering.
    pub async fn raw_model_catalog(&self, id: &str) -> Result<Vec<String>, ProviderError> {
        if self.catalog_disabled(id) {
            return Ok(Vec::new());
        }
        let provider = self
            .providers
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| ProviderError::Protocol(format!("provedor '{id}' não registrado")))?;
        provider.list_models().await
    }

    pub fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.providers.read().unwrap().keys().cloned().collect();
        ids.sort();
        ids
    }
}

fn ensure_allowed(id: &str, model: &str, allowed: &[String]) -> Result<(), ProviderError> {
    if !model.is_empty() && allowed.iter().any(|entry| entry == model) {
        Ok(())
    } else {
        Err(ProviderError::ModelNotAllowed {
            provider: id.to_owned(),
            model: model.to_owned(),
        })
    }
}

struct RestrictedProvider {
    provider: Arc<dyn Provider>,
    allowed: Arc<[String]>,
}

#[async_trait::async_trait]
impl Provider for RestrictedProvider {
    fn id(&self) -> &str {
        self.provider.id()
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        if self.allowed.is_empty() {
            return Ok(Vec::new());
        }
        let mut models = self.provider.list_models().await?;
        models.retain(|model| self.allowed.contains(model));
        Ok(models)
    }

    async fn stream_chat(&self, request: ChatRequest) -> Result<ProviderStream, ProviderError> {
        ensure_allowed(self.id(), &request.model, &self.allowed)?;
        self.provider.stream_chat(request).await
    }

    fn last_payload(&self) -> Option<serde_json::Value> {
        self.provider.last_payload()
    }
}
