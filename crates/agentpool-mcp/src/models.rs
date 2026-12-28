//! What models.dev knows about the models of the agents, which say little more than a name.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentpool_core::services::agent::default_cache_dir;
use models_dev::{Catalog, Client, Model, Status};
use serde_json::{Value, json};
use tokio::sync::Mutex;

/// Nobody waits longer for what is only an extra.
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// The catalog, loaded when it is first needed.
#[derive(Default)]
pub struct Models(Mutex<Option<(Instant, Option<Arc<Catalog>>)>>);

impl Models {
    /// `None` without a network, if it was never loaded before.
    pub async fn catalog(&self) -> Option<Arc<Catalog>> {
        let mut loaded = self.0.lock().await;
        if let Some((when, catalog)) = &*loaded {
            // An old copy is only good until there is a network again.
            let good_for = if catalog.as_ref().is_some_and(|c| !c.is_outdated()) {
                MAX_AGE
            } else {
                RETRY_AFTER
            };
            if when.elapsed() < good_for {
                return catalog.clone();
            }
        }
        let client = Client::new(folder()).with_timeout(TIMEOUT);
        let catalog = tokio::task::spawn_blocking(move || client.load()).await;
        let catalog = catalog.ok().and_then(Result::ok).map(Arc::new);
        *loaded = Some((Instant::now(), catalog.clone()));
        catalog
    }
}

/// Next to the agent registry's copy.
fn folder() -> PathBuf {
    default_cache_dir().with_file_name("models")
}

/// The model an agent offers as `value` and calls `name`.
pub fn find<'a>(catalog: &'a Catalog, value: &str, name: &str) -> Option<&'a Model> {
    let by_id = catalog.find(value);
    // Claude Code has `opus`, called "Opus 5.5".
    by_id.or_else(|| catalog.find_by_name(name))
}

/// The kinds of content it takes.
pub fn accepts(model: &Model) -> Vec<String> {
    let kinds = model.modalities.input.iter();
    kinds.map(ToString::to_string).collect()
}

/// What helps to choose a model.
pub fn describe(model: &Model) -> Value {
    let mut about = json!({ "accepts": accepts(model) });
    if model.limit.context > 0 {
        about["context"] = json!(model.limit.context);
    }
    if let Some(cost) = &model.cost {
        let mut price = json!({ "input": cost.input, "output": cost.output });
        // Long prompts can cost more.
        let long = cost.tiers.iter().filter(|tier| tier.tier.kind == "context");
        let long: Vec<Value> = long
            .map(|t| json!({ "over_tokens": t.tier.size, "input": t.input, "output": t.output }))
            .collect();
        if !long.is_empty() {
            price["long_context"] = json!(long);
        }
        about["api_usd_per_mtok"] = price;
    }
    if let Some(knowledge) = &model.knowledge {
        about["knowledge"] = json!(knowledge);
    }
    if let Some(released) = &model.release_date {
        about["released"] = json!(released);
    }
    if let Some(status) = &model.status {
        about["status"] = json!(match status {
            Status::Alpha => "alpha",
            Status::Beta => "beta",
            Status::Deprecated => "deprecated",
            Status::Other(status) => status,
        });
    }
    about
}
