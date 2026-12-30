//! Passwords and key passphrases, kept in Windows Credential Manager
//! or in the Keychain of macOS.
//! They never reach the JSON files.

use anyhow::Context;
pub use anyhow::Result;
use keyring::{Entry, Error};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "macos"))]
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(crate) const SERVICE: &str = "Boxfish";

/// The Credential Manager can silently lose a write or a delete while other
/// threads use it, even for other entries. Every call takes this lock. It only
/// orders the threads of this process, not other programs.
#[cfg(not(target_os = "macos"))]
static STORE: Mutex<()> = Mutex::new(());

#[cfg(not(target_os = "macos"))]
fn lock(_: &Wanted) -> Result<MutexGuard<'static, ()>> {
    // The lock guards no data, so a panic of its holder spoils nothing.
    Ok(STORE.lock().unwrap_or_else(PoisonError::into_inner))
}

#[cfg(target_os = "macos")]
use keychain::lock;

#[derive(Debug, Clone, Copy)]
pub enum Secret {
    Password,
    Passphrase,
}

/// Whether somebody still waits for the answer. A call that has not had its
/// turn is not made for nobody: on a Mac it could ask the person in vain.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    given_up: Arc<AtomicBool>,
}

impl Wanted {
    pub fn is_given_up(&self) -> bool {
        self.given_up.load(Ordering::SeqCst)
    }
}

/// Where the secrets of hosts are kept. A call may wait for as long as the
/// system asks the person, so it is never made on the thread of the window or
/// between the agents: see [`aside`].
pub trait Store: Send + Sync + 'static {
    /// Whether there is one. It is not read, so the person is not asked.
    fn has(&self, host_id: &str, secret: Secret, wanted: &Wanted) -> Result<bool>;
    fn get(&self, host_id: &str, secret: Secret, wanted: &Wanted) -> Result<Option<String>>;
    fn set(&self, host_id: &str, secret: Secret, value: &str) -> Result<()>;
    fn delete(&self, host_id: &str, secret: Secret) -> Result<()>;
}

/// Works with the store on a thread of its own. Dropping the future gives up
/// what waits for its turn; what has begun goes on, and nobody hears its end.
pub async fn aside<T: Send + 'static>(
    store: &Arc<dyn Store>,
    work: impl FnOnce(&dyn Store, &Wanted) -> Result<T> + Send + 'static,
) -> Result<T> {
    struct GiveUp(Wanted);
    impl Drop for GiveUp {
        fn drop(&mut self) {
            self.0.given_up.store(true, Ordering::SeqCst);
        }
    }
    let (store, wanted) = (store.clone(), Wanted::default());
    let _give_up = GiveUp(wanted.clone());
    crate::ssh::runtime()
        .spawn_blocking(move || work(&*store, &wanted))
        .await?
}

/// What to say when the store has not answered for a while.
pub fn waits_text() -> &'static str {
    match cfg!(target_os = "macos") {
        true => t!("Mac ждёт ответа Связки ключей"),
        false => t!("Хранилище паролей системы пока не отвечает"),
    }
}

/// [`waits_text`] for a narrow field.
pub fn waits_short() -> &'static str {
    match cfg!(target_os = "macos") {
        true => waits_text(),
        false => t!("Жду хранилище паролей…"),
    }
}

// Only macOS asks the person in a window of its own. Elsewhere the texts below
// must not send them to look for one, nor speak of the keychain.

/// The store kept silent for `seconds`, and connecting gave up.
pub fn silent_text(seconds: u64) -> String {
    match cfg!(target_os = "macos") {
        true => t!(
            "Связка ключей не получила ответа за {0} с, поэтому сохранённого пароля нет. \
             Ответь на её вопрос на этом компьютере и повтори",
            seconds
        )
        .to_string(),
        false => t!(
            "Хранилище паролей системы не ответило за {0} с, поэтому сохранённого пароля нет. \
             Попробуй ещё раз",
            seconds
        )
        .to_string(),
    }
}

/// The store did not give the saved secret.
pub fn refused_text() -> &'static str {
    match cfg!(target_os = "macos") {
        true => t!("Система не дала Boxfish сохранённый пароль: в доступе отказано"),
        false => t!("Не удалось прочитать сохранённый пароль из хранилища паролей системы"),
    }
}

