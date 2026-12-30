//! Uploads, downloads and deletes, with their lines at the bottom of the panel.

use super::{FilesPanel, local};
use crate::dialogs::{Choice, Look, Question};
use crate::paths::{self, LocalNames, file_name, join};
use crate::remote;
use crate::transfers::{
    Job, Step, TransferInfo, TransferKind, TransferState, label_for, plan_folder,
};
use boxfish_core::ssh::{FileEntry, FileKind, Sftp, SshError, TransferEvent};
use gpui_kit::{
    component::{ActiveTheme as _, checkbox::Checkbox, v_flex},
    *,
};
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// Counting and walking stop here.
pub(super) const COUNT_LIMIT: usize = 10_000;
const WALK_LIMIT: usize = 100_000;
const POLL: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Replace,
    Skip,
    KeepBoth,
}

struct Item {
    step: Step,
    name: String,
    dir: bool,
}

#[derive(Default)]
struct Folder {
    pending: VecDeque<Item>,
    taken: HashMap<String, FileKind>,
    // Only a top-level upload may explicitly replace a file through a link.
    links: HashMap<String, String>,
}

fn local_error(error: std::io::Error) -> SshError {
    SshError::Local(boxfish_core::text::io_text(&error))
}

impl Folder {
    async fn upload(
        sftp: &Sftp,
        target: &str,
        paths: Vec<PathBuf>,
        top: bool,
    ) -> Result<Self, SshError> {
        let mut folder = Self::default();
        for entry in sftp.list(target).await? {
            folder.taken.insert(entry.name, entry.kind);
        }
        for path in paths {
            let Some(name) = path.file_name() else {
                continue;
            };
            let name = name.to_string_lossy().into_owned();
            let meta = std::fs::symlink_metadata(&path).map_err(local_error)?;
            if !top && meta.is_symlink() {
                continue;
            }
            let (path, meta) = if meta.is_symlink() {
                let real = path.canonicalize().map_err(local_error)?;
                let meta = std::fs::metadata(&real).map_err(local_error)?;
                (real, meta)
            } else {
                (path, meta)
            };
            if !meta.is_dir() && !meta.is_file() {
                continue;
            }
            let remote = join(target, &name);
            if folder.taken.contains_key(&name) {
                // A server may follow links in READDIR. LSTAT before offering a merge.
                let existing = sftp.stat(&remote).await?;
                let mut kind = existing.kind;
                if top
                    && !meta.is_dir()
                    && kind == FileKind::Symlink
                    && !existing.target_is_dir
                    && let Ok(real) = sftp.canonicalize(&remote).await
                    && sftp
                        .stat(&real)
                        .await
                        .is_ok_and(|e| e.kind == FileKind::File)
                {
                    folder.links.insert(name.clone(), real);
                    kind = FileKind::File;
                }
                folder.taken.insert(name.clone(), kind);
            }
            let step = Step {
                local: path,
                remote,
                size: meta.len(),
            };
            folder.pending.push_back(Item {
                step,
                name,
                dir: meta.is_dir(),
            });
        }
        Ok(folder)
    }

    fn download(
        target: &std::path::Path,
        entries: Vec<FileEntry>,
        top: bool,
    ) -> Result<Self, SshError> {
        let mut folder = Self::default();
        for entry in std::fs::read_dir(target).map_err(local_error)? {
            let entry = entry.map_err(local_error)?;
            let name = entry.file_name().to_string_lossy().to_lowercase();
            folder.taken.insert(name, FileKind::Other);
        }
        let mut names = LocalNames::default();
        for entry in entries {
            if !top
                && (!matches!(entry.kind, FileKind::Dir | FileKind::File)
                    || matches!(entry.name.as_str(), "" | "." | "..")
                    || entry.name.contains('/'))
            {
                continue;
            }
            let dir = entry.opens_as_dir();
            let name = names.claim(&entry.name, |_| false);
            let local = target.join(&name);
            // On case-sensitive volumes an unrelated case variant must never
            // grant permission to replace a file that appears later.
            if let Some(existing) = folder.taken.get_mut(&name.to_lowercase()) {
                *existing = match std::fs::symlink_metadata(&local) {
                    Ok(meta) => local::kind(&meta),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileKind::Other,
                    Err(e) => return Err(local_error(e)),
                };
            }
            let step = Step {
                local,
                remote: entry.path,
                size: entry.size,
            };
            folder.pending.push_back(Item { step, name, dir });
        }
        Ok(folder)
    }

