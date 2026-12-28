//! What AI models can do, and how fast they are: the indexes of
//! [Artificial Analysis](https://artificialanalysis.ai), the Elo of
//! [Design Arena](https://www.designarena.ai) and the order by speed, all as
//! [OpenRouter](https://openrouter.ai) lists them.
//!
//! ```no_run
//! let scores = model_scores::Client::new("/tmp/my-app").load()?;
//! let model = scores.find("claude-opus-5-6").expect("a known model");
//! println!("{}: {:?}", model.name, model.coding_agent());
//! # Ok::<(), model_scores::Error>(())
//! ```
//!
//! Who shows the indexes to others has to name Artificial Analysis as their source.
//!
//! [`Client`] blocks: call it with `spawn_blocking` or the like in async code. Without the default
//! feature `client` the crate only reads lists you have ([`Scores::from_json`]).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "client")]
mod client;
mod scores;

#[cfg(feature = "client")]
pub use client::{Client, Error, URL};
pub use scores::{Model, Scores};
