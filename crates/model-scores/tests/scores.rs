use model_scores::{Model, Scores};

const JSON: &str = include_str!("models.json");

fn scores() -> Scores {
    Scores::from_json(JSON.as_bytes()).unwrap()
}

fn id(model: Option<&Model>) -> Option<&str> {
    model.map(|model| model.id.as_str())
}

#[test]
fn reads_the_two_main_scores() {
    let scores = scores();
    let known = |id: &str| {
        let model = scores.find(id).unwrap();
        (model.coding_agent(), model.intelligence())
    };
    assert_eq!(known("anthropic/claude-opus-5.6"), (Some(60.0), Some(65.0)));
    assert_eq!(known("openai/gpt-6.1-sol"), (Some(52.0), None));
    assert_eq!(known("moonshotai/kimi-k3.2-flash"), (None, Some(44.0)));
    assert_eq!(known("one/twin-1"), (None, Some(1.5)));
    // It is listed, but nobody measured it.
    assert_eq!(known("anthropic/claude-opus-5"), (None, None));
}

#[test]
fn reads_all_that_tells_of_abilities() {
    let scores = scores();
    let opus = scores.find("anthropic/claude-opus-5.6").unwrap();
    // The retired indexes are `null`, and openness is no ability.
    let indexes = [
        ("coding_agent", 60.0),
        ("economics", 69.0),
        ("engineering", 70.0),
        ("finance_and_accounting", 70.0),
        ("healthcare_and_medical", 70.0),
        ("intelligence", 65.0),
        ("legal", 69.0),
        ("strategy_and_ops", 74.0),
    ];
    let known = opus.indexes.iter().map(|(name, score)| (&**name, *score));
    assert!(known.eq(indexes), "{opus:?}");
    assert_eq!(opus.elo["models"]["3d"], 1521.0);
    assert_eq!(opus.faster_than_percent, None);
    let older = scores.find("anthropic/claude-opus-5.5").unwrap();
    assert_eq!(older.elo["models"]["3d"], 1422.0);
    assert_eq!(older.elo["agents"]["androidnative"], 1370.0);
}

#[test]
fn what_it_does_not_know_does_not_hurt() {
    let scores = scores();
    let odd = scores.find("odd/scores").unwrap();
    assert_eq!((odd.coding_agent(), odd.intelligence()), (Some(7.0), None));
    let elo = odd
        .elo
        .iter()
        .map(|(arena, elo)| (arena.as_str(), elo["smell"]));
    assert!(elo.eq([("new", 1200.5)]), "{odd:?}");
    assert!(scores.find("odd/benchmarks").is_some());
    for no_list in ["[]", "{}", r#"{"data":[]}"#, r#"{"data":[1]}"#, "<html>"] {
        assert!(Scores::from_json(no_list.as_bytes()).is_err(), "{no_list}");
    }
}

#[test]
fn an_id_can_be_written_in_several_ways() {
    let scores = scores();
    let opus = Some("anthropic/claude-opus-5.6");
    for way in [
        "claude-opus-5-6",
        "claude-opus-5.6",
        "anthropic/claude-opus-5-6",
        "openrouter/anthropic/claude-opus-5.6",
        "gateway/Claude-Opus-5.6",
    ] {
        assert_eq!(id(scores.find(way)), opus, "{way}");
    }
    assert_eq!(id(scores.find("GLM-5.3:tee")), Some("z-ai/glm-5.3:tee"));
}

#[test]
fn an_id_is_never_a_part_of_another() {
    let scores = scores();
    let terra = Some("openai/gpt-6.1-terra");
    assert_eq!(id(scores.find("gpt-6.1-terra")), terra);
    let pro = scores.find("gpt-6.1-terra-pro").unwrap();
    assert!(pro.indexes.is_empty() && pro.elo.is_empty());
    for other in [
        "gpt-6.1",
        "gpt-6.1-terra-healthcare",
        "gpt-6.1-terra-20261026",
        "gpt-6.1-terra/high",
        "gpt-6.1-terra:8b",
        "claude-opus-5-6[1m]",
        "terra",
        "openai/",
        "",
    ] {
        assert_eq!(id(scores.find(other)), None, "{other}");
    }
}