    async fn merged(sftp: Sftp, pair: Step, download: bool) -> Result<Self, SshError> {
        if download {
            local::check_dir(&pair.local)?;
            let children = sftp.list(pair.remote).await?;
            Self::download(&pair.local, children, false)
        } else {
            check_remote_dir(&sftp, &pair.remote).await?;
            let paths = std::fs::read_dir(pair.local)
                .map_err(local_error)?
                .map(|entry| entry.map(|e| e.path()))
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(local_error)?;
            Self::upload(&sftp, &pair.remote, paths, false).await
        }
    }
}

async fn check_remote_dir(sftp: &Sftp, dir: &str) -> Result<(), SshError> {
    if sftp.canonicalize(dir).await? != dir {
        return Err(SshError::Sftp(t!("Нельзя записать файл по ссылке").into()));
    }
    Ok(())
}

/// One line for each selected root. New subtrees can be walked by the job;
/// existing folders must be reconciled before any job starts.
#[derive(Default)]
struct Group {
    name: String,
    trees: Vec<Step>,
    files: Vec<(Step, Way)>,
}

#[derive(Default)]
struct Plan {
    folder: Folder,
    group: Option<usize>,
    merges: VecDeque<(usize, Step)>,
    ready: Vec<Group>,
    for_all: Option<Decision>,
    download: bool,
    refresh: String,
}

impl Plan {
    fn key(&self, name: &str) -> String {
        if self.download {
            name.to_lowercase()
        } else {
            name.into()
        }
    }

    fn settle(&mut self, mut item: Item, decision: Decision) {
        let key = self.key(&item.name);
        let replace = decision == Decision::Replace && self.folder.taken.contains_key(&key);
        match decision {
            Decision::Skip => return,
            Decision::Replace => {
                if replace && let Some(target) = self.folder.links.remove(&key) {
                    item.step.remote = target;
                }
            }
            Decision::KeepBoth => {
                item.name = paths::unique_name(&item.name, |n| {
                    self.folder.taken.contains_key(&self.key(n))
                });
                if self.download {
                    item.step.local.set_file_name(&item.name);
                } else {
                    item.step.remote = join(paths::parent(&item.step.remote), &item.name);
                }
            }
        }
        self.folder
            .taken
            .insert(self.key(&item.name), FileKind::Other);
        let index = self.group.unwrap_or_else(|| {
            self.ready.push(Group {
                name: item.name,
                ..Default::default()
            });
            self.ready.len() - 1
        });
        if item.dir {
            if replace {
                self.merges.push_back((index, item.step));
            } else {
                self.ready[index].trees.push(item.step);
            }
        } else {
            let way = match (self.download, replace) {
                (true, true) => Way::Download,
                (true, false) => Way::DownloadNew,
                (false, true) => Way::Upload,
                (false, false) => Way::UploadNew,
            };
            self.ready[index].files.push((item.step, way));
        }
    }
}

fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    home.map_or_else(std::env::temp_dir, |home| {
        PathBuf::from(home).join("Downloads")
    })
}

/// Runs a future of the core until it ends or the person cancels it.
async fn unless_stopped<T: Send + 'static>(
    work: impl Future<Output = Result<T, SshError>> + Send + 'static,
    stop: &Cell<bool>,
    cx: &mut AsyncApp,
) -> Result<T, SshError> {
    let task = cx.background_spawn(work);
    while !task.is_ready() {
        if stop.get() {
            return Err(SshError::Cancelled);
        }
        cx.background_executor().timer(POLL).await;
    }
    task.await
}

