# `models-dev`

The [models.dev](https://models.dev) catalog in Rust: which AI models there are, what they take
(text, images, audio, video, PDF), how much context they have and what they cost, for each provider.

```rust
use models_dev::{Client, Modality};

fn main() -> Result<(), models_dev::Error> {
    let catalog = Client::new("/path/to/a/cache/folder").load()?;
    let model = catalog.find("gemini-4-neon").expect("a known model");
    println!("{}: {} tokens", model.name, model.limit.context);
    println!("sees videos: {}", model.takes(&Modality::Video));

    // All that see videos and call tools, of all providers
    for (provider, model) in catalog.models() {
        if model.takes(&Modality::Video) && model.tool_call {
            println!("{}/{}", provider.id, model.id);
        }
    }
    Ok(())
}
```

- **Lookup**: `find("gpt-6-sol")` is the entry of the model's maker, `find("openrouter/openai/gpt-6-sol")`
  that of a provider. `find_by_name("Opus 5.5")` takes the names people use.
- **Copy on disk**: the catalog (8 MB) is asked for once a day and only sent if it has changed.
  Without a network an old copy is used.
- **Robust**: a model in a shape this version does not know is left out, all others stay.
- `Client` blocks and needs no async runtime. Without the default feature `client` the crate only
  reads JSON you have (`Catalog::from_json`), and depends on nothing but `serde`.

Prices are the list prices of the APIs, in USD for a million tokens.

## License

MIT
