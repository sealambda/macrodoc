// SPDX-License-Identifier: MPL-2.0

//! Persistent work-stealing CPU worker pool shared by tile processing and MRC layer encoding.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

static WORKER_INIT_HOOK: OnceLock<fn()> = OnceLock::new();

/// Registers an optional platform hook run once at startup on each persistent tile worker thread
/// (e.g. `pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0)` on Apple platforms).
pub fn register_worker_init_hook(hook: fn()) {
    WORKER_INIT_HOOK.set(hook).ok();
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn wait_unpoisoned<'a, T>(
    cv: &Condvar,
    guard: std::sync::MutexGuard<'a, T>,
) -> std::sync::MutexGuard<'a, T> {
    cv.wait(guard)
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn worker_loop(state: &WorkerQueue) {
    if let Some(hook) = WORKER_INIT_HOOK.get() {
        hook();
    }
    let (lock, cv) = &**state;
    loop {
        let task = {
            let mut q = lock_unpoisoned(lock);
            while q.is_empty() {
                q = wait_unpoisoned(cv, q);
            }
            q.pop_front()
        };
        if let Some(job) = task {
            job();
        }
    }
}

fn steal_batch_items<T, R, F>(
    items: &[Mutex<Option<T>>],
    results: &Mutex<Vec<Option<R>>>,
    next_idx: &AtomicUsize,
    done_count: &(Mutex<usize>, Condvar),
    f: &F,
) where
    F: Fn(T) -> R,
{
    let total = items.len();
    loop {
        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
        if idx >= total {
            break;
        }
        let Some(val) = lock_unpoisoned(&items[idx]).take() else {
            continue;
        };
        let out = f(val);
        lock_unpoisoned(results)[idx] = Some(out);
        let (lock, cv) = done_count;
        let mut done = lock_unpoisoned(lock);
        *done += 1;
        if *done == total {
            cv.notify_one();
        }
    }
}

type WorkerTask = Box<dyn FnOnce() + Send + 'static>;
type WorkerQueue = Arc<(Mutex<VecDeque<WorkerTask>>, Condvar)>;

struct PersistentWorkerPool {
    state: WorkerQueue,
}

impl PersistentWorkerPool {
    fn global() -> &'static Self {
        static POOL: OnceLock<PersistentWorkerPool> = OnceLock::new();
        POOL.get_or_init(|| {
            let num_workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(2)
                .clamp(2, 8)
                .saturating_sub(1)
                .max(1);
            let state: WorkerQueue =
                Arc::new((Mutex::new(VecDeque::<WorkerTask>::new()), Condvar::new()));
            for idx in 0..num_workers {
                let st = Arc::clone(&state);
                drop(
                    std::thread::Builder::new()
                        .name(format!("macrodoc-tile-w{idx}"))
                        .spawn(move || worker_loop(&st)),
                );
            }
            Self { state }
        })
    }

    fn execute_batch<T, R, F>(&self, items: Vec<T>, f: F) -> Vec<R>
    where
        T: Send + 'static,
        R: Send + 'static,
        F: Fn(T) -> R + Send + Sync + 'static,
    {
        let total = items.len();
        if total == 0 {
            return Vec::new();
        }
        if total == 1 {
            return items.into_iter().map(f).collect();
        }

        let f = Arc::new(f);
        let items: Arc<Vec<Mutex<Option<T>>>> =
            Arc::new(items.into_iter().map(|it| Mutex::new(Some(it))).collect());
        let results: Arc<Mutex<Vec<Option<R>>>> =
            Arc::new(Mutex::new((0..total).map(|_| None).collect()));
        let next_idx = Arc::new(AtomicUsize::new(0));
        let done_count = Arc::new((Mutex::new(0usize), Condvar::new()));

        let dispatch_workers = (total - 1).min(7);
        {
            let (q_lock, q_cv) = &*self.state;
            let mut q = lock_unpoisoned(q_lock);
            for _ in 0..dispatch_workers {
                let items_c = Arc::clone(&items);
                let results_c = Arc::clone(&results);
                let next_c = Arc::clone(&next_idx);
                let done_c = Arc::clone(&done_count);
                let f_c = Arc::clone(&f);
                q.push_back(Box::new(move || {
                    steal_batch_items(&items_c, &results_c, &next_c, &done_c, &*f_c);
                }));
            }
            q_cv.notify_all();
        }

        // Calling thread participates in dynamic work stealing so heterogeneous cores stay balanced.
        steal_batch_items(&items, &results, &next_idx, &done_count, &*f);

        {
            let (lock, cv) = &*done_count;
            let mut done = lock_unpoisoned(lock);
            while *done < total {
                done = wait_unpoisoned(cv, done);
            }
        }

        lock_unpoisoned(&results).drain(..).flatten().collect()
    }
}

/// Runs independent work items in parallel on a persistent, zero-spawn worker pool with dynamic
/// work stealing, preserving input order in the returned `Vec`.
pub fn run_parallel_jobs<T, R, F>(items: Vec<T>, f: F) -> Vec<R>
where
    T: Send + 'static,
    R: Send + 'static,
    F: Fn(T) -> R + Send + Sync + 'static,
{
    PersistentWorkerPool::global().execute_batch(items, f)
}