#[test]
fn of_two_makers_the_id_has_to_say_which() {
    let scores = scores();
    assert_eq!(id(scores.find("twin-1")), None);
    assert_eq!(id(scores.find("three/twin-1")), None);
    assert_eq!(id(scores.find("gateway/two/twin-1")), Some("two/twin-1"));
    assert_eq!(id(scores.find_by_name("Twin 1")), None);
    assert_eq!(id(scores.find_by_name("Two: Twin 1")), Some("two/twin-1"));
}

#[test]
fn a_name_without_part_of_its_version_is_another_model() {
    let list = br#"{"data": [
        {"id": "google/gemini-1.5-flash-8b", "name": "Google: Gemini 1.5 Flash 8B"},
        {"id": "deepseek/r1-distill-qwen-32b", "name": "DeepSeek: R1 Distill Qwen 32B"}
    ]}"#;
    let scores = Scores::from_json(list).unwrap();
    for other in ["Flash 8B", "Qwen 32B", "Distill Qwen 32B"] {
        assert_eq!(id(scores.find_by_name(other)), None, "{other}");
    }
}

#[test]
fn a_name_with_a_version_can_lack_its_first_word() {
    let scores = scores();
    let named = |name: &str| id(scores.find_by_name(name));
    assert_eq!(named("Opus 5.6"), Some("anthropic/claude-opus-5.6"));
    assert_eq!(named("Claude Opus 5.6"), Some("anthropic/claude-opus-5.6"));
    assert_eq!(
        named("Anthropic: Claude Opus 5.6"),
        Some("anthropic/claude-opus-5.6")
    );
    assert_eq!(named("GPT-6.1 Terra"), Some("openai/gpt-6.1-terra"));
    assert_eq!(
        named("Mistral Large 4"),
        Some("mistralai/mistral-large-4-0")
    );
    // This one has no scores: it must not become Opus 5.5 or 5.6.
    assert_eq!(named("Opus 5"), Some("anthropic/claude-opus-5"));
    for other in [
        "pus 5.6",
        "5.6",
        // Only GPT-5.6 Sol ends like this here.
        "6 Sol",
        // Only one name here ends with it, but it says too little.
        "Flash",
        "Opus",
        "Opus 5.6 (1M context)",
        "",
    ] {
        assert_eq!(named(other), None, "{other}");
    }
}

/// A list in this order, and behind it `without` models that have no measurement.
fn sorted(ids: &[&str], without: usize) -> Scores {
    let ids = ids.iter().map(|id| (*id).to_owned());
    // By the slug alone, the first of these two would come second.
    let without = (0..without).map(|n| match n {
        0 => "none/model-mini:batch".to_owned(),
        1 => "none/model:batch".to_owned(),
        n => format!("none/other-{n:03}"),
    });
    let entry = |id: String| {
        let slug = id.split(':').next().unwrap_or_default();
        format!(r#"{{"id": "{id}", "canonical_slug": "{slug}"}}"#)
    };
    let list: Vec<String> = ids.chain(without).map(entry).collect();
    Scores::from_json(format!(r#"{{"data": [{}]}}"#, list.join(",")).as_bytes()).unwrap()
}

const BY_SPEED: [&str; 7] = [
    "z-ai/glm-5.3:tee",
    "openai/gpt-6.3-astra",
    "~anthropic/claude-opus-latest",
    "z-ai/glm-5.3",
    "openai/gpt-5.6-sol",
    "anthropic/claude-opus-5.6",
    "anthropic/claude-opus-5",
];

#[test]
fn the_order_tells_who_is_faster() {
    let scores = sorted(&BY_SPEED, 20);
    let speeds = scores.models().filter_map(|model| {
        let percent = model.faster_than_percent?;
        Some((model.id.as_str(), percent))
    });
    // The variant and the alias do not count, and the slowest looks like the first of those
    // without a measurement.
    assert!(speeds.eq([
        ("openai/gpt-6.3-astra", 100),
        ("z-ai/glm-5.3", 66),
        ("openai/gpt-5.6-sol", 33),
        ("anthropic/claude-opus-5.6", 0),
    ]));
}

#[test]
fn an_order_that_does_not_tell_who_was_measured_is_none() {
    for (ids, without) in [(&BY_SPEED[..], 0), (&BY_SPEED[..], 9), (&[], 30)] {
        let scores = sorted(ids, without);
        assert!(scores.models().all(|m| m.faster_than_percent.is_none()));
    }
}
