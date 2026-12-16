//! The running title, process-wide: the binder its images bind through, and its executable. The
//! Core's own implementations of Windows functions (the loader functions first) answer from here,
//! since a title calls them as plain functions with no context of ours.
//!
//! Loading and starting title DLLs happens under the title's own loader lock, one thread at a time.
//! It is reentrant, because a `DllMain` may load another DLL, and each image's start is recorded
//! before its `DllMain` runs, so a nested load never starts it twice. It is not the host's loader
//! lock: binding loads host modules, and the host's `LoadLibrary` waits for every thread that is
//! starting, which waits for the host's lock. A thread that starts while a DLL starts (a
//! `DllMain` starting a worker, say) gets that DLL's thread calls once it has started, before the
//! thread's own code runs, when the thread is the title's (`CreateThread`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::ThreadId;

use xsemu_loader::ExportTable;

use crate::Binder;
use crate::start::{Image, assign_tls, attach, started, starting};

pub struct Title {
    pub binder: Binder,
    exe: OnceLock<Exe>,
    lock: LoadLock,
    /// Each started image by base: `Ok` once its start began, the reason when it refused.
    started: Mutex<HashMap<u64, Result<(), String>>>,
}

/// The title's executable, once mapped.
#[derive(Clone, Debug)]
pub struct Exe {
    pub path: PathBuf,
    pub base: u64,
    /// Its size in memory.
    pub len: u64,
    pub exports: ExportTable,
}

static TITLE: OnceLock<Title> = OnceLock::new();

/// Makes `binder` the process's title. A process runs one title; a second call is refused.
pub fn install(binder: Binder) -> Result<&'static Title, String> {
    let mut fresh = Some(Title { binder, exe: OnceLock::new(), lock: LoadLock::default(), started: Mutex::default() });
    let title = TITLE.get_or_init(|| fresh.take().expect("taken once"));
    xsemu_memory::pages::install(crate::xmem::remap);
    xsemu_memory::pages::install_reserver(crate::xmem::reserver());
    xsemu_memory::title_alloc::install(crate::xmem::title_alloc_hooks());
    xsemu_telemetry::thread::name_places(place);
    if fresh.is_some() { Err("a title is already installed".into()) } else { Ok(title) }
}

pub fn get() -> Option<&'static Title> {
    TITLE.get()
}

/// Where `at` is in the title's images: the image's file name and the offset in it.
pub fn place(at: u64) -> Option<String> {
    let title = get()?;
    let exe = title.exe().filter(|e| (e.base..e.base + e.len).contains(&at));
    match exe {
        Some(e) => Some(format!("{}+{:#x}", e.path.file_name()?.to_string_lossy(), at - e.base)),
        None => title.binder.title().place(at),
    }
}

impl Title {
    pub fn set_exe(&self, exe: Exe) {
        let _ = self.exe.set(exe);
    }

    pub fn exe(&self) -> Option<&Exe> {
        self.exe.get()
    }

    /// Loads a DLL the title ships, as `LoadLibrary` does: mapped and bound if nothing loaded it
    /// yet, then every image not started yet gets its TLS (on threads already running too) and its
    /// start-up calls, each after the DLLs it imports from. A DLL that refused to start stays
    /// refused.
    pub fn load_dll(&self, module: &str) -> Result<u64, String> {
        self.binder.title().host_imports(module).iter().for_each(|m| crate::host::warm(m));
        let _held = self.lock.enter();
        let loaded = self.binder.title().ensure(&self.binder, module);
        self.start_pending();
        let base = loaded?;
        match self.refused(base) {
            Some(why) => Err(why),
            None => Ok(base),
        }
    }

    /// Starts the title's executable, as Windows starts a process: first every DLL loaded while its
    /// imports were bound, each after the DLLs it imports from, then the executable's own TLS and
    /// TLS callbacks. Its entry point is the caller's to run. Fails, as the process start would,
    /// when a DLL the executable imports failed to load or start.
    pub fn start_exe(&self, exe: Image) -> Result<(), String> {
        let _held = self.lock.enter();
        self.start_pending();
        let dlls = self.binder.title();
        if let Some((module, why)) = exe.imports.iter().find_map(|m| dlls.failed(m).map(|why| (m, why))) {
            return Err(format!("{}: {module} failed to load or start: {why}", exe.name));
        }
        assign_tls(std::slice::from_ref(&exe)).map_err(|e| format!("{}: {e}", exe.name))?;
        self.state().insert(exe.base, Ok(()));
        starting(exe.base);
        let attached = attach(std::slice::from_ref(&exe));
        started(&exe, attached.is_ok());
        attached
    }

