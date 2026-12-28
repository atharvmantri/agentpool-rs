use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, de::IgnoredAny};

/// Someone who serves models: their maker, a cloud or a gateway.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Provider {
    /// For example `anthropic` or `openrouter`.
    pub id: String,
    /// For people.
    pub name: String,
    /// The environment variables its API key is usually in.
    #[serde(default)]
    pub env: Vec<String>,
    /// Address of its API, if it is not the one its SDK knows.
    #[serde(default)]
    pub api: Option<String>,
    /// The AI SDK package for it.
    #[serde(default)]
    pub npm: Option<String>,
    /// Its documentation.
    #[serde(default)]
    pub doc: Option<String>,
    /// Its models by their ID.
    #[serde(default, deserialize_with = "readable")]
    pub models: BTreeMap<String, Model>,
}

/// A model as one provider serves it. Limits and prices can differ between providers.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Model {
    /// What the provider calls it, for example `gpt-6-sol`.
    pub id: String,
    /// For people.
    pub name: String,
    /// What it is good for, in a sentence.
    #[serde(default)]
    pub description: Option<String>,
    /// For example `claude-opus`.
    #[serde(default)]
    pub family: Option<String>,
    /// `maker/model`, the same for all providers of a model.
    #[serde(default)]
    pub canonical_model_id: Option<String>,
    /// Takes files.
    #[serde(default)]
    pub attachment: bool,
    /// Can think before it answers.
    #[serde(default)]
    pub reasoning: bool,
    /// Can call tools.
    #[serde(default)]
    pub tool_call: bool,
    /// Can answer in a given JSON schema. `None`: not known.
    #[serde(default)]
    pub structured_output: Option<bool>,
    /// Whether the temperature can be set. `None`: not known.
    #[serde(default)]
    pub temperature: Option<bool>,
    /// The weights are public.
    #[serde(default)]
    pub open_weights: bool,
    /// What goes in and out.
    #[serde(default)]
    pub modalities: Modalities,
    /// How many tokens go in and out.
    #[serde(default)]
    pub limit: Limit,
    /// `None`: not known. Free models cost 0.
    #[serde(default)]
    pub cost: Option<Cost>,
    /// The end of its training data. All dates are `2026-12-28`, `2026-12` or `2026`.
    #[serde(default)]
    pub knowledge: Option<String>,
    /// When it came out.
    #[serde(default)]
    pub release_date: Option<String>,
    /// When it last changed.
    #[serde(default)]
    pub last_updated: Option<String>,
    /// `None`: nothing special, it can be used.
    #[serde(default)]
    pub status: Option<Status>,
}

impl Model {
    /// Whether a prompt can have content of this kind.
    pub fn takes(&self, modality: &Modality) -> bool {
        self.modalities.input.contains(modality)
    }

    /// Whether the provider is going to remove it.
    pub fn is_deprecated(&self) -> bool {
        self.status == Some(Status::Deprecated)
    }
}

/// The kinds of content a model takes and makes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Modalities {
    /// What a prompt can have.
    #[serde(default)]
    pub input: Vec<Modality>,
    /// What an answer can have.
    #[serde(default)]
    pub output: Vec<Modality>,
}

/// A kind of content.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[allow(missing_docs)]
pub enum Modality {
    Text,
    Image,
    Audio,
    Video,
    Pdf,
    /// One this version does not know.
    #[serde(untagged)]
    Other(String),
}

impl fmt::Display for Modality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Pdf => "pdf",
            Self::Other(name) => name,
        })
    }
}

/// Limits in tokens. 0: not known, or it has none (an image model, for example).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Limit {
    /// Prompt and answer together.
    #[serde(default)]
    pub context: u64,
    /// The prompt, if that has a limit of its own.
    #[serde(default)]
    pub input: Option<u64>,
    /// The answer.
    #[serde(default)]
    pub output: u64,
}

/// List prices in USD for a million tokens.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Cost {
    /// Of the prompt.
    pub input: f64,
    /// Of the answer.
    pub output: f64,
    /// Of what is read from the prompt cache.
    #[serde(default)]
    pub cache_read: Option<f64>,
    /// Of what is written to the prompt cache.
    #[serde(default)]
    pub cache_write: Option<f64>,
    /// Of audio in the prompt.
    #[serde(default)]
    pub input_audio: Option<f64>,
    /// Of audio in the answer.
    #[serde(default)]
    pub output_audio: Option<f64>,
    /// Of thinking, if it costs something else than the answer.
    #[serde(default)]
    pub reasoning: Option<f64>,
    /// Other prices from a certain size on.
    #[serde(default)]
    pub tiers: Vec<CostTier>,
}

/// The prices from a certain size on, in USD for a million tokens.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CostTier {
    /// Where these prices start.
    pub tier: Tier,
    /// Of the prompt.
    pub input: f64,
    /// Of the answer.
    pub output: f64,
    /// Of what is read from the prompt cache.
    #[serde(default)]
    pub cache_read: Option<f64>,
    /// Of what is written to the prompt cache.
    #[serde(default)]
    pub cache_write: Option<f64>,
}

/// Where a [`CostTier`] starts.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Tier {
    /// What is counted, for example `context`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The number of tokens.
    pub size: u64,
}

/// How far along a model is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[allow(missing_docs)]
pub enum Status {
    Alpha,
    Beta,
    Deprecated,
    /// One this version does not know.
    #[serde(untagged)]
    Other(String),
}

/// The entries that can be read. The catalog changes every day, and one odd model must not take
/// all others with it.
pub(crate) fn readable<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry<T> {
        Readable(T),
        Odd(IgnoredAny),
    }

    let entries = BTreeMap::<String, Entry<T>>::deserialize(deserializer)?;
    let readable = entries.into_iter().filter_map(|(id, entry)| match entry {
        Entry::Readable(entry) => Some((id, entry)),
        Entry::Odd(IgnoredAny) => None,
    });
    Ok(readable.collect())
}
