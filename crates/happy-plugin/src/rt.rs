//! What `plugin!` expands to. Not for plugins to call.
//!
//! The host drives the plugin: it gives one [`Event`], the plugin runs until it can only wait, and
//! returns its new requests. Between events no code of the plugin is on any stack, so a waiting
//! call costs the host only the plugin's memory.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::task::{Context, Poll, Wake, Waker};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::protocol::{Event, EventKind, Operation, Output, Reply, Request, Setup, Step};
use crate::{Error, Result};

pub type Task = Pin<Box<dyn Future<Output = Result<Value>>>>;

enum Waiting {
    Sent(Option<Waker>),
    Answered(Reply),
}

#[derive(Default)]
struct Runtime {
    now: u64,
    redirect_uri: Option<String>,
    last_id: u32,
    waiting: BTreeMap<u32, Waiting>,
    output: Output,
    /// The last output as the host reads it, which must stay until the next event.
    sent: Vec<u8>,
}

thread_local! {
    static RUNTIME: RefCell<Runtime> = RefCell::default();
    static TASK: RefCell<Option<Task>> = const { RefCell::new(None) };
}

fn runtime<T>(with: impl FnOnce(&mut Runtime) -> T) -> T {
    RUNTIME.with_borrow_mut(with)
}

pub fn now() -> u64 {
    runtime(|rt| rt.now)
}

pub fn redirect_uri() -> Option<String> {
    runtime(|rt| rt.redirect_uri.clone())
}

pub fn log(message: String) {
    runtime(|rt| rt.output.logs.push(message));
}

/// Asks the host. Sent when first polled; dropped before the answer, it is canceled.
pub async fn host<T: DeserializeOwned>(operation: Operation) -> Result<T> {
    match ask(operation).await {
        Reply::Ok(value) => Ok(serde_json::from_value(value)?),
        Reply::Error(message) => Err(Error::new(message)),
    }
}

fn ask(operation: Operation) -> Answer {
    runtime(|rt| {
        rt.last_id += 1;
        let id = rt.last_id;
        rt.output.requests.push(Request { id, operation });
        rt.waiting.insert(id, Waiting::Sent(None));
        Answer { id }
    })
}

/// A lock on a managed secret, let go of when dropped.
pub struct Lock {
    id: u32,
}

pub async fn lock(name: &str) -> Result<Lock> {
    let answer = ask(Operation::ManagedLock { name: name.into() });
    // Made first, so the lock is let go of even when this is dropped as the answer comes.
    let lock = Lock { id: answer.id };
    match answer.await {
        Reply::Ok(_) => Ok(lock),
        Reply::Error(message) => Err(Error::new(message)),
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // The host ignores one it does not know.
        runtime(|rt| rt.output.cancel.push(self.id));
    }
}

struct Answer {
    id: u32,
}

impl Future for Answer {
    type Output = Reply;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Reply> {
        runtime(|rt| match rt.waiting.remove(&self.id) {
            Some(Waiting::Answered(reply)) => Poll::Ready(reply),
            _ => {
                let waker = Some(cx.waker().clone());
                rt.waiting.insert(self.id, Waiting::Sent(waker));
                Poll::Pending
            }
        })
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        runtime(|rt| {
            if let Some(Waiting::Sent(_)) = rt.waiting.remove(&self.id) {
                let unsent = rt.output.requests.iter().position(|r| r.id == self.id);
                match unsent {
                    Some(at) => drop(rt.output.requests.remove(at)),
                    None => rt.output.cancel.push(self.id),
                }
            }
        });
    }
}

pub fn verify<F>(verify: impl FnOnce() -> F + 'static) -> Task
where
    F: Future<Output = Result<()>>,
{
    Box::pin(async move { verify().await.map(|()| Value::Null) })
}

pub fn setup<I, F>(setup: impl FnOnce(Step<I>) -> F + 'static, step: Step) -> Task
where
    I: DeserializeOwned,
    F: Future<Output = Result<Setup>>,
{
    Box::pin(async move {
        let step = match step {
            Step::Start => Step::Start,
            Step::Answers(answers) => Step::Answers(parse(answers)?),
            Step::Returned(parameters) => Step::Returned(parameters),
        };
        Ok(serde_json::to_value(setup(step).await?)?)
    })
}

pub fn run<I, O, F>(tool: impl FnOnce(I) -> F + 'static, input: Value) -> Task
where
    I: DeserializeOwned,
    O: Serialize,
    F: Future<Output = Result<O>>,
{
    Box::pin(async move { Ok(serde_json::to_value(tool(parse(input)?).await?)?) })
}

fn parse<I: DeserializeOwned>(input: Value) -> Result<I> {
    serde_json::from_value(input).map_err(|e| Error::new(format!("The input is not valid: {e}.")))
}

/// For what the plugin does not define.
pub fn missing(call: EventKind) -> Task {
    Box::pin(async {
        match call {
            EventKind::Setup { .. } => Ok(serde_json::to_value(Setup::Done)?),
            EventKind::Tool { name, .. } => {
                Err(Error::new(format!("This plugin has no tool `{name}`.")))
            }
            EventKind::Verify | EventKind::Reply { .. } => Ok(Value::Null),
        }
    })
}

pub fn alloc(len: u32) -> *mut u8 {
    let buffer: Box<[u8]> = vec![0; len as usize].into_boxed_slice();
    Box::into_raw(buffer).cast()
}

/// # Safety
/// `ptr` and `len` are a buffer of [`alloc`]'s that nobody else holds.
pub unsafe fn take(ptr: *mut u8, len: u32) -> Box<[u8]> {
    unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len as usize)) }
}

/// Handles one event, and answers where the output is: address and length.
pub fn step(event: &[u8], start: impl FnOnce(EventKind) -> Task) -> u64 {
    let event: Event = serde_json::from_slice(event).expect("the host sends valid events");
    runtime(|rt| {
        rt.now = event.now;
        rt.redirect_uri = event.redirect_uri.or(rt.redirect_uri.take());
    });
    match event.kind {
        EventKind::Reply { id, reply } => {
            // Woken outside `runtime`, since a waker may run any code.
            let waker = runtime(|rt| match rt.waiting.get_mut(&id) {
                Some(waiting) => match std::mem::replace(waiting, Waiting::Answered(reply)) {
                    Waiting::Sent(waker) => waker,
                    Waiting::Answered(_) => None,
                },
                // Canceled while the answer was on its way.
                None => None,
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        }
        call => TASK.set(Some(start(call))),
    }
    let result = poll();
    runtime(|rt| {
        let output = Output {
            result,
            ..std::mem::take(&mut rt.output)
        };
        rt.sent = serde_json::to_vec(&output).expect("an output is JSON");
        (rt.sent.as_ptr() as usize as u64) << 32 | rt.sent.len() as u64
    })
}

struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Relaxed);
    }
}

/// Runs the call until it can only wait, or ends.
fn poll() -> Option<Reply> {
    let mut task = TASK.take()?;
    let woken = Arc::new(Woken(AtomicBool::new(true)));
    let waker = Waker::from(woken.clone());
    while woken.0.swap(false, Relaxed) {
        if let Poll::Ready(result) = task.as_mut().poll(&mut Context::from_waker(&waker)) {
            return Some(match result {
                Ok(value) => Reply::Ok(value),
                Err(error) => Reply::Error(error.to_string()),
            });
        }
    }
    TASK.set(Some(task));
    None
}
