//! What `tools!` expands to. Not for plugins to call.
//!
//! A buffer crosses the border as its address and length, and whoever receives it frees it.

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

#[cfg(target_arch = "wasm32")]
use crate::protocol::HostCall;
use crate::protocol::{PluginCall, Reply};
use crate::{Error, Result};

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "plugin_v1")]
unsafe extern "C" {
    fn call(ptr: *const u8, len: u32) -> u64;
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

fn give(bytes: Vec<u8>) -> u64 {
    let len = bytes.len() as u64;
    let ptr = Box::into_raw(bytes.into_boxed_slice()).cast::<u8>() as usize as u64;
    ptr << 32 | len
}

#[cfg(target_arch = "wasm32")]
pub fn host<T: DeserializeOwned>(request: &HostCall) -> Result<T> {
    let request = serde_json::to_vec(request)?;
    let reply = unsafe {
        let packed = call(request.as_ptr(), request.len() as u32);
        take((packed >> 32) as usize as *mut u8, packed as u32)
    };
    match serde_json::from_slice(&reply)? {
        Reply::Ok(value) => Ok(serde_json::from_value(value)?),
        Reply::Error(message) => Err(Error::new(message)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn host<T: DeserializeOwned>(_: &crate::protocol::HostCall) -> Result<T> {
    Err(Error::new("Only a running plugin has a host."))
}

pub fn run<I: DeserializeOwned, O: Serialize>(
    tool: impl FnOnce(I) -> Result<O>,
    input: Value,
) -> Result<Value> {
    let input = serde_json::from_value(input)
        .map_err(|e| Error::new(format!("The input is not valid: {e}.")))?;
    Ok(serde_json::to_value(tool(input)?)?)
}

pub fn answer(call: &[u8], tools: impl FnOnce(&str, Value) -> Result<Value>) -> u64 {
    let result = serde_json::from_slice(call)
        .map_err(Error::from)
        .and_then(|PluginCall::Tool { name, input }| tools(&name, input));
    let reply = match result {
        Ok(value) => Reply::Ok(value),
        Err(error) => Reply::Error(error.to_string()),
    };
    give(serde_json::to_vec(&reply).expect("a reply is JSON"))
}