    /// Runs `f` under the title's loader lock, then starts any image it loaded (a forwarder can load a DLL).
    pub fn locked<T>(&self, f: impl FnOnce() -> T) -> T {
        let _held = self.lock.enter();
        let out = f();
        self.start_pending();
        out
    }

    /// Starts every loaded image that hasn't started yet, each after the DLLs it imports from. An
    /// image that imports from a DLL that failed or refused is refused too, as Windows fails its
    /// load. A refused DLL gives out nothing more: no handle, no exports to later bindings.
    /// Called under the title's loader lock.
    fn start_pending(&self) {
        let dlls = self.binder.title();
        let pending: Vec<_> = {
            let mut started = self.state();
            let pending: Vec<_> = dlls.images().into_iter().filter(|i| !started.contains_key(&i.base)).collect();
            for i in &pending {
                started.insert(i.base, Ok(()));
            }
            pending
        };
        let refuse = |image: &crate::start::Image, why: String| {
            dlls.refuse(&image.name, &why);
            self.state().insert(image.base, Err(why));
        };
        if let Err(e) = assign_tls(&pending) {
            for image in &pending {
                refuse(image, e.to_string());
            }
            return;
        }
        for image in &pending {
            if let Some(dependency) = image.imports.iter().find(|m| dlls.failed(m).is_some()) {
                refuse(image, format!("{}: {dependency} failed to load or start", image.name));
            } else {
                starting(image.base);
                let attached = attach(std::slice::from_ref(image));
                started(image, attached.is_ok());
                if let Err(e) = attached {
                    refuse(image, e);
                }
            }
        }
    }

    /// Gives a title thread the thread calls of the images that were starting as it started, once
    /// they have: such a thread waits for them here, before its own code runs.
    pub fn thread_started(&self) {
        if crate::start::missed() {
            let _held = self.lock.enter();
            crate::start::catch_up();
        }
    }

    /// Why the image at `base` refused to start, if it did.
    pub fn refused(&self, base: u64) -> Option<String> {
        self.state().get(&base).and_then(|r| r.clone().err())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Result<(), String>>> {
        self.started.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The title's loader lock, which one thread may take again while it holds it. The host's loader
/// never takes it. A host load waits for starting threads, whose thread calls may run title code
/// that waits for this lock, so the host modules a `LoadLibrary` or `GetProcAddress` from outside it
/// needs are loaded first ([`crate::host::warm`]). Calls made under it (from a `DllMain` or TLS
/// callback, or a title DLL's export forwarded to a host module not loaded yet) and DLLs whose
/// imports can't be read ahead can still make a host load while it is held.
#[derive(Default)]
struct LoadLock {
    /// The holder and how many times it took the lock.
    owner: Mutex<(Option<ThreadId>, u32)>,
    free: Condvar,
}

/// The title's loader lock, held by this thread until dropped.
struct LoadHeld<'a> {
    lock: &'a LoadLock,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl LoadLock {
    fn enter(&self) -> LoadHeld<'_> {
        let me = std::thread::current().id();
        let mut owner = self.owner.lock().unwrap_or_else(|e| e.into_inner());
        while owner.0.is_some_and(|holder| holder != me) {
            owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
        }
        *owner = (Some(me), owner.1 + 1);
        LoadHeld { lock: self, _not_send: std::marker::PhantomData }
    }
}

impl Drop for LoadHeld<'_> {
    fn drop(&mut self) {
        let mut owner = self.lock.owner.lock().unwrap_or_else(|e| e.into_inner());
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.lock.free.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loader_lock_is_reentrant_exclusive_and_not_the_hosts() {
        let lock = std::sync::Arc::new(LoadLock::default());
        let outer = lock.enter();
        let inner = lock.enter();
        let host = std::thread::spawn(|| drop(crate::start::LoaderLock.enter()));
        assert!(host.join().is_ok(), "the host's loader lock stays free, so starting threads aren't held up");
        let other = std::sync::Arc::clone(&lock);
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            let _h = other.enter();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err(), "another thread waits");
        drop(inner);
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err(), "still held once");
        drop(outer);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        t.join().unwrap();
    }
}
