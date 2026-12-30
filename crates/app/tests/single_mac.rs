//! One window for one folder of data on a Mac, between real processes. No
//! window opens here: the first Boxfish is played by the test.
#![cfg(target_os = "macos")]

#[allow(dead_code)]
#[path = "../src/single.rs"]
mod single;

use single::{
    Claim,
    mac::{Only, claim},
};
use std::{
    fs,
    io::{BufRead as _, BufReader},
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

fn first(dir: &Path) -> Option<Only> {
    match claim(dir) {
        Claim::First(only) => Some(only),
        _ => None,
    }
}

/// Holds `dir` and answers every start, counting them.
fn answering(dir: &Path) -> (Only, Arc<AtomicUsize>) {
    let only = first(dir).expect("nobody else has this folder");
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    only.listen(move |asked| {
        counted.fetch_add(1, Ordering::SeqCst);
        asked.came();
    })
    .unwrap();
    (only, count)
}

struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs the program to its end. One that opens a window has none: it is
/// killed and the test fails.
fn boxfish(dir: &Path, args: &[&str]) -> Option<i32> {
    let mut child = Killed(
        Command::new(env!("CARGO_BIN_EXE_boxfish"))
            .args(args)
            .env("BOXFISH_DATA_DIR", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until {
        if let Some(status) = child.0.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("boxfish {args:?} did not end by itself");
}

#[test]
fn the_program_started_again_asks_the_first_one_and_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let (_only, asked) = answering(dir.path());
    assert_eq!(boxfish(dir.path(), &[]), Some(0));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // It touched nothing of the data.
    let names = fs::read_dir(dir.path()).unwrap();
    let names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(names, ["boxfish.lock"]);
}

#[test]
fn a_start_without_a_window_asks_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let (_only, asked) = answering(dir.path());
    assert_eq!(boxfish(dir.path(), &["--version"]), Some(0));
    assert_eq!(boxfish(dir.path(), &["--help"]), Some(0));
    boxfish(dir.path(), &["mcp"]);
    assert_eq!(asked.load(Ordering::SeqCst), 0);

    // Nor does it take the folder.
    let free = tempfile::tempdir().unwrap();
    assert_eq!(boxfish(free.path(), &["--version"]), Some(0));
    boxfish(free.path(), &["mcp"]);
    assert!(!free.path().join("boxfish.lock").exists());
}

#[test]
fn one_folder_is_one_however_it_is_written_and_another_is_apart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("Data");
    let (_only, asked) = answering(&data);
    let link = dir.path().join("link");
    symlink(&data, &link).unwrap();
    for same in [link, dir.path().join("./Data/"), data] {
        assert!(matches!(claim(&same), Claim::Shown), "{same:?}");
    }
    assert_eq!(asked.load(Ordering::SeqCst), 3);

    // Longer than the path of a socket may be.
    let far = dir.path().join("far".repeat(60));
    let (_far, far_asked) = answering(&far);
    assert!(matches!(claim(&far), Claim::Shown));
    assert_eq!(far_asked.load(Ordering::SeqCst), 1);
    assert_eq!(asked.load(Ordering::SeqCst), 3);
}

#[test]
fn of_many_starts_at_once_one_opens_the_window() {
    const STARTS: usize = 12;
    let dir = tempfile::tempdir().unwrap();
    for _ in 0..10 {
        let together = Barrier::new(STARTS);
        let (send, holders) = mpsc::channel();
        let shown = std::thread::scope(|scope| {
            let starts: Vec<_> = (0..STARTS)
                .map(|_| {
                    let (send, together) = (send.clone(), &together);
                    let dir = dir.path();
                    scope.spawn(move || {
                        together.wait();
                        match claim(dir) {
                            Claim::First(only) => {
                                only.listen(|asked| asked.came()).unwrap();
                                send.send(only).unwrap();
                                false
                            }
                            Claim::Shown => true,
                            Claim::Stuck => panic!("the first one answers"),
                        }
                    })
                })
                .collect();
            let shown = starts.into_iter().map(|start| start.join().unwrap());
            shown.filter(|shown| *shown).count()
        });
        drop(send);
        assert_eq!((holders.iter().count(), shown), (1, STARTS - 1));
    }
}

/// Not a test of its own: the process that the next one kills.
#[test]
fn holds_the_folder_until_killed() {
    let Some(dir) = std::env::var_os("BOXFISH_TEST_HOLD") else {
        return;
    };
    let (_only, _) = answering(Path::new(&dir));
    println!("\nholding");
    std::thread::sleep(Duration::from_secs(60));
}

#[test]
fn a_killed_boxfish_does_not_stand_in_the_way() {
    let dir = tempfile::tempdir().unwrap();
    let mut holder = Killed(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "holds_the_folder_until_killed", "--nocapture"])
            .env("BOXFISH_TEST_HOLD", dir.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(holder.0.stdout.take().unwrap()).lines();
    assert!(lines.any(|line| line.unwrap() == "holding"));
    assert!(matches!(claim(dir.path()), Claim::Shown));

    holder.0.kill().unwrap();
    holder.0.wait().unwrap();
    // Its lock file and its socket are still there.
    let started = Instant::now();
    let (_only, asked) = answering(dir.path());
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(claim(dir.path()), Claim::Shown));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[test]
fn a_boxfish_that_does_not_answer_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let only = first(dir.path()).unwrap();
    // Keeps the questions, as a hung window does.
    let (send, _kept) = mpsc::channel();
    only.listen(move |asked| send.send(asked).unwrap()).unwrap();
    let started = Instant::now();
    assert!(matches!(claim(dir.path()), Claim::Stuck));
    let waited = started.elapsed().as_secs();
    assert!((15..25).contains(&waited), "{waited} s");
}

#[test]
fn another_user_can_neither_hold_the_folder_nor_ask() {
    let dir = tempfile::tempdir().unwrap();
    let (_only, _) = answering(dir.path());
    let lock = fs::metadata(dir.path().join("boxfish.lock")).unwrap();
    assert_eq!(lock.mode() & 0o777, 0o600);

    let folder = Command::new("getconf")
        .arg("DARWIN_USER_CACHE_DIR")
        .output()
        .unwrap();
    let folder = String::from_utf8(folder.stdout).unwrap();
    let folder = Path::new(folder.trim());
    let about = fs::metadata(folder).unwrap();
    assert_eq!((about.mode() & 0o077, about.uid()), (0, lock.uid()));
    let name = format!("boxfish-{:x}-{:x}.sock", lock.dev(), lock.ino());
    let socket = fs::metadata(folder.join(name)).unwrap();
    assert_eq!(socket.permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_lock_file_that_leads_elsewhere_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    symlink(&elsewhere, dir.path().join("boxfish.lock")).unwrap();
    // Without a lock the person still gets their window.
    assert!(first(dir.path()).is_some());
    assert!(!elsewhere.exists());
}
