//! jq filters on JSON, with [jaq](https://github.com/01mf02/jaq) as a library.
//!
//! The way to stop a filter is that of tracestore (`src/jq`), which can't be used here as it brings
//! SQLite: jaq asks for its data at every step, [`Guard`] looks at the time there and leaves the
//! filter by unwinding. So this needs `panic = "unwind"`. A filter has a thread of its own with a
//! large stack, whose depth is watched too: running out of it would end the process.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::{Duration, Instant};

use jaq_core::compile::Undefined;
use jaq_core::data::HasLut;
use jaq_core::load::{self, Arena, File, Loader};
use jaq_core::{Compiler, Ctx, DataT, Lut, Vars, native, unwrap_valr};
use jaq_json::{Num, Val};
use serde::Deserialize as _;
use serde_json::{Map, Value};

const STACK: usize = 64 << 20;
/// How much of it a filter can use; the rest is for what goes on between two looks at it.
const STACK_USED: usize = 48 << 20;
/// How many steps a filter makes between two looks at the time.
const STEPS: u32 = 1024;
/// A longer filter could need more stack to be compiled than this: 16 KB for each level, of which
/// there can be one with every byte.
const LONGEST: usize = 1 << 14;
const STACK_TO_COMPILE: usize = LONGEST << 14;
/// More levels than a JSON parser takes.
const DEPTH: usize = 128;
/// Of an error, which can have a whole message in it.
const ERROR_CHARS: usize = 400;

/// They would print, end the process, or show the environment variables of the program.
const LEFT_OUT: [&str; 7] = [
    "debug",
    "debug_empty",
    "stderr",
    "stderr_empty",
    "halt",
    "halt_error",
    "env",
];

/// A compiled jq filter. It can be used by many threads at once.
///
/// It has what jaq has, which is nearly all of jq 1.8, but for `env`, `$ENV`, `input`, `debug`,
/// `stderr`, `halt`, `halt_error` and modules.
pub struct Filter(jaq_core::Filter<Kind>);

/// An input that is used by several filters. It stays in its thread.
pub struct Input(Val);

impl Input {
    pub fn new(value: &Value) -> Self {
        // It is valid JSON, and that is all it takes.
        Self(Val::deserialize(value).unwrap_or_default())
    }
}

impl Filter {
    /// # Errors
    /// If it isn't a filter, or uses something that isn't there: with the place.
    pub fn new(code: &str) -> Result<Self, String> {
        if code.len() > LONGEST {
            return Err(format!("it has more than {LONGEST} bytes"));
        }
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().stack_size(STACK_TO_COMPILE);
            let thread = thread.spawn_scoped(scope, || compile(code));
            let compiled = thread.map_err(|error| error.to_string())?.join();
            compiled.unwrap_or_else(|_| Err("jq failed".into()))
        })
        .map(Self)
    }

    /// The first output for `input`, if there is one. Only to be used [`on_big_stack`].
    ///
    /// # Errors
    /// Of the filter, or if it takes longer than `limit`. The text can have parts of the input.
    pub fn first(&self, input: &Input, limit: Duration) -> Result<Option<Value>, String> {
        let guard = Guard {
            until: Instant::now() + limit,
            steps: Cell::new(0),
            base: here(),
        };
        let run = || {
            let data = Data {
                lut: &self.0.lut,
                guard: &guard,
            };
            let context = Ctx::<Kind>::new(data, Vars::new([]));
            let mut outputs = self.0.id.run((context, input.0.clone())).map(unwrap_valr);
            match outputs.next() {
                Some(Ok(output)) => json(&output, 0).map(Some),
                Some(Err(error)) => Err(shortened(error)),
                None => Ok(None),
            }
        };
        catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|cause| {
            Err(match cause.downcast_ref::<Interrupted>() {
                Some(Interrupted::TooLong) => format!("it took longer than {limit:?}"),
                Some(Interrupted::TooDeep) => "it calls itself or nests too deep".into(),
                None => "jq failed".into(),
            })
        })
    }
}

/// Do `work` with filters in a thread of its own. `None` if there can't be one, or it has panicked.
pub async fn on_big_stack<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = async_channel::bounded(1);
    let thread = std::thread::Builder::new().name("hooks".into());
    let thread = thread.stack_size(STACK).spawn(move || {
        let _ = tx.try_send(work());
    });
    if let Err(error) = thread {
        tracing::warn!("No thread for the filters of the hooks: {error}");
    }
    rx.recv().await.ok()
}