/// Under [`waits_text`] on the screen of a connection.
pub fn waits_hint() -> &'static str {
    match cfg!(target_os = "macos") {
        true => t!("Ответь в окне системы, и подключение продолжится само."),
        false => t!("Подключение продолжится само, как только хранилище ответит."),
    }
}

/// Under [`waits_text`] on the card of an agent's request.
pub fn waits_for_agent_text() -> &'static str {
    match cfg!(target_os = "macos") {
        true => t!(
            "Boxfish нужен сохранённый пароль, и система спрашивает, дать ли его. \
             Ответь в её окне. Без ответа запрос агента скоро закончится ошибкой."
        ),
        false => t!("Boxfish ждёт сохранённый пароль из хранилища. \
             Без ответа запрос агента скоро закончится ошибкой."),
    }
}

/// The Credential Manager or the Keychain.
pub struct System;

fn account(host_id: &str, secret: Secret) -> String {
    let kind = match secret {
        Secret::Password => "password",
        Secret::Passphrase => "passphrase",
    };
    format!("{host_id}/{kind}")
}

impl Store for System {
    #[cfg(target_os = "macos")]
    fn has(&self, host_id: &str, secret: Secret, wanted: &Wanted) -> Result<bool> {
        keychain::has(SERVICE, &account(host_id, secret), wanted)
    }

    #[cfg(not(target_os = "macos"))]
    fn has(&self, host_id: &str, secret: Secret, wanted: &Wanted) -> Result<bool> {
        Ok(self.get(host_id, secret, wanted)?.is_some())
    }

    fn get(&self, host_id: &str, secret: Secret, wanted: &Wanted) -> Result<Option<String>> {
        read(&account(host_id, secret), wanted)
    }

    fn set(&self, host_id: &str, secret: Secret, value: &str) -> Result<()> {
        set_named(&account(host_id, secret), value)
    }

    fn delete(&self, host_id: &str, secret: Secret) -> Result<()> {
        delete_named(&account(host_id, secret))
    }
}

fn entry(account: &str) -> Result<Entry> {
    Entry::new(SERVICE, account).context(t!("хранилище паролей недоступно"))
}

fn read(account: &str, wanted: &Wanted) -> Result<Option<String>> {
    let _lock = lock(wanted)?;
    match entry(account)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(Error::NoEntry) => Ok(None),
        Err(error) => Err(error).context(t!("не удалось прочитать пароль")),
    }
}

/// Reads an entry of Boxfish that belongs to no host, such as the connection
/// to Telegram. Waits for the person as [`Store`] does, and so do the others.
pub fn get_named(account: &str) -> Result<Option<String>> {
    read(account, &Wanted::default())
}

pub fn set_named(account: &str, value: &str) -> Result<()> {
    let _lock = lock(&Wanted::default())?;
    entry(account)?
        .set_password(value)
        .context(t!("не удалось сохранить пароль"))
}

pub fn delete_named(account: &str) -> Result<()> {
    let _lock = lock(&Wanted::default())?;
    match entry(account)?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(error) => Err(error).context(t!("не удалось удалить пароль")),
    }
}

/// The lock of the Keychain, and entries for encryption keys. Unlike
/// `keyring`, adding one never writes over what is there. Errors are system
/// codes.
#[cfg(target_os = "macos")]
pub(crate) mod keychain {
    use super::Wanted;
    use anyhow::Context as _;
    use security_framework::item::{ItemClass, ItemSearchOptions};
    use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
    use security_framework::os::macos::passwords::find_generic_password;
    use std::collections::VecDeque;
    use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    /// Threads that add and read entries at once, even different ones, make
    /// Apple's own locks wait for each other for ever. So all calls of this
    /// process go one at a time, in the order they came. While the Keychain
    /// asks the person, all the others wait: nobody waits here who cannot.
    static LINE: Line = Line::new();

    pub(super) struct Line {
        queue: Mutex<Queue>,
        moved: Condvar,
    }

    struct Queue {
        /// The first one has its turn.
        waiting: VecDeque<u64>,
        next: u64,
    }

