# `model-scores`

Benchmark scores of AI models in Rust: the Coding Agent Index and the Intelligence Index of
[Artificial Analysis](https://artificialanalysis.ai), as [OpenRouter](https://openrouter.ai) lists
them. No API key is needed.

```rust
use model_scores::Client;

fn main() -> Result<(), model_scores::Error> {
    let scores = Client::new("/path/to/a/cache/folder").load()?;
    let model = scores.find("claude-opus-5-6").expect("a known model");
    println!("{}: {:?} {:?}", model.name, model.coding_agent, model.intelligence);
    Ok(())
}
```

- **Lookup**: `find("claude-opus-5-6")` and `find("openrouter/anthropic/claude-opus-5.6")` are the
  same model. `find_by_name("Opus 5.6")` takes the names people use. Only whole names count, and
  if several models fit, none is found: `gpt-6.1` is not `gpt-6.1-terra`.
- **Copy on disk**: the list (90 KB compressed) is asked for once a day, and only names and scores
  are kept. Without a network an old copy is used.
- **Robust**: a score in a shape this version does not know is not known, all others stay.
- `Client` blocks and needs no async runtime. Without the default feature `client` the crate only
  reads JSON you have (`Scores::from_json`), and depends on nothing but `serde`.

## The scores

- They are the work of Artificial Analysis. OpenRouter asks to name them as the source wherever the
  scores are shown to others.
- Small differences mean little: the list does not tell with which reasoning effort a model was
  measured.
- Most models have none, or only one of the two.

## License

MIT, for the code.
