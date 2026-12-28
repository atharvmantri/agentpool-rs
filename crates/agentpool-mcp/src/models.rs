//! What models.dev and OpenRouter know about the models of the agents, which say little more than
//! a name.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentpool_core::services::agent::default_cache_dir;
use model_scores::Scores;
use models_dev::{Catalog, Model, Status};
use serde_json::{Value, json};
use tokio::sync::Mutex;

/// Nobody waits longer for what is only an extra.
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// Named once where scores are shown: OpenRouter asks for it.
pub const SCORES_FROM: &str = "Artificial Analysis (https://artificialanalysis.ai) via OpenRouter: \
    Coding Agent Index and Intelligence Index, higher is better, small differences mean little";

/// What is known, loaded when it is first needed.
#[derive(Default)]
pub struct Models {
    catalog: Extra<Catalog>,
    scores: Extra<Scores>,
}

impl Models {
    /// Each is `None` without a network, if it was never loaded before.
    pub async fn load(&self) -> (Option<Arc<Catalog>>, Option<Arc<Scores>>) {
        let catalog = models_dev::Client::new(folder()).with_timeout(TIMEOUT);
        let scores = model_scores::Client::new(folder()).with_timeout(TIMEOUT);
        tokio::join!(
            self.catalog
                .get(Catalog::is_outdated, move || catalog.load().ok()),
            self.scores
                .get(Scores::is_outdated, move || scores.load().ok()),
        )
    }
}

/// When it was loaded, and what came.
struct Extra<T>(Mutex<Option<(Instant, Option<Arc<T>>)>>);

impl<T> Default for Extra<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T: Send + Sync + 'static> Extra<T> {
    async fn get(
        &self,
        is_outdated: fn(&T) -> bool,
        load: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Option<Arc<T>> {
        let mut loaded = self.0.lock().await;
        if let Some((when, extra)) = &*loaded {
            // An old copy is only good until there is a network again.
            let good_for = if extra.as_ref().is_some_and(|extra| !is_outdated(extra)) {
                MAX_AGE
            } else {
                RETRY_AFTER
            };
            if when.elapsed() < good_for {
                return extra.clone();
            }
        }
        let extra = tokio::task::spawn_blocking(load).await;
        let extra = extra.ok().flatten().map(Arc::new);
        *loaded = Some((Instant::now(), extra.clone()));
        extra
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

/// The scores of the model an agent offers as `value` and calls `name`.
pub fn scores(scores: &Scores, value: &str, name: &str) -> Option<Value> {
    // One that is listed without scores has none, whatever its name is like.
    let by_id = scores.find(value);
    let model = by_id.or_else(|| scores.find_by_name(name))?;
    let mut known = json!({});
    if let Some(score) = model.coding_agent {
        known["coding_agent"] = json!(score);
    }
    if let Some(score) = model.intelligence {
        known["intelligence"] = json!(score);
    }
    (known != json!({})).then_some(known)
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
