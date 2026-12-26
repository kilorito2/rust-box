//! A cycle: brings the server's changes, compares and transfers.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustbox_api::{Entry, code};
use tokio::task::{JoinSet, spawn_blocking};
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::core::{Core, Task};
use crate::decide::{Action, Base};
use crate::fault::Fault;
use crate::files::{Content, Folder, Staged};
use crate::remote::{Remote, panicked};
use crate::status::Shared;

/// Files transferred at the same time.
const TRANSFERS: usize = 4;
/// With small files, most of the time goes in waiting for the other end and for the disk.
const SMALL_TRANSFERS: usize = 48;
const SMALL: i64 = 256 << 10;

/// What a cycle needs. Work on the folder goes on in its own thread even if the cycle is
/// dropped: `stop`, canceled then, keeps whatever was still waiting from starting. What
/// was already running finishes whole.
#[derive(Clone)]
pub struct Cycle {
    pub core: Arc<Mutex<Core>>,
    pub folder: Arc<Folder>,
    pub remote: Remote,
    pub shared: Arc<Shared>,
    pub stop: CancellationToken,
}

/// The result of a transfer, not recorded yet.
enum Moved {
    Uploaded(Entry),
    Downloaded(Staged),
}

/// What a reconciliation found out.
pub struct Reconciled {
    /// There is work left that should be resumed right away.
    pub again: bool,
    /// How long walking the folder took.
    pub took: Duration,
    /// It's waiting for an answer.
    pub held: bool,
}

