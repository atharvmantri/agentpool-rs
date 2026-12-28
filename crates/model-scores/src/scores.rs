use std::collections::BTreeMap;

use serde::de::Error as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A model in OpenRouter's list, also if nothing else is known of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Model {
    /// What OpenRouter calls it, for example `anthropic/claude-opus-5.6`.
    pub id: String,
    /// For people, for example `Anthropic: Claude Opus 5.6`.
    pub name: String,
    /// The indexes of Artificial Analysis by their names, for example `legal`: all but the one for
    /// openness, which is no ability. Each is the best the model reached with any effort.
    pub indexes: BTreeMap<String, f64>,
    /// Elo in Design Arena, where people choose the better of two results: by arena (`models` or
    /// `agents`) and category, for example `website`. Only comparable within a category.
    pub elo: BTreeMap<String, BTreeMap<String, f64>>,
    /// How many percent of the other models OpenRouter's providers serve with fewer tokens per
    /// second. `None`: not measured, or a variant (`:free`).
    pub faster_than_percent: Option<u8>,
}

impl Model {
    /// The Coding Agent Index: how well it does the work of a coding agent.
    pub fn coding_agent(&self) -> Option<f64> {
        self.indexes.get("coding_agent").copied()
    }

    /// The Intelligence Index, over many kinds of tasks.
    pub fn intelligence(&self) -> Option<f64> {
        self.indexes.get("intelligence").copied()
    }
}

/// The models OpenRouter lists, with what is known of them.
#[derive(Debug, Clone, Default)]
pub struct Scores {
    models: Vec<Entry>,
    pub(crate) outdated: bool,
}

#[derive(Debug, Clone)]
struct Entry {
    model: Model,
    /// ID and name in the form in which they are compared.
    id: String,
    name: String,
}

impl Scores {
    /// Read `https://openrouter.ai/api/v1/models`. What has no ID is left out, and a score in a
    /// shape this version does not know is not known. A list without any model is an error.
    ///
    /// The speeds come from the order of the list, if it is sorted by them
    /// (`?sort=throughput-high-to-low`). Models without a measurement are then at its end, in the
    /// order of their slugs. A list without such an end is in another order, or does not tell who
    /// was measured: no model gets a speed.
    pub fn from_json(json: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct List {
            data: Vec<Value>,
        }

        let List { data } = serde_json::from_slice(json)?;
        let (mut models, slugs): (Vec<Model>, Vec<String>) =
            data.iter().filter_map(read_model).unzip();
        if models.is_empty() {
            return Err(serde_json::Error::custom("no models"));
        }
        set_speeds(&mut models, &slugs);
        Ok(Self::new(models))
    }

    pub(crate) fn new(models: Vec<Model>) -> Self {
        let entry = |model: Model| {
            let name = model.name.split_once(": ").map_or(&*model.name, |(_, n)| n);
            Entry {
                id: comparable(&model.id),
                name: comparable(name),
                model,
            }
        };
        Self {
            models: models.into_iter().map(entry).collect(),
            outdated: false,
        }
    }

    /// Whether this is an old copy, because the server could not be asked for a newer one.
    pub fn is_outdated(&self) -> bool {
        self.outdated
    }

    /// Every model, also those without scores.
    pub fn models(&self) -> impl Iterator<Item = &Model> {
        self.models.iter().map(|entry| &entry.model)
    }

    /// The model called `id`, by anyone: `claude-opus-5-6` and
    /// `openrouter/anthropic/claude-opus-5.6` are `anthropic/claude-opus-5.6`. Only the whole
    /// name counts, and none is found if several makers have a model of that name.
    pub fn find(&self, id: &str) -> Option<&Model> {
        let id = comparable(id);
        let with_maker = self.only(|entry| {
            let before = id.strip_suffix(&entry.id);
            before.is_some_and(|before| before.is_empty() || before.ends_with('/'))
        });
        with_maker.or_else(|| self.only(|entry| last(&entry.id) == last(&id)))
    }