#[derive(Clone, Copy)]
enum Way {
    Download,
    DownloadNew,
    UploadNew,
    Upload,
    /// Straight over the file on the server, once the person agreed.
    UploadInPlace,
}

/// Moves the files one after another. Returns those the server only lets be
/// overwritten in place.
async fn run_steps(
    this: &WeakEntity<FilesPanel>,
    id: u64,
    sftp: &Sftp,
    steps: Vec<(Step, Way)>,
    stop: &Cell<bool>,
    cx: &mut AsyncApp,
) -> Result<Vec<Step>, SshError> {
    let mut before = 0;
    let mut refused = Vec::new();
    for (step, way) in steps {
        if stop.get() {
            return Err(SshError::Cancelled);
        }
        let (local, remote) = (step.local.clone(), step.remote.clone());
        if matches!(way, Way::DownloadNew | Way::Download) {
            let parent = local
                .parent()
                .ok_or_else(|| SshError::NotFound(remote.clone()))?
                .to_owned();
            cx.background_spawn(async move { local::check_dir(&parent) })
                .await?;
        } else {
            check_remote_dir(sftp, paths::parent(&remote)).await?;
        }
        let mut transfer = match way {
            Way::DownloadNew => sftp.download_new(remote, local),
            Way::UploadNew => sftp.upload_new(local, remote),
            Way::Download => sftp.download(remote, local),
            Way::Upload => sftp.upload(local, remote),
            Way::UploadInPlace => sftp.upload_in_place(local, remote),
        };
        loop {
            match transfer.events.try_recv() {
                Some(TransferEvent::Progress { done, .. }) => {
                    let _ = this.update(cx, |this, cx| this.progress(id, before + done, cx));
                }
                Some(TransferEvent::Finished { bytes }) => {
                    before += bytes;
                    let _ = this.update(cx, |this, cx| this.progress(id, before, cx));
                    break;
                }
                Some(TransferEvent::Failed(SshError::WouldOverwriteInPlace(_))) => {
                    refused.push(step);
                    break;
                }
                Some(TransferEvent::Failed(error)) => return Err(error),
                None => {
                    if stop.get() {
                        transfer.cancel();
                    }
                    cx.background_executor().timer(POLL).await;
                }
            }
        }
    }
    Ok(refused)
}

impl FilesPanel {
    pub(super) fn add_job(&mut self, kind: TransferKind, name: SharedString, total: u64) -> u64 {
        self.next_job += 1;
        self.jobs.push(Job {
            id: self.next_job,
            info: TransferInfo {
                kind,
                name,
                done: 0,
                total,
                state: TransferState::Running,
            },
            stop: Rc::new(Cell::new(false)),
            refused: Vec::new(),
            _task: None,
        });
        self.next_job
    }

