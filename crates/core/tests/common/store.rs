//! A store of secrets that is silent, late or refuses, as the Keychain is when
//! it asks the person.

use boxfish_core::secrets::{Result, Secret, Store, Wanted};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    Answers,
    /// Every call waits, whoever it is about: they go one at a time.
    Silent,
    Refuses,
}

struct Inner {
    kept: HashMap<String, String>,
    mood: Mood,
    calls: Vec<String>,
}

pub struct FakeStore {
    inner: Mutex<Inner>,
    changed: Condvar,
    /// The thread of the test and of its window, which must never call.
    window: ThreadId,
}

fn account(host_id: &str, secret: Secret) -> String {
    format!("{host_id}/{secret:?}")
}

impl FakeStore {
    pub fn new(mood: Mood) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                kept: HashMap::new(),
                mood,
                calls: Vec::new(),
            }),
            changed: Condvar::new(),
            window: std::thread::current().id(),
        })
    }

    pub fn with(self: Arc<Self>, host_id: &str, secret: Secret, value: &str) -> Arc<Self> {
        let kept = (account(host_id, secret), value.to_string());
        self.inner.lock().unwrap().kept.extend([kept]);
        self
    }

    /// The person answers, or the store asks from now on.
    pub fn turn(&self, mood: Mood) {
        self.inner.lock().unwrap().mood = mood;
        self.changed.notify_all();
    }

    pub fn kept(&self, host_id: &str, secret: Secret) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        inner.kept.get(&account(host_id, secret)).cloned()
    }

    /// What was asked for so far, such as `get web/Password`.
    pub fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
    }

    fn call<T>(
        &self,
        what: &str,
        account: String,
        work: impl FnOnce(&mut HashMap<String, String>, String) -> T,
    ) -> Result<T> {
        assert_ne!(
            std::thread::current().id(),
            self.window,
            "the window waits for the store: {what} {account}"
        );
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("{what} {account}"));
        // A question to the person cannot be taken back.
        let mut inner = self
            .changed
            .wait_while(inner, |inner| inner.mood == Mood::Silent)
            .unwrap();
        if inner.mood == Mood::Refuses {
            return Err(std::io::Error::other("the person said no").into());
        }
        Ok(work(&mut inner.kept, account))
    }
}

impl Store for FakeStore {
    fn has(&self, host_id: &str, secret: Secret, _: &Wanted) -> Result<bool> {
        self.call("has", account(host_id, secret), |kept, account| {
            kept.contains_key(&account)
        })
    }

    fn get(&self, host_id: &str, secret: Secret, _: &Wanted) -> Result<Option<String>> {
        self.call("get", account(host_id, secret), |kept, account| {
            kept.get(&account).cloned()
        })
    }

    fn set(&self, host_id: &str, secret: Secret, value: &str) -> Result<()> {
        self.call("set", account(host_id, secret), |kept, account| {
            kept.insert(account, value.into());
        })
    }

    fn delete(&self, host_id: &str, secret: Secret) -> Result<()> {
        self.call("delete", account(host_id, secret), |kept, account| {
            kept.remove(&account);
        })
    }
}
