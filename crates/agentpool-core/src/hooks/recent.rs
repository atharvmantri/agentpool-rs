use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;

/// How many bytes of JSON are kept.
const SIZE: usize = 4 << 20;

/// The last messages, as the hooks get them, to try filters on. In memory only.
#[derive(Debug, Clone, Default)]
pub struct Recent(Arc<Mutex<Kept>>);

#[derive(Debug, Default)]
struct Kept {
    messages: VecDeque<Message>,
    size: usize,
}

#[derive(Debug)]
struct Message {
    session: Option<String>,
    part_of: Option<String>,
    json: String,
}

impl Recent {
    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep `input`. Of messages in a row in a session that are `part_of` the same thing, such as a
    /// text that comes in chunks, only the last one stays.
    pub fn add(&self, input: &Value, part_of: Option<String>) {
        let json = input.to_string();
        if json.len() > SIZE / 4 {
            return;
        }
        let session = input["session"]["id"].as_str().map(str::to_owned);
        let mut kept = self.lock();
        let last = kept.messages.iter().rposition(|it| it.session == session);
        if part_of.is_some()
            && let Some(last) = last
            && kept.messages[last].part_of == part_of
            && let Some(old) = kept.messages.remove(last)
        {
            kept.size -= old.json.len();
        }
        kept.size += json.len();
        kept.messages.push_back(Message {
            session,
            part_of,
            json,
        });
        while kept.size > SIZE
            && let Some(old) = kept.messages.pop_front()
        {
            kept.size -= old.json.len();
        }
    }

    /// Those of a session, or all, oldest first.
    pub fn messages(&self, session: Option<&str>) -> Vec<Value> {
        let kept = self.lock();
        let messages = kept.messages.iter();
        messages
            .filter(|it| session.is_none() || it.session.as_deref() == session)
            .filter_map(|it| serde_json::from_str(&it.json).ok())
            .collect()
    }
}

/// Like two folders or two names: whether it is the same one.
impl PartialEq for Recent {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Recent {}