/// As JSON. What only jq has is made JSON: bytes a text, a key that isn't a text one, and null what
/// isn't a number or is more than a float can be.
fn json(value: &Val, depth: usize) -> Result<Value, String> {
    if depth > DEPTH {
        return Err(format!("its output has more than {DEPTH} levels"));
    }
    Ok(match value {
        Val::Null => Value::Null,
        Val::Bool(value) => Value::Bool(*value),
        Val::Num(Num::Int(number)) => (*number).into(),
        Val::Num(Num::Float(number)) => (*number).into(),
        Val::Num(number) => serde_json::from_str(&number.to_string()).unwrap_or_default(),
        Val::TStr(text) | Val::BStr(text) => String::from_utf8_lossy(text).into(),
        Val::Arr(items) => {
            let items = items.iter().map(|item| json(item, depth + 1));
            Value::Array(items.collect::<Result<_, _>>()?)
        }
        Val::Obj(fields) => {
            let fields = fields.iter().map(|(key, item)| {
                let key = match key {
                    Val::TStr(text) | Val::BStr(text) => String::from_utf8_lossy(text).into(),
                    other => json(other, depth + 1)?.to_string(),
                };
                Ok((key, json(item, depth + 1)?))
            });
            Value::Object(fields.collect::<Result<Map<_, _>, String>>()?)
        }
    })
}

/// An error with the values in it cut off.
fn shortened(error: jaq_json::Error) -> String {
    let mut text = match error.into_val() {
        // As jq shows `error("...")`
        Val::TStr(text) => String::from_utf8_lossy(&text).into_owned(),
        other => other.to_string(),
    };
    if let Some((end, _)) = text.char_indices().nth(ERROR_CHARS) {
        text.truncate(end);
        text.push_str("...");
    }
    text
}

/// What jaq hands through a run.
struct Kind;

#[derive(Clone, Copy)]
struct Data<'a> {
    lut: &'a Lut<Kind>,
    guard: &'a Guard,
}

impl DataT for Kind {
    type V<'a> = Val;
    type Data<'a> = Data<'a>;
}

impl<'a> HasLut<'a, Kind> for Data<'a> {
    fn lut(&self) -> &'a Lut<Kind> {
        self.guard.check();
        self.lut
    }
}

/// Ends a filter that takes too long or calls itself too often.
struct Guard {
    until: Instant,
    steps: Cell<u32>,
    /// Where the stack was at the start.
    base: usize,
}

enum Interrupted {
    TooLong,
    TooDeep,
}

impl Guard {
    fn check(&self) {
        // Not a panic: that would be printed
        if self.base.abs_diff(here()) > STACK_USED {
            resume_unwind(Box::new(Interrupted::TooDeep));
        }
        let steps = self.steps.get().wrapping_add(1);
        self.steps.set(steps);
        if steps.is_multiple_of(STEPS) && Instant::now() > self.until {
            resume_unwind(Box::new(Interrupted::TooLong));
        }
    }
}

/// About where the stack is.
#[inline(never)]
fn here() -> usize {
    let local = 0_u8;
    std::ptr::from_ref(std::hint::black_box(&local)).addr()
}

fn compile(code: &str) -> Result<jaq_core::Filter<Kind>, String> {
    let there = |name: &str| !LEFT_OUT.contains(&name);
    let defs = jaq_core::defs()
        .chain(jaq_std::defs())
        .chain(jaq_json::defs())
        .filter(|def| there(def.name));
    let funs = jaq_core::funs::<Kind>()
        .chain(jaq_std::funs())
        .chain(jaq_json::funs())
        .filter(|fun| there(fun.0) && fun.0 != "range")
        .chain([range()]);
    let arena = Arena::default();
    let file = File { code, path: () };
    let modules = Loader::new(defs).load(&arena, file).map_err(|errors| {
        let places = errors.into_iter().flat_map(|(_, error)| match error {
            load::Error::Io(errors) => {
                let place = |(path, error): (&str, String)| describe(code, path, &error);
                errors.into_iter().map(place).collect::<Vec<_>>()
            }
            load::Error::Lex(errors) => {
                let place = |(expected, found): (load::lex::Expect<&str>, &str)| {
                    describe(code, found, &format!("expected {}", expected.as_str()))
                };
                errors.into_iter().map(place).collect()
            }
            load::Error::Parse(errors) => {
                let place = |(expected, found): (load::parse::Expect<&str>, &str)| {
                    describe(code, found, &format!("expected {}", expected.as_str()))
                };
                errors.into_iter().map(place).collect()
            }
        });
        places.collect::<Vec<_>>().join("; ")
    })?;
    let compiled = Compiler::default().with_funs(funs).compile(modules);
    compiled.map_err(|errors| {
        let undefined = errors.into_iter().flat_map(|(_, errors)| errors);
        let places = undefined.map(|(name, kind)| {
            let count = match kind {
                Undefined::Filter(count) => format!("/{count}"),
                _ => String::new(),
            };
            let message = format!("there is no {} {name}{count}", kind.as_str());
            describe(code, name, &message)
        });
        places.collect::<Vec<_>>().join("; ")
    })
}