    /// The model people call `name`, with or without its maker ("Anthropic: Claude Opus 5.6"). The
    /// first word can be missing if the rest has a version: "Opus 5.6" is "Claude Opus 5.6", but
    /// "Opus" is none. None is found if the name fits several.
    pub fn find_by_name(&self, name: &str) -> Option<&Model> {
        let name = comparable(name);
        // The variants of a model (`:batch`) have its name too.
        let named = |entry: &Entry| !entry.id.contains(':') && !entry.name.is_empty();
        let whole = self.only(|entry| {
            named(entry) && (entry.name == name || comparable(&entry.model.name) == name)
        });
        // Without words, half a version would do: "6 Sol" is also the end of "GPT-5.6 Sol".
        let has_version = name.contains(|c: char| c.is_ascii_digit());
        let has_words = name.starts_with(char::is_alphabetic);
        if whole.is_some() || !has_version || !has_words {
            return whole;
        }
        self.only(|entry| {
            let before = entry.name.strip_suffix(&name);
            named(entry) && before.is_some_and(is_only_a_family)
        })
    }

    /// The one that `fits`; none if several do.
    fn only(&self, fits: impl Fn(&Entry) -> bool) -> Option<&Model> {
        let mut found = self.models.iter().filter(|entry| fits(entry));
        let first = found.next()?;
        found.next().is_none().then_some(&first.model)
    }
}

/// A model, and its slug with the variant: what the list is sorted by where nothing else counts.
fn read_model(entry: &Value) -> Option<(Model, String)> {
    let id = entry["id"].as_str().filter(|id| !last(id).is_empty())?;
    // An index into what is not there is `null`.
    let benchmarks = &entry["benchmarks"];
    let indexes = benchmarks["artificial_analysis"].as_object();
    let indexes = indexes.into_iter().flatten().filter_map(|(name, score)| {
        let name = name.strip_suffix("_index").filter(|n| *n != "openness")?;
        Some((name.to_owned(), score.as_f64()?))
    });
    let mut elo = BTreeMap::<_, BTreeMap<_, _>>::new();
    for result in benchmarks["design_arena"].as_array().into_iter().flatten() {
        let text = |key: &str| result[key].as_str().map(str::to_owned);
        if let (Some(arena), Some(category)) = (text("arena"), text("category"))
            && let Some(score) = result["elo"].as_f64()
        {
            elo.entry(arena).or_default().insert(category, score);
        }
    }
    let (base, variant) = id.split_at(id.find(':').unwrap_or(id.len()));
    let slug = entry["canonical_slug"].as_str().unwrap_or(base);
    let model = Model {
        id: id.to_owned(),
        name: entry["name"].as_str().unwrap_or_default().to_owned(),
        indexes: indexes.collect(),
        elo,
        faster_than_percent: None,
    };
    Some((model, format!("{slug}{variant}")))
}

/// Models without a measurement are the end of the list that is in the order of the `slugs`.
fn set_speeds(models: &mut [Model], slugs: &[String]) {
    /// By chance, fewer than ten follow each other like this.
    const MIN_WITHOUT: usize = 20;

    let pairs = slugs.windows(2).rev();
    let without = 1 + pairs.take_while(|pair| pair[0] <= pair[1]).count();
    if without < MIN_WITHOUT {
        return;
    }
    let measured = models.iter_mut().rev().skip(without);
    // `~maker/model-latest` is another model of the list once more.
    let measured = measured.filter(|model| !model.id.contains(':') && !model.id.starts_with('~'));
    let measured: Vec<&mut Model> = measured.collect();
    let others = measured.len().saturating_sub(1).max(1);
    for (slower, model) in measured.into_iter().enumerate() {
        model.faster_than_percent = u8::try_from(slower * 100 / others).ok();
    }
}

/// What people leave out: `claude-` says nothing that "Opus 5.6" does not. But "Flash 8B" is not
/// `gemini-1-5-flash-8b`, and "Qwen 32B" not `r1-distill-qwen-32b`.
fn is_only_a_family(before: &str) -> bool {
    let word = before.strip_suffix('-');
    before.is_empty() || word.is_some_and(|word| word.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Some write `5.6`, others `5-6`; some `GPT-6 Sol`, others `gpt 6 sol`.
fn comparable(text: &str) -> String {
    let letters = text.trim().chars().map(|letter| match letter {
        '.' | '_' | ' ' => '-',
        letter => letter.to_ascii_lowercase(),
    });
    letters.collect()
}

/// An ID without its maker and who serves it.
fn last(id: &str) -> &str {
    id.rsplit_once('/').map_or(id, |(_, last)| last)
}
