use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::Context;

use crate::app::CropPreview;

const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Run `work` on a worker thread and hand its result back to the UI thread.
///
/// The UI thread only ever polls a slot, so no click handler or render pass
/// blocks on a child process (`ffmpeg`, `ffprobe`, `pipenv`, ...).
pub(crate) fn run<T, W, A>(cx: &mut Context<CropPreview>, work: W, apply: A)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    A: FnOnce(&mut CropPreview, T, &mut Context<CropPreview>) + 'static,
{
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let worker = slot.clone();
    std::thread::spawn(move || {
        let value = work();
        if let Ok(mut guard) = worker.lock() {
            *guard = Some(value);
        }
    });
    take_when_ready(cx, slot, apply);
}

/// Run `work` on a worker thread, letting it publish progress through the
/// callback it receives, and apply every published value on the UI thread.
/// Polling stops once the worker returns and its last value has been applied.
/// Values published faster than the poll interval are coalesced.
pub(crate) fn run_streaming<T, W, A>(cx: &mut Context<CropPreview>, work: W, apply: A)
where
    T: Send + 'static,
    W: FnOnce(&mut dyn FnMut(T)) + Send + 'static,
    A: FnMut(&mut CropPreview, T, &mut Context<CropPreview>) + 'static,
{
    let slot: Arc<Mutex<Option<T>>> = Arc::new(Mutex::new(None));
    let done = Arc::new(AtomicBool::new(false));
    let worker_slot = slot.clone();
    let worker_done = done.clone();
    std::thread::spawn(move || {
        {
            let mut report = |value: T| {
                if let Ok(mut guard) = worker_slot.lock() {
                    *guard = Some(value);
                }
            };
            work(&mut report);
        }
        worker_done.store(true, Ordering::SeqCst);
    });

    let view = cx.entity();
    let mut apply = apply;
    cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
        let app = async_cx.clone();
        async move {
            loop {
                gpui::Timer::after(POLL_INTERVAL).await;
                let pending = { slot.lock().ok().and_then(|mut guard| guard.take()) };
                let finished = done.load(Ordering::SeqCst);
                let Some(value) = pending else {
                    if finished {
                        break;
                    }
                    continue;
                };
                let applied = app
                    .update(|cx| {
                        view.update(cx, |this, cx| {
                            apply(this, value, cx);
                            cx.notify();
                        })
                    })
                    .is_ok();
                if !applied || finished {
                    break;
                }
            }
        }
    })
    .detach();
}

/// Poll `slot` from the foreground executor until the worker fills it, then
/// apply the value once. Stops quietly if the view has gone away.
pub(crate) fn take_when_ready<T, A>(
    cx: &mut Context<CropPreview>,
    slot: Arc<Mutex<Option<T>>>,
    apply: A,
) where
    T: Send + 'static,
    A: FnOnce(&mut CropPreview, T, &mut Context<CropPreview>) + 'static,
{
    let view = cx.entity();
    let mut apply = Some(apply);
    cx.spawn(move |_weak, async_cx: &mut gpui::AsyncApp| {
        let app = async_cx.clone();
        async move {
            loop {
                gpui::Timer::after(POLL_INTERVAL).await;
                let ready = { slot.lock().ok().and_then(|mut guard| guard.take()) };
                let Some(value) = ready else {
                    continue;
                };
                let Some(apply) = apply.take() else {
                    break;
                };
                let applied = app
                    .update(|cx| {
                        view.update(cx, |this, cx| {
                            apply(this, value, cx);
                            cx.notify();
                        })
                    })
                    .is_ok();
                if !applied {
                    break;
                }
                break;
            }
        }
    })
    .detach();
}