/// A message with the line and column of `part`, which is a piece of `code`.
fn describe(code: &str, part: &str, message: &str) -> String {
    let at = part.as_ptr().addr().wrapping_sub(code.as_ptr().addr());
    let before = code.get(..at).unwrap_or(code);
    let line = before.matches('\n').count() + 1;
    let last = before.rsplit('\n').next().unwrap_or_default();
    let column = last.chars().count() + 1;
    let found = part.split_whitespace().next().unwrap_or("the end");
    let found: String = found.chars().take(20).collect();
    let found = match message.starts_with("expected") {
        true => format!(", found {found}"),
        false => String::new(),
    };
    let message = message.replace("expected nothing", "expected the end");
    format!("{message}{found} (line {line}, column {column})")
}

/// jaq's own `range/3` counts without a step in between, forever if it is told to.
fn range() -> native::Fun<Kind> {
    let count = native::v(3);
    native::run::<Kind>(("range", count, |mut cv| {
        let by = cv.0.pop_var();
        let to = cv.0.pop_var();
        let mut next = Some(Ok(cv.0.pop_var()));
        let guard = cv.0.data().guard;
        let up = by > Val::from(0_usize);
        let same = by == Val::from(0_usize);
        Box::new(std::iter::from_fn(move || {
            guard.check();
            let value = match next.take()? {
                Ok(value) => value,
                Err(error) => return Some(Err(error)),
            };
            let inside = if up {
                value < to
            } else if same {
                value != to
            } else {
                value > to
            };
            if !inside {
                return None;
            }
            next = Some((value.clone() + by.clone()).map_err(Into::into));
            Some(Ok(value))
        }))
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn first(code: &str, input: Value) -> Result<Option<Value>, String> {
        let filter = Filter::new(code).unwrap();
        let limit = Duration::from_millis(100);
        let work = on_big_stack(move || filter.first(&Input::new(&input), limit));
        smol::block_on(work).unwrap()
    }

    #[test]
    fn values_stay_the_same() {
        let input = json!({"b": [null, true, -1, 1.0, 0.1, u64::MAX], "a": {"ä\"\n": "\u{1f600}"}});
        assert_eq!(first(".", input.clone()), Ok(Some(input)));
        let made = "[nan, 1.50, 1e500, {(1): 2}, (\"ä\" | tobytes)]";
        let expected = json!([null, 1.5, null, {"1": 2}, "ä"]);
        assert_eq!(first(made, Value::Null), Ok(Some(expected)));
    }

    #[test]
    fn only_the_first_output_counts() {
        assert_eq!(first("1, error(\"no\")", Value::Null), Ok(Some(json!(1))));
        assert_eq!(first("empty", Value::Null), Ok(None));
        assert_eq!(first("error(\"no\")", Value::Null), Err("no".into()));
        assert_eq!(first("repeat(1)", Value::Null), Ok(Some(json!(1))));
    }

    #[test]
    fn errors_tell_the_place() {
        let error = |code: &str| Filter::new(code).err().unwrap();
        let expected = "there is no filter lenght/0 (line 2, column 3)";
        assert_eq!(error(".messages |\n  lenght"), expected);
        assert!(error(".a b").contains("expected the end, found b"));
        for left_out in [
            "env",
            "$ENV",
            "halt",
            "debug",
            "input",
            "import \"a\" as a; .",
        ] {
            assert!(Filter::new(left_out).is_err(), "{left_out}");
        }
        assert!(Filter::new(&"-".repeat(LONGEST)).is_err());
        assert!(Filter::new(&"-".repeat(LONGEST + 1)).is_err());
    }

    #[test]
    fn endless_filters_are_stopped() {
        for code in [
            "def f: f; f",
            "last(repeat(1))",
            "last(range(infinite))",
            "until(false; .)",
            "reduce range(1e12) as $i (0; . + $i)",
        ] {
            let error = first(code, Value::Null).unwrap_err();
            assert_eq!(error, "it took longer than 100ms", "{code}");
        }
        for code in ["def f: 1 + f; f", "def f: [f]; f"] {
            let error = first(code, Value::Null).unwrap_err();
            assert!(
                error.contains("too deep") || error.contains("longer"),
                "{code}: {error}"
            );
        }
        let deep = "reduce range(1000) as $i (0; [.])";
        assert!(first(deep, Value::Null).unwrap_err().contains("levels"));
    }
}
