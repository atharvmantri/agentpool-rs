# `model-scores`

What AI models can do and how fast they are, in Rust: the indexes of
[Artificial Analysis](https://artificialanalysis.ai), the Elo of
[Design Arena](https://www.designarena.ai) and the order by speed, all as
[OpenRouter](https://openrouter.ai) lists them. No API key is needed.

```rust
use model_scores::Client;

fn main() -> Result<(), model_scores::Error> {
    let scores = Client::new("/path/to/a/cache/folder").load()?;
    let model = scores.find("claude-opus-5-6").expect("a known model");
    println!("{}: {:?} {:?}", model.name, model.coding_agent(), model.intelligence());
    println!("All indexes: {:?}", model.indexes);
    println!("Elo by arena and category: {:?}", model.elo);
    println!("Faster than {:?} percent", model.faster_than_percent);
    Ok(())
}
```

- **Lookup**: `find("claude-opus-5-6")` and `find("openrouter/anthropic/claude-opus-5.6")` are the
  same model. `find_by_name("Opus 5.6")` takes the names people use. Only whole names count, and
  if several models fit, none is found: `gpt-6.1` is not `gpt-6.1-terra`.
- **Copy on disk**: the list (110 KB compressed) is asked for once a day, and only what is used of it
  is kept. Without a network an old copy is used.
- **Robust**: a score in a shape this version does not know is not known, all others stay.
- `Client` blocks and needs no async runtime. Without the default feature `client` the crate only
  reads JSON you have (`Scores::from_json`), and depends on nothing but `serde`.

## The values

- **Indexes** are the work of Artificial Analysis. OpenRouter asks to name them as the source wherever
  the indexes are shown to others. Each is the best a model reached with any reasoning effort, so
  small differences mean little. New indexes appear by themselves; the one for openness is left out,
  as it is no ability.
- **Elo** comes from Design Arena, where people choose the better of two results. It is only
  comparable within a category of an arena.
- **Speed** is by the tokens per second OpenRouter measured lately at its providers; elsewhere, or in
  a subscription, it can be another. OpenRouter gives the numbers only with a key, but sorts by them
  without one: `faster_than_percent` is the place in that order. The models without a measurement are
  at its end, in the order of their slugs. If there is no such end, no model has a speed.
- Most models lack some or all of these.

## License

MIT, for the code.
