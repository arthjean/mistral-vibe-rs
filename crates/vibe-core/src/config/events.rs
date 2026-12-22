use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value as JsonValue;

use crate::sync::lock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChangeEvent {
    pub changed_keys: BTreeSet<String>,
    pub before: JsonValue,
    pub after: JsonValue,
    pub reason: String,
}

type Callback = Arc<dyn Fn(&ConfigChangeEvent) + Send + Sync>;

struct Subscriber {
    id: u64,
    keys: Option<BTreeSet<String>>,
    callback: Callback,
}

#[derive(Default)]
pub struct ConfigChangeBus {
    subscribers: Mutex<Vec<Subscriber>>,
    next_id: AtomicU64,
}

impl ConfigChangeBus {
    pub fn subscribe(
        self: &Arc<Self>,
        keys: Option<BTreeSet<String>>,
        callback: impl Fn(&ConfigChangeEvent) + Send + Sync + 'static,
    ) -> ConfigSubscription {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        lock(&self.subscribers).push(Subscriber {
            id,
            keys,
            callback: Arc::new(callback),
        });
        ConfigSubscription {
            bus: Arc::clone(self),
            id,
        }
    }

    pub fn publish(&self, event: &ConfigChangeEvent) {
        let subscribers = lock(&self.subscribers);
        let matching: Vec<Callback> = subscribers
            .iter()
            .filter(|subscriber| matches_event(subscriber.keys.as_ref(), &event.changed_keys))
            .map(|subscriber| Arc::clone(&subscriber.callback))
            .collect();
        drop(subscribers);
        for callback in matching {
            let _ = catch_unwind(AssertUnwindSafe(|| callback(event)));
        }
    }

    fn remove(&self, id: u64) {
        lock(&self.subscribers).retain(|subscriber| subscriber.id != id);
    }
}

pub struct ConfigSubscription {
    bus: Arc<ConfigChangeBus>,
    id: u64,
}

impl ConfigSubscription {
    pub fn unsubscribe(self) {
        self.bus.remove(self.id);
    }
}

fn matches_event(keys: Option<&BTreeSet<String>>, changed: &BTreeSet<String>) -> bool {
    let Some(keys) = keys else {
        return true;
    };
    keys.iter()
        .any(|key| changed.iter().any(|change| key_matches(key, change)))
}

fn key_matches(subscription_key: &str, changed_key: &str) -> bool {
    subscription_key == changed_key
        || changed_key.starts_with(&format!("{subscription_key}/"))
        || subscription_key.starts_with(&format!("{changed_key}/"))
}

#[must_use]
pub fn changed_keys(before: &JsonValue, after: &JsonValue) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    collect_changed_keys(Some(before), Some(after), &mut Vec::new(), &mut changed);
    changed
}

fn collect_changed_keys(
    before: Option<&JsonValue>,
    after: Option<&JsonValue>,
    path: &mut Vec<String>,
    changed: &mut BTreeSet<String>,
) {
    if before == after {
        return;
    }
    if let (Some(JsonValue::Object(before)), Some(JsonValue::Object(after))) = (before, after) {
        let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
        for key in keys {
            path.push(key.clone());
            collect_changed_keys(before.get(key), after.get(key), path, changed);
            path.pop();
        }
        return;
    }
    changed.insert(path.join("/"));
}
