use models_dev::{Catalog, Modality, Status};

const JSON: &str = include_str!("catalog.json");

fn catalog() -> Catalog {
    Catalog::from_json(JSON.as_bytes()).unwrap()
}

#[test]
fn reads_a_model() {
    let catalog = catalog();
    let model = catalog.model("google", "gemini-4-neon").unwrap();
    assert_eq!(model.name, "Gemini 4 Neon");
    assert_eq!(
        (model.limit.context, model.limit.output),
        (1_048_576, 65_536)
    );
    assert!(model.takes(&Modality::Video) && !model.is_deprecated());
    let cost = model.cost.as_ref().unwrap();
    assert_eq!(
        (cost.input, cost.output, cost.input_audio),
        (3.0, 15.0, Some(3.0))
    );

    let tier = &catalog
        .find("gpt-6-sol")
        .unwrap()
        .cost
        .as_ref()
        .unwrap()
        .tiers[0];
    assert_eq!((tier.tier.size, tier.input), (272_000, 4.0));
}

#[test]
fn what_it_does_not_know_does_not_hurt() {
    let catalog = catalog();
    // One model there has no name, one provider is a text.
    let odd = catalog.provider("odd").unwrap();
    let ids: Vec<_> = odd.models.keys().collect();
    assert_eq!(ids, ["new"]);
    let new = &odd.models["new"];
    assert_eq!(new.modalities.input[1], Modality::Other("smell".into()));
    assert_eq!(new.status, Some(Status::Other("retired".into())));
    assert!(catalog.provider("broken").is_none());
    assert!(Catalog::from_json(b"[]").is_err());
}

#[test]
fn an_id_alone_is_the_makers_model() {
    let catalog = catalog();
    let price = |id: &str| catalog.find(id).unwrap().cost.as_ref().unwrap().input;
    assert_eq!(price("claude-opus-5-5"), 4.0);
    assert_eq!(price("anthropic/claude-opus-5-5"), 4.0);
    assert_eq!(price("gateway/anthropic/claude-opus-5-5"), 4.4);
    // Nobody makes these.
    assert!(catalog.find("anthropic/claude-opus-5-5@gateway").is_none());
    assert!(catalog.find("new").is_none());
}

#[test]
fn a_name_can_lack_its_first_words() {
    let catalog = catalog();
    let id = |name: &str| catalog.find_by_name(name).map(|model| model.id.as_str());
    assert_eq!(id("Opus 5.5"), Some("claude-opus-5-5"));
    assert_eq!(id("Claude Opus 5.5"), Some("claude-opus-5-5"));
    // Half a word, two models, and nothing.
    assert_eq!(id("pus 5.5"), None);
    assert_eq!(id("Latest"), None);
    assert_eq!(id(""), None);
}
