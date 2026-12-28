//! The [models.dev](https://models.dev) catalog: which AI models there are, what they take, how
//! much context they have and what they cost, for each provider that serves them.
//!
//! ```no_run
//! use models_dev::{Client, Modality};
//!
//! let catalog = Client::new("/tmp/my-app").load()?;
//! let model = catalog.find("gemini-4-neon").expect("a known model");
//! println!("{}: {} tokens", model.name, model.limit.context);
//! assert!(model.takes(&Modality::Video));
//! # Ok::<(), models_dev::Error>(())
//! ```
//!
//! [`Client`] blocks: call it with `spawn_blocking` or the like in async code. Without the default
//! feature `client` the crate only reads catalogs you have ([`Catalog::from_json`]).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod catalog;
#[cfg(feature = "client")]
mod client;
mod model;

pub use catalog::Catalog;
#[cfg(feature = "client")]
pub use client::{Client, Error, URL};
pub use model::{Cost, CostTier, Limit, Modalities, Modality, Model, Provider, Status, Tier};
