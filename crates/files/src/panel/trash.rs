//! Local deletion always means moving to the system trash. No unlink fallback.
use super::*;
use std::path::Path;

#[cfg(all(windows, not(test)))]
mod windows;

#[cfg(all(target_os = "macos", not(test)))]
fn recycle(path: &Path) -> bool {
    use objc2_foundation::{NSFileManager, NSURL};
    objc2::rc::autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return false;
        };
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .is_ok()
    })
}

#[cfg(all(windows, not(test)))]
fn recycle(path: &Path) -> bool {
    // A GPUI worker may already belong to a multithreaded COM apartment.
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .spawn(move || windows::recycle(&path).is_ok())
        .is_ok_and(|worker| worker.join().unwrap_or(false))
}

#[cfg(all(not(any(windows, target_os = "macos")), not(test)))]
fn recycle(_: &Path) -> bool {
    false
}

impl FilesPanel {
    pub(super) fn confirm_trash(
        &mut self,
        items: Vec<Rc<FileEntry>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items
            .iter()
            .any(|e| mutations::protected(&e.path, &self.home))
        {
            return;
        }
        let title = match items.as_slice() {
            [one] => t!("Переместить «{}» в Корзину?", one.name),
            many => t!(
                "Переместить {} в Корзину?",
                plural!(many.len(), "объект", "объекта", "объектов")
            ),
        };
        let detail = match items.as_slice() {
            [one] if one.kind == FileKind::Dir => {
                t!("Папка попадёт в Корзину на этом компьютере. Оттуда её можно вернуть.")
            }
            [one] if one.kind == FileKind::Symlink => {
                t!("В Корзину на этом компьютере попадёт только ссылка. Её можно вернуть.")
            }
            [_] => t!("Файл попадёт в Корзину на этом компьютере. Оттуда его можно вернуть."),
            _ => t!(
                "Выбранные объекты попадут в Корзину на этом компьютере. Оттуда их можно вернуть."
            ),
        };
        let this = cx.weak_entity();
        let confirm = Choice::new(
            "trash-local",
            t!("В Корзину"),
            Look::Danger,
            move |_, cx| {
                let paths = items.iter().map(|e| e.path.clone()).collect();
                let _ = this.update(cx, |this, cx| this.trash_local(paths, cx));
            },
        );
        Question::new(title, vec![Choice::cancel(), confirm])
            .text(vec![detail.into()])
            .open(window, cx);
    }

    fn trash_local(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        let home = self.home.clone();
        #[cfg(test)]
        let trash = self.test_trash.clone();
        let total = paths.len();
        let work = cx.background_spawn(async move {
            #[cfg(test)]
            let recycle = |path: &Path| {
                trash.as_ref().is_some_and(|dir| {
                    let Some(name) = path.file_name() else {
                        return false;
                    };
                    std::fs::rename(path, dir.join(name)).is_ok()
                })
            };
            // A refusal does not stop the rest.
            let mut refused = Vec::new();
            for path in paths {
                match mutations::mutable_path(&path, &home) {
                    Ok(item) if recycle(&item) => {}
                    Ok(_) => refused.push((
                        path,
                        t!("Не удалось переместить в Корзину. Проверь доступ к папке и диску.")
                            .to_owned(),
                    )),
                    Err(e) => refused.push((path, e.to_string())),
                }
            }
            refused
        });
        cx.spawn(async move |this, cx| {
            let refused = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some((name, message)) = report(&refused, total) {
                    this.fail(TransferKind::Other, name, message, cx);
                }
                this.refresh_visible(cx);
            });
        })
        .detach();
    }
}

/// Names listed before the rest are only counted.
const NAMED: usize = 10;

/// One line for everything that stayed where it was.
fn report(refused: &[(String, String)], total: usize) -> Option<(String, String)> {
    let (path, message) = refused.first()?;
    if total == 1 {
        return Some((file_name(path).to_owned(), message.clone()));
    }
    let mut names: Vec<String> = refused
        .iter()
        .take(NAMED)
        .map(|(path, _)| format!("«{}»", file_name(path)))
        .collect();
    if refused.len() > NAMED {
        names.push(t!("и ещё {}", refused.len() - NAMED));
    }
    Some((
        t!("Не перемещено: {} из {}", refused.len(), total),
        t!(
            "Не удалось переместить в Корзину: {}. Проверь доступ к папке и диску.",
            names.join(", ")
        ),
    ))
}
