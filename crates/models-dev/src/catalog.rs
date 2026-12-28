use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

use crate::model::{Model, Provider, readable};

/// All models of all providers.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    providers: BTreeMap<String, Provider>,
    /// The provider that is the maker of a model, by the model's ID.
    makers: HashMap<String, String>,
    pub(crate) outdated: bool,
}

impl Catalog {
    /// Read `https://models.dev/api.json`. Models and providers in a shape this version does not
    /// know are left out.
    pub fn from_json(json: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Providers(#[serde(deserialize_with = "readable")] BTreeMap<String, Provider>);

        let Providers(providers) = serde_json::from_slice(json)?;
        let mut makers = HashMap::new();
        for (provider, id, model) in all(&providers) {
            let canonical = model.canonical_model_id.as_deref();
            if canonical.and_then(|c| c.split_once('/')) == Some((provider, id)) {
                makers.insert(id.to_owned(), provider.to_owned());
            }
        }
        Ok(Self {
            providers,
            makers,
            outdated: false,
        })
    }

    /// Whether this is an old copy, because the server could not be asked for a newer one.
    pub fn is_outdated(&self) -> bool {
        self.outdated
    }

    /// The providers, in the order of their IDs.
    pub fn providers(&self) -> impl Iterator<Item = &Provider> {
        self.providers.values()
    }

    /// A provider by its ID.
    pub fn provider(&self, id: &str) -> Option<&Provider> {
        self.providers.get(id)
    }

    /// A model as `provider` serves it.
    pub fn model(&self, provider: &str, id: &str) -> Option<&Model> {
        self.provider(provider)?.models.get(id)
    }

    /// Every model of every provider.
    pub fn models(&self) -> impl Iterator<Item = (&Provider, &Model)> {
        let providers = self.providers.values();
        providers.flat_map(|provider| provider.models.values().map(move |model| (provider, model)))
    }

    /// The model called `id`: `provider/model`, or only `model`, which is then the one of its
    /// maker, not of someone who resells it.
    pub fn find(&self, id: &str) -> Option<&Model> {
        // A model's ID can have slashes too, at gateways.
        let of_provider = id.split_once('/').and_then(|(p, id)| self.model(p, id));
        of_provider.or_else(|| self.model(self.makers.get(id)?, id))
    }

    /// The model people call `name`, which can lack the first words: "Opus 5.5" is "Claude Opus
    /// 5.5". Only its maker's, and none if the name fits several.
    pub fn find_by_name(&self, name: &str) -> Option<&Model> {
        let name = name.trim();
        let mut found = self.makers.iter().filter_map(|(id, provider)| {
            let model = self.model(provider, id)?;
            let before = model.name.strip_suffix(name)?;
            (!name.is_empty() && (before.is_empty() || before.ends_with(' '))).then_some(model)
        });
        found.next().filter(|_| found.next().is_none())
    }
}

fn all(providers: &BTreeMap<String, Provider>) -> impl Iterator<Item = (&str, &str, &Model)> {
    providers.iter().flat_map(|(provider, entry)| {
        let models = entry.models.iter();
        models.map(move |(id, model)| (provider.as_str(), id.as_str(), model))
    })
}