    pub(super) struct Turn<'a>(&'a Line);

    impl Drop for Turn<'_> {
        fn drop(&mut self) {
            self.0.queue().waiting.pop_front();
            self.0.moved.notify_all();
        }
    }

    impl Line {
        pub(super) const fn new() -> Self {
            Self {
                queue: Mutex::new(Queue {
                    waiting: VecDeque::new(),
                    next: 0,
                }),
                moved: Condvar::new(),
            }
        }

        fn queue(&self) -> MutexGuard<'_, Queue> {
            self.queue.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// `None` once nobody wants the answer.
        pub(super) fn take(&self, wanted: &Wanted) -> Option<Turn<'_>> {
            let mut queue = self.queue();
            let me = queue.next;
            queue.next += 1;
            queue.waiting.push_back(me);
            while !wanted.is_given_up() {
                if queue.waiting.front() == Some(&me) {
                    return Some(Turn(self));
                }
                queue = self
                    .moved
                    .wait_timeout(queue, Duration::from_millis(100))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            queue.waiting.retain(|one| *one != me);
            // It may have been the first.
            self.moved.notify_all();
            None
        }
    }

    pub(super) fn lock(wanted: &Wanted) -> anyhow::Result<Turn<'static>> {
        LINE.take(wanted).context("given up before its turn")
    }

    const DUPLICATE: i32 = -25299;
    const NOT_FOUND: i32 = -25300;

    /// The one `keyring` uses for the passwords.
    fn login() -> Result<SecKeychain, i32> {
        SecKeychain::default_for_domain(SecPreferencesDomain::User).map_err(|error| error.code())
    }

    /// Whether there is such an entry. Only what is inside is guarded, so this
    /// never makes the Keychain ask the person.
    pub(super) fn has(service: &str, account: &str, wanted: &Wanted) -> anyhow::Result<bool> {
        let _turn = lock(wanted)?;
        let found = login().and_then(|login| {
            ItemSearchOptions::new()
                .keychains(&[login])
                .class(ItemClass::generic_password())
                .service(service)
                .account(account)
                .search()
                .map_err(|error| error.code())
        });
        match found {
            Ok(_) => Ok(true),
            Err(NOT_FOUND) => Ok(false),
            Err(code) => Err(anyhow::anyhow!("keychain error {code}"))
                .context(t!("не удалось прочитать пароль")),
        }
    }

    pub fn read(service: &str, account: &str) -> Result<Option<Vec<u8>>, i32> {
        let _turn = LINE.take(&Wanted::default());
        match find_generic_password(Some(&[login()?]), service, account) {
            Ok((value, _)) => Ok(Some(value.to_owned())),
            Err(error) if error.code() == NOT_FOUND => Ok(None),
            Err(error) => Err(error.code()),
        }
    }

    pub fn add(service: &str, account: &str, value: &[u8]) -> Result<(), i32> {
        let _turn = LINE.take(&Wanted::default());
        match login()?.add_generic_password(service, account, value) {
            Err(error) if error.code() != DUPLICATE => Err(error.code()),
            _ => Ok(()),
        }
    }

    #[cfg(test)]
    pub fn delete(service: &str, account: &str) -> Result<(), i32> {
        let _turn = LINE.take(&Wanted::default());
        let found = find_generic_password(Some(&[login()?]), service, account);
        found
            .map(|(_, item)| item.delete())
            .map_err(|error| error.code())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn texts_about_the_store_speak_of_no_keychain_and_no_window_of_it() {
        use crate::ssh::SshError;
        for text in [
            waits_text().to_string(),
            waits_short().to_string(),
            waits_hint().to_string(),
            waits_for_agent_text().to_string(),
            SshError::StoreSilent(90).to_string(),
            SshError::StoreRefused.to_string(),
        ] {
            for word in ["Связк", "Mac", "keychain", "окне", "спрашивает"] {
                assert!(!text.contains(word), "{word}: {text}");
            }
        }
    }

    fn get(id: &str, secret: Secret) -> Result<Option<String>> {
        System.get(id, secret, &Wanted::default())
    }

    fn has(id: &str) -> bool {
        System
            .has(id, Secret::Password, &Wanted::default())
            .unwrap()
    }

    fn set(id: &str, secret: Secret, value: &str) -> Result<()> {
        System.set(id, secret, value)
    }

    fn delete(id: &str, secret: Secret) -> Result<()> {
        System.delete(id, secret)
    }

    /// Removes the entries of a test, also when it fails.
    struct Entries(Vec<String>);

    impl Drop for Entries {
        fn drop(&mut self) {
            for id in &self.0 {
                let _ = delete(id, Secret::Password);
                let _ = delete(id, Secret::Passphrase);
            }
        }
    }

    #[test]
    fn round_trip_in_the_system_store() {
        let id = format!("test-{}", crate::model::new_id());
        let _entries = Entries(vec![id.clone()]);
        assert_eq!(get(&id, Secret::Password).unwrap(), None);
        assert!(!has(&id));
        set(&id, Secret::Password, "пароль 🔑").unwrap();
        assert!(has(&id));
        let read = get(&id, Secret::Password);
        let other = get(&id, Secret::Passphrase);
        delete(&id, Secret::Password).unwrap();
        assert_eq!(read.unwrap().as_deref(), Some("пароль 🔑"));
        assert_eq!(other.unwrap(), None);
        assert_eq!(get(&id, Secret::Password).unwrap(), None);
        delete(&id, Secret::Password).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_line_keeps_its_order_and_lets_go_of_those_who_gave_up() {
        use std::sync::Mutex;
        use std::time::Duration;
        let line = keychain::Line::new();
        let asking = line.take(&Wanted::default());
        let order = Mutex::new(Vec::new());
        let [first, second, third] = [(); 3].map(|()| Wanted::default());
        std::thread::scope(|scope| {
            for (at, wanted) in [&first, &second, &third].into_iter().enumerate() {
                let (line, order) = (&line, &order);
                scope.spawn(move || {
                    let turn = line.take(wanted);
                    order.lock().unwrap().push((at, turn.is_some()));
                });
                std::thread::sleep(Duration::from_millis(50));
            }
            // Leaves while the Keychain still asks.
            second.given_up.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(400));
            assert_eq!(*order.lock().unwrap(), [(1, false)]);
            drop(asking);
        });
        assert_eq!(
            *order.lock().unwrap(),
            [(1, false), (0, true), (2, true)],
            "the others keep their places"
        );
        assert!(line.take(&second).is_none());
        assert!(line.take(&first).is_some(), "nothing is left in the line");
    }

    #[test]
    fn who_gives_up_before_the_turn_asks_for_nothing() {
        /// Reads when told to; a call that is not wanted by then is not made.
        struct Late(std::sync::mpsc::Sender<bool>);
        impl Store for Late {
            fn has(&self, _: &str, _: Secret, _: &Wanted) -> Result<bool> {
                unreachable!()
            }
            fn get(&self, _: &str, _: Secret, wanted: &Wanted) -> Result<Option<String>> {
                std::thread::sleep(std::time::Duration::from_millis(300));
                self.0.send(wanted.is_given_up()).unwrap();
                Ok(None)
            }
            fn set(&self, _: &str, _: Secret, _: &str) -> Result<()> {
                unreachable!()
            }
            fn delete(&self, _: &str, _: Secret) -> Result<()> {
                unreachable!()
            }
        }
        let (tell, told) = std::sync::mpsc::channel();
        let store: Arc<dyn Store> = Arc::new(Late(tell));
        crate::ssh::runtime().block_on(async {
            let read = aside(&store, |store, wanted| {
                store.get("a", Secret::Password, wanted)
            });
            let limit = std::time::Duration::from_millis(50);
            assert!(tokio::time::timeout(limit, read).await.is_err());
        });
        assert!(told.recv().unwrap());
    }

    #[test]
    fn threads_working_at_once_lose_nothing() {
        const WRITERS: usize = 4;
        // A write takes a good part of a second, so only a few of them.
        const ROUNDS: usize = 3;
        let entries = Entries(
            (0..WRITERS)
                .map(|_| format!("test-{}", crate::model::new_id()))
                .collect(),
        );
        let writing = AtomicUsize::new(WRITERS);
        std::thread::scope(|scope| {
            for id in &entries.0 {
                let writing = &writing;
                scope.spawn(move || {
                    // Counts down on a panic too, or the readers never stop.
                    let _done = Done(writing);
                    for round in 0..ROUNDS {
                        let value = format!("value {round}");
                        set(id, Secret::Password, &value).unwrap();
                        assert_eq!(get(id, Secret::Password).unwrap(), Some(value));
                        delete(id, Secret::Password).unwrap();
                        assert_eq!(get(id, Secret::Password).unwrap(), None);
                    }
                    set(id, Secret::Password, "stays").unwrap();
                });
                // Reads of other entries are enough to lose a write.
                scope.spawn(move || {
                    while writing.load(Ordering::SeqCst) > 0 {
                        get(id, Secret::Passphrase).unwrap();
                    }
                });
            }
        });
        for id in &entries.0 {
            assert_eq!(get(id, Secret::Password).unwrap().as_deref(), Some("stays"));
        }
    }

    struct Done<'a>(&'a AtomicUsize);

    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
}