impl Cycle {
    pub async fn with_core<T: Send + 'static>(&self, work: impl FnOnce(&mut Core) -> Result<T, Fault> + Send + 'static) -> Result<T, Fault> {
        let (core, stop) = (self.core.clone(), self.stop.clone());
        let work = move || {
            let mut core = core.lock().unwrap_or_else(PoisonError::into_inner);
            if stop.is_cancelled() { Err(Fault::Canceled) } else { work(&mut core) }
        };
        spawn_blocking(work).await.map_err(panicked)?
    }

    /// Brings the server's changes and tells whether there were any.
    pub async fn pull(&self) -> Result<bool, Fault> {
        let mut cursor = self.with_core(|core| Ok(core.cursor())).await?;
        let mut changed = false;
        loop {
            let page = match self.remote.changes(cursor).await {
                Err(e) if e.has_code(code::UNAUTHORIZED) => return Err(Fault::Fatal(Error::Unlinked)),
                page => page?,
            };
            let learned = self.with_core(|core| core.learn_page(page)).await?;
            changed |= learned.changed;
            cursor = learned.cursor;
            if !learned.more {
                return Ok(changed);
            }
        }
    }

    pub async fn reconcile(&self) -> Result<Reconciled, Fault> {
        let stop = self.stop.clone();
        let cutter = self.remote.cutter_to_send().await;
        let plan = self.with_core(move |core| core.plan(cutter.as_ref(), &stop)).await?;
        let (mut again, took, held) = (plan.again, plan.took, plan.held.is_some());
        self.shared.set_held(plan.held);
        if held {
            return Ok(Reconciled { again, took, held });
        }
        self.shared.start(plan.tasks.iter().map(|t| t.action), plan.later);
        let _finish = Finish(&self.shared);
        let (moves, rest): (Vec<_>, Vec<_>) = plan.tasks.into_iter().map(Arc::new).partition(|t| t.transfers());
        for t in rest {
            let result = self.run(&t).await;
            if self.settle(&t, &mut again, result)?.is_break() {
                return Ok(Reconciled { again, took, held });
            }
        }
        // Downloads first: they may set aside a file that then uploads under another name.
        let (up, down): (Vec<_>, Vec<_>) = moves.into_iter().partition(|t| t.action == Action::Upload);
        for tasks in [down, up] {
            if self.transfer(tasks, &mut again).await?.is_break() {
                break;
            }
        }
        Ok(Reconciled { again, took, held })
    }

    /// Records how a task ended. `Break` cuts the cycle short.
    fn settle(&self, t: &Task, again: &mut bool, result: Result<bool, Fault>) -> Result<ControlFlow<()>, Fault> {
        match result {
            Ok(redo) => {
                *again |= redo;
                self.shared.done(t.action);
            }
            Err(Fault::Replan) => {
                *again = true;
                return Ok(ControlFlow::Break(()));
            }
            Err(e @ (Fault::Canceled | Fault::Unreachable(_) | Fault::Fatal(_))) => return Err(e),
            Err(e) if e.has_code(code::UNAUTHORIZED) => return Err(Fault::Fatal(Error::Unlinked)),
            // Another device got there first: compare again.
            Err(e) if e.has_code(code::VERSION_CONFLICT) || e.has_code(code::NOT_FOUND) => *again = true,
            Err(e) => self.shared.report(&t.key, &t.path, &e),
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Executes the tasks that don't transfer content.
    async fn run(&self, t: &Arc<Task>) -> Result<bool, Fault> {
        let task = t.clone();
        match t.action {
            Action::DeleteRemote => {
                if !self.with_core(move |core| core.still_gone(&task)).await? {
                    return Ok(true);
                }
                let (task, remote) = (t.clone(), t.remote()?);
                let e = match self.remote.delete(remote).await {
                    // Another device put something inside: the folder comes back with it.
                    Err(e) if e.has_code(code::PATH_COLLISION) => return Ok(false),
                    e => e?,
                };
                self.with_core(move |core| core.deleted(&task, e)).await?;
                Ok(false)
            }
            Action::Upload => {
                let e = self.write(t).await?;
                self.with_core(move |core| core.uploaded(&task, e)).await?;
                Ok(false)
            }
            _ => self.with_core(move |core| core.run(&task)).await,
        }
    }

    /// Moves content over several connections at once. Only the network part is parallel:
    /// the folder and the state are touched one task at a time, as each transfer finishes.
    pub async fn transfer(&self, tasks: Vec<Arc<Task>>, again: &mut bool) -> Result<ControlFlow<()>, Fault> {
        let mut tasks = tasks.into_iter().peekable();
        let mut running = JoinSet::new(); // dropping it cancels those on their way
        let mut by_id = HashMap::new();
        loop {
            let large = by_id.values().filter(|t: &&Arc<Task>| t.size() > SMALL).count();
            let room = |t: &Arc<Task>| running.len() < if large == 0 && t.size() <= SMALL { SMALL_TRANSFERS } else { TRANSFERS };
            if let Some(t) = tasks.next_if(room) {
                let id = running.spawn(self.clone().transfer_one(t.clone())).id();
                by_id.insert(id, t);
                continue;
            }
            let Some(done) = running.join_next_with_id().await else { return Ok(ControlFlow::Continue(())) };
            let (id, result) = match done {
                Ok((id, result)) => (id, result),
                Err(e) => (e.id(), Err(panicked(e))),
            };
            let Some(t) = by_id.remove(&id) else { continue };
            let result = self.record(&t, result).await;
            let settled = self.settle(&t, again, result);
            if !matches!(settled, Ok(ControlFlow::Continue(()))) {
                running.shutdown().await;
                return settled;
            }
        }
    }

    /// The network part of a task.
    async fn transfer_one(self, t: Arc<Task>) -> Result<Moved, Fault> {
        self.shared.working(&t.path);
        let task = t.clone();
        if t.action == Action::Upload {
            return self.write(&t).await.map(Moved::Uploaded);
        }
        let remote = t.remote()?;
        if let Some(trashed) = self.with_core(move |core| Ok(core.in_trash(&task.remote()?.sha256))).await? {
            let want = Content { base: Base { version: remote.version, hash: remote.sha256.clone() }, mtime: remote.mtime };
            let (folder, stop) = (self.folder.clone(), self.stop.clone());
            if let Some(staged) = spawn_blocking(move || folder.reuse(&trashed, &want, &stop)).await.map_err(panicked)? {
                return Ok(Moved::Downloaded(staged));
            }
        }
        self.remote.download(self.folder.clone(), remote, t.old(), &self.stop).await.map(Moved::Downloaded)
    }

    /// Writes what is here to the server.
    async fn write(&self, t: &Arc<Task>) -> Result<Entry, Fault> {
        match self.write_once(t).await {
            Err(e) if e.has_code(code::FOLDER_MISSING) => {}
            result => return result,
        }
        // Without knowing its name, the server can't bring back a folder that another
        // device deleted.
        let task = t.clone();
        for (folder, base) in self.with_core(move |core| Ok(core.missing_parents(&task.path))).await? {
            let e = self.remote.put(base, &folder).await?;
            self.with_core(move |core| {
                core.learn(e);
                Ok(())
            })
            .await?;
        }
        self.write_once(t).await
    }

    async fn write_once(&self, t: &Arc<Task>) -> Result<Entry, Fault> {
        let (base, local, task) = (t.base_version(), t.local()?, t.clone());
        if local.found.is_dir {
            return self.remote.put(base, local).await;
        }
        if self.with_core(move |core| Ok(core.try_link(task.local()?))).await? {
            match self.remote.put(base, local).await {
                Err(e) if e.has_code(code::CONTENT_MISSING) => {}
                e => return e,
            }
        }
        self.remote.upload(self.folder.clone(), &local.found.path, base, local, &self.stop).await
    }

    /// Publishes and records the result of a transfer.
    async fn record(&self, t: &Arc<Task>, moved: Result<Moved, Fault>) -> Result<bool, Fault> {
        let t = t.clone();
        let changed = |e: &Fault| matches!(e, Fault::Changing) || e.is_missing_file() || e.has_code(code::HASH_MISMATCH);
        match moved {
            Ok(Moved::Uploaded(e)) => self.with_core(move |core| core.uploaded(&t, e)).await.map(|()| false),
            Ok(Moved::Downloaded(staged)) => self.with_core(move |core| core.place(&t, &staged)).await,
            Err(e) if t.action == Action::Upload && changed(&e) => {
                self.with_core(move |core| {
                    core.changed(&t);
                    Ok(true)
                })
                .await
            }
            Err(e) => Err(e),
        }
    }
}

/// Even if the cycle is dropped, nothing is being transferred anymore.
struct Finish<'a>(&'a Shared);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}
