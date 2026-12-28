use serde::Deserialize;
use serde::de::Error as _;
use serde_json::Value;

/// A model in OpenRouter's list, also if it has no scores.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Model {
    /// What OpenRouter calls it, for example `anthropic/claude-opus-5.6`.
    pub id: String,
    /// For people, for example `Anthropic: Claude Opus 5.6`.
    pub name: String,
    /// The Coding Agent Index: how well it does the work of a coding agent. `None`: not known.
    pub coding_agent: Option<f64>,
    /// The Intelligence Index, over many kinds of tasks. `None`: not known.
    pub intelligence: Option<f64>,
}

/// The models OpenRouter lists, with the scores they have.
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
    pub fn from_json(json: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct List {
            data: Vec<Value>,
        }

        let List { data } = serde_json::from_slice(json)?;
        let models: Vec<Entry> = data.iter().filter_map(read).collect();
        if models.is_empty() {
            return Err(serde_json::Error::custom("no models"));
        }
        Ok(Self {
            models,
            outdated: false,
        })
    }

    /// What this crate reads of the list, in the same shape.
    #[cfg(feature = "client")]
    pub(crate) fn to_json(&self) -> String {
        let model = |model: &Model| {
            serde_json::json!({
                "id": model.id, "name": model.name, "benchmarks": { "artificial_analysis": {
                    "coding_agent_index": model.coding_agent,
                    "intelligence_index": model.intelligence,
                } },
            })
        };
        let data: Vec<Value> = self.models().map(model).collect();
        serde_json::json!({ "data": data }).to_string()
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

fn read(entry: &Value) -> Option<Entry> {
    let id = entry["id"].as_str().filter(|id| !last(id).is_empty())?;
    let name = entry["name"].as_str().unwrap_or_default();
    // An index into what is not there is `null`.
    let scores = &entry["benchmarks"]["artificial_analysis"];
    let without_maker = name.split_once(": ").map_or(name, |(_, name)| name);
    Some(Entry {
        id: comparable(id),
        name: comparable(without_maker),
        model: Model {
            id: id.to_owned(),
            name: name.to_owned(),
            coding_agent: scores["coding_agent_index"].as_f64(),
            intelligence: scores["intelligence_index"].as_f64(),
        },
    })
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