    fn job(&mut self, id: u64) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|job| job.id == id)
    }

    fn progress(&mut self, id: u64, done: u64, cx: &mut Context<Self>) {
        if let Some(job) = self.job(id) {
            job.info.done = done;
            cx.notify();
        }
    }

    fn set_total(&mut self, id: u64, total: u64, cx: &mut Context<Self>) {
        if let Some(job) = self.job(id) {
            job.info.total = total;
            cx.notify();
        }
    }

    pub(super) fn set_job_state(&mut self, id: u64, state: TransferState, cx: &mut Context<Self>) {
        let Some(job) = self.job(id) else {
            return;
        };
        job.info.state = state.clone();
        cx.notify();
        // What went well leaves by itself; problems stay until dismissed.
        if matches!(state, TransferState::Done | TransferState::Cancelled) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let _ = this.update(cx, |this, cx| {
                    this.jobs.retain(|job| job.id != id);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The cross on a line: stops what runs, removes what has ended.
    pub(super) fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        match self.job(id) {
            Some(job) if job.info.state == TransferState::Running => job.stop.set(true),
            _ => self.jobs.retain(|job| job.id != id),
        }
        cx.notify();
    }

    fn finish(&mut self, id: u64, result: Result<Vec<Step>, SshError>, cx: &mut Context<Self>) {
        let state = match result {
            Ok(refused) if refused.is_empty() => TransferState::Done,
            Ok(refused) => {
                if let Some(job) = self.job(id) {
                    job.refused = refused;
                }
                TransferState::NeedsInPlace
            }
            Err(SshError::Cancelled) => TransferState::Cancelled,
            Err(error) => {
                self.note_lost(&error);
                TransferState::Failed(error.to_string())
            }
        };
        if self
            .job(id)
            .is_some_and(|job| job.info.kind == TransferKind::Download)
            && let Some(peer) = self.peer.as_ref().and_then(WeakEntity::upgrade)
        {
            peer.update(cx, |peer, cx| peer.refresh_visible(cx));
        }
        self.set_job_state(id, state, cx);
    }

    /// Asks before files are written straight over the ones on the server.
    pub(super) fn ask_in_place(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.job(id) else {
            return;
        };
        let names: Vec<&str> = job.refused.iter().map(|s| file_name(&s.remote)).collect();
        let what = label_for(&names);
        let this = cx.entity().downgrade();
        let write = Choice::new(
            "in-place",
            t!("Записать напрямую"),
            Look::Danger,
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.write_in_place(id, cx));
            },
        );
        let title = t!("Записать прямо в файл?");
        Question::new(title, vec![Choice::cancel(), write])
            .text(vec![
                t!("{what} нельзя заменить безопасно: рядом не создать временный файл или не сохранить владельца.", what = what)
                .into(),
                t!("Если связь оборвётся во время записи, файл на сервере останется неполным.").into(),
            ])
            .open(window, cx);
    }

    fn write_in_place(&mut self, id: u64, cx: &mut Context<Self>) {
        let sftp = self.sftp.clone();
        let Some(job) = self.job(id) else {
            return;
        };
        let steps = std::mem::take(&mut job.refused);
        let total = steps.iter().map(|s| s.size).sum();
        job.info.state = TransferState::Running;
        job.info.done = 0;
        job.info.total = total;
        let stop = job.stop.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = run_steps(
                &this,
                id,
                &sftp,
                steps.into_iter().map(|s| (s, Way::UploadInPlace)).collect(),
                &stop,
                cx,
            )
            .await;
            let _ = this.update(cx, |this, cx| {
                this.finish(id, result, cx);
                this.refresh(cx);
            });
        });
        if let Some(job) = self.job(id) {
            job._task = Some(task);
        }
        cx.notify();
    }

    pub(super) fn pick_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.tree.target_dir();
        if target.is_empty() || self.disconnected.is_some() {
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t!("Загрузить").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.upload_paths(paths, target, window, cx)
                });
            }
        })
        .detach();
    }

    /// Uploads files and folders into `target`, asking about taken names.
    pub fn upload_paths(
        &mut self,
        local: Vec<PathBuf>,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if local.is_empty() || target.is_empty() || self.disconnected.is_some() {
            return;
        }
        let sftp = self.sftp.clone();
        cx.spawn_in(window, async move |this, cx| {
            let refresh = target.clone();
            let listed = cx
                .background_spawn(async move {
                    let real = sftp.canonicalize(target).await?;
                    Folder::upload(&sftp, &real, local, true).await
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.resolve_folder(
                    Plan {
                        refresh,
                        ..Default::default()
                    },
                    listed,
                    window,
                    cx,
                )
            });
        })
        .detach();
    }

    fn resolve_folder(
        &mut self,
        mut plan: Plan,
        listed: Result<Folder, SshError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match listed {
            Ok(folder) => {
                plan.folder = folder;
                self.resolve(plan, window, cx);
            }
            Err(e) => {
                self.note_lost(&e);
                let kind = if plan.download {
                    TransferKind::Download
                } else {
                    TransferKind::Upload
                };
                self.fail(kind, plan.refresh, e.to_string(), cx);
            }
        }
    }

    fn resolve(&mut self, mut plan: Plan, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(item) = plan.folder.pending.pop_front() {
            let Some(&kind) = plan.folder.taken.get(&plan.key(&item.name)) else {
                plan.settle(item, Decision::Replace);
                continue;
            };
            let can_replace = kind
                == if item.dir {
                    FileKind::Dir
                } else {
                    FileKind::File
                };
            match plan.for_all {
                Some(decision) if decision != Decision::Replace || can_replace => {
                    plan.settle(item, decision)
                }
                _ => return self.ask_taken(plan, item, kind, window, cx),
            }
        }
        // Keep the entire plan behind one dialog. Cancel drops all of it.
        if let Some((index, pair)) = plan.merges.pop_front() {
            plan.group = Some(index);
            let sftp = self.sftp.clone();
            cx.spawn_in(window, async move |this, cx| {
                let listed = cx
                    .background_spawn(Folder::merged(sftp, pair, plan.download))
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.resolve_folder(plan, listed, window, cx)
                });
            })
            .detach();
            return;
        }
        for group in plan.ready {
            if !group.trees.is_empty() || !group.files.is_empty() {
                self.start_group(group, plan.download, plan.refresh.clone(), cx);
            }
        }
    }

    fn ask_taken(
        &mut self,
        plan: Plan,
        item: Item,
        kind: FileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = item.name.clone();
        let dir = item.dir;
        let existing_dir = kind == FileKind::Dir;
        let can_replace = kind == if dir { FileKind::Dir } else { FileKind::File };
        let more = dir || !plan.folder.pending.is_empty() || !plan.merges.is_empty();
        let for_all = Rc::new(Cell::new(false));
        let state = Rc::new(Cell::new(Some((plan, item))));
        let this = cx.entity().downgrade();
        let choice = |id, label, look, decision| {
            let (state, this, for_all) = (state.clone(), this.clone(), for_all.clone());
            Choice::new(id, label, look, move |window, cx| {
                let Some((mut plan, item)) = state.take() else {
                    return;
                };
                if for_all.get() {
                    plan.for_all = Some(decision);
                }
                plan.settle(item, decision);
                let _ = this.update(cx, |this, cx| this.resolve(plan, window, cx));
            })
        };
        let mut choices = vec![Choice::cancel()];
        choices.push(choice(
            "skip",
            t!("Пропустить"),
            Look::Plain,
            Decision::Skip,
        ));
        choices.push(choice(
            "keep-both",
            t!("Сохранить оба"),
            Look::Plain,
            Decision::KeepBoth,
        ));
        if can_replace {
            choices.push(choice(
                "replace",
                t!("Заменить"),
                Look::Primary,
                Decision::Replace,
            ));
        }
        let title = match existing_dir {
            true => t!("Папка «{name}» уже есть", name = name),
            false => t!("Файл «{name}» уже есть", name = name),
        };
        let detail = match (can_replace, dir) {
            (true, true) => {
                t!("Папки объединятся. Для совпадающих имён выбери действие отдельно.")
            }
            (true, false) => t!("«Заменить» запишет новый файл вместо существующего."),
            (false, _) => t!("Заменить нельзя. Выбери другое имя или пропусти этот объект."),
        };
        Question::new(title, choices)
            .body(move |_, cx| {
                let checked = for_all.clone();
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .id(SharedString::from(format!("conflict:{name}")))
                            .test_support()
                            .text_color(cx.theme().muted_foreground)
                            .child(detail),
                    )
                    .children(more.then(|| {
                        Checkbox::new("for-all")
                            .label(t!("Так же для остальных совпадений"))
                            .checked(checked.get())
                            .on_change({
                                let checked = checked.clone();
                                move |value, window, _| {
                                    checked.set(*value);
                                    window.refresh();
                                }
                            })
                    }))
                    .into_any_element()
            })
            .open(window, cx);
    }

    fn start_group(
        &mut self,
        group: Group,
        download: bool,
        refresh: String,
        cx: &mut Context<Self>,
    ) {
        let kind = if download {
            TransferKind::Download
        } else {
            TransferKind::Upload
        };
        let id = self.add_job(kind, group.name.into(), 0);
        let stop = self.jobs.last().map(|j| j.stop.clone()).unwrap_or_default();
        let sftp = self.sftp.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = async {
                let mut steps = group.files;
                for tree in group.trees {
                    if stop.get() {
                        return Err(SshError::Cancelled);
                    }
                    if download {
                        let client = sftp.clone();
                        let walk = async move {
                            remote::walk_remote(&client, &tree.remote, WALK_LIMIT).await
                        };
                        let listing = unless_stopped(walk, &stop, cx).await?;
                        if listing.len() >= WALK_LIMIT {
                            return Err(SshError::Local(t!(
                                "в папке больше {WALK_LIMIT} объектов, скачайте её по частям",
                                WALK_LIMIT = WALK_LIMIT
                            )));
                        }
                        let (folders, files) = plan_folder(&listing, &tree.local);
                        cx.background_spawn(async move {
                            for folder in folders {
                                if let Some(parent) = folder.parent() {
                                    local::check_dir(parent)?;
                                }
                                std::fs::create_dir(folder).map_err(local_error)?;
                            }
                            Ok::<_, SshError>(())
                        })
                        .await?;
                        steps.extend(files.into_iter().map(|s| (s, Way::DownloadNew)));
                    } else {
                        let target = paths::parent(&tree.remote).to_owned();
                        let walked = cx
                            .background_spawn(async move {
                                remote::walk_local(&tree.local, file_name(&tree.remote))
                            })
                            .await
                            .map_err(local_error)?;
                        for item in walked {
                            if stop.get() {
                                return Err(SshError::Cancelled);
                            }
                            let remote = join(&target, &item.relative);
                            if item.dir {
                                check_remote_dir(&sftp, paths::parent(&remote)).await?;
                                sftp.create_dir(remote).await?;
                            } else {
                                steps.push((
                                    Step {
                                        local: item.path,
                                        remote,
                                        size: item.size,
                                    },
                                    Way::UploadNew,
                                ));
                            }
                        }
                    }
                }
                let total = steps.iter().map(|(s, _)| s.size).sum();
                let _ = this.update(cx, |this, cx| this.set_total(id, total, cx));
                run_steps(&this, id, &sftp, steps, &stop, cx).await
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.finish(id, result, cx);
                if !download {
                    this.reload(&refresh, cx);
                }
            });
        });
        if let Some(job) = self.job(id) {
            job._task = Some(task);
        }
        cx.notify();
    }

    /// Asks where to save the selection.
    pub(super) fn pick_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.tree.selected_roots();
        if self.disconnected.is_some() {
            return;
        }
        match items.as_slice() {
            [] => {}
            [one] if !one.opens_as_dir() => self.download_file(one.path.clone(), window, cx),
            _ => {
                let picked = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(t!("Скачать сюда").into()),
                });
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(Ok(Some(mut folders))) = picked.await
                        && let Some(folder) = folders.pop()
                    {
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.download_selection(
                                items,
                                local::resolve(&folder.to_string_lossy(), "/", "/"),
                                window,
                                cx,
                            )
                        });
                    }
                })
                .detach();
            }
        }
    }

    /// Asks for a name and saves one file from the server under it.
    pub fn download_file(&mut self, path: String, _window: &mut Window, cx: &mut Context<Self>) {
        let suggested = paths::safe_local_name(file_name(&path));
        let picked = cx.prompt_for_new_path(&downloads_dir(), Some(&suggested));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(local))) = picked.await {
                let _ = this.update(cx, |this, cx| this.download_to(path, local, cx));
            }
        })
        .detach();
    }

    /// The native save dialog has already confirmed an existing file. A free
    /// name still requires no-clobber publication at the end of the transfer.
    pub fn download_to(&mut self, path: String, local: PathBuf, cx: &mut Context<Self>) {
        let name = SharedString::from(file_name(&path).to_string());
        let id = self.add_job(TransferKind::Download, name, 0);
        let stop = self.jobs.last().map(|j| j.stop.clone()).unwrap_or_default();
        let sftp = self.sftp.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = async {
                let (local, way) = cx
                    .background_spawn(async move {
                        let parent = local
                            .parent()
                            .ok_or_else(|| SshError::NotFound(local.display().to_string()))?;
                        let name = local
                            .file_name()
                            .ok_or_else(|| SshError::NotFound(local.display().to_string()))?;
                        let local = local::destination(parent)?.join(name);
                        let way = match std::fs::symlink_metadata(&local) {
                            Ok(meta) if meta.is_file() => Way::Download,
                            Ok(_) => {
                                return Err(SshError::Local(
                                    t!("Нельзя записать файл по ссылке").into(),
                                ));
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Way::DownloadNew,
                            Err(e) => return Err(local_error(e)),
                        };
                        Ok::<_, SshError>((local, way))
                    })
                    .await?;
                let size = remote::resolve_link(&sftp, &path).await?.size;
                let _ = this.update(cx, |this, cx| this.set_total(id, size, cx));
                let step = Step {
                    local,
                    remote: path,
                    size,
                };
                run_steps(&this, id, &sftp, vec![(step, way)], &stop, cx).await
            }
            .await;
            let _ = this.update(cx, |this, cx| this.finish(id, result, cx));
        });
        if let Some(job) = self.job(id) {
            job._task = Some(task);
        }
        cx.notify();
    }

    pub(super) fn download_selection(
        &mut self,
        items: Vec<Rc<FileEntry>>,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disconnected.is_some() || items.is_empty() || target.is_empty() {
            return;
        }
        let entries = items.into_iter().map(|e| (*e).clone()).collect();
        let path = local::native(&target);
        cx.spawn_in(window, async move |this, cx| {
            let listed = cx
                .background_spawn(async move {
                    let real = local::destination(&path)?;
                    Folder::download(&real, entries, true)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.resolve_folder(
                    Plan {
                        download: true,
                        refresh: target,
                        ..Default::default()
                    },
                    listed,
                    window,
                    cx,
                )
            });
        })
        .detach();
    }

    pub(super) fn count_inside(
        &mut self,
        folders: Vec<Rc<FileEntry>>,
        plain: usize,
        count: Rc<Cell<Option<usize>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sftp = self.sftp.clone();
        cx.spawn_in(window, async move |_, cx| {
            let mut total = plain;
            for folder in folders {
                let left = COUNT_LIMIT.saturating_sub(total);
                // A folder that cannot be read counts as itself.
                let inside = remote::walk_remote(&sftp, &folder.path, left).await;
                total += 1 + inside.map_or(0, |list| list.len());
                if total >= COUNT_LIMIT {
                    break;
                }
            }
            count.set(Some(total));
            let _ = cx.update(|window, _| window.refresh());
        })
        .detach();
    }

    pub(super) fn delete(
        &mut self,
        items: Vec<Rc<FileEntry>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names: Vec<&str> = items.iter().map(|e| e.name.as_str()).collect();
        let id = self.add_job(TransferKind::Delete, label_for(&names), items.len() as u64);
        let stop = self.jobs.last().map(|j| j.stop.clone()).unwrap_or_default();
        let sftp = self.sftp.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut result = Ok(Vec::new());
            for (at, entry) in items.iter().enumerate() {
                if stop.get() {
                    result = Err(SshError::Cancelled);
                    break;
                }
                // A link is removed as a link; what it points to stays.
                let removed = match entry.kind {
                    FileKind::Dir => {
                        let work = sftp.remove_dir(entry.path.clone(), true);
                        unless_stopped(work, &stop, cx).await
                    }
                    _ => sftp.remove_file(entry.path.clone()).await,
                };
                match removed {
                    Ok(()) => {
                        let _ = this.update(cx, |this, cx| {
                            this.tree.removed(&entry.path);
                            this.progress(id, at as u64 + 1, cx);
                        });
                    }
                    Err(error) => {
                        result = Err(error);
                        break;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                // A folder may be left half empty after a failure.
                if result.is_err() {
                    this.refresh(cx);
                }
                this.finish(id, result, cx);
            });
        });
        if let Some(job) = self.job(id) {
            job._task = Some(task);
        }
        cx.notify();
    }
}
