# The interface between a plugin and its host

`plugin.wasm` is a core WebAssembly module for `wasm32`, without a start function. Messages are UTF-8
JSON in the plugin's memory.

## What the module has

| | |
| --- | --- |
| export `memory` | Its one memory. |
| export `plugin_alloc(len: i32) -> i32` | Allocates `len` bytes and returns their address. |
| export `plugin_call(ptr: i32, len: i32) -> i64` | Answers the call in that buffer. |
| import `plugin_v1` `call(ptr: i32, len: i32) -> i64` | Asks the host. The only import there is. |

An `i64` result is a buffer: its address in the high 32 bits, its length in the low 32. The host puts
every message it sends in a buffer from `plugin_alloc`, which then belongs to the plugin. The plugin
may not call the host from `plugin_alloc`.

## A call

The host makes a new instance, sends one call, reads the answer and drops the instance.

```json
{ "type": "tool", "name": "hello", "input": { "name": "Ada" } }
```

Every answer, in both directions, is `{"ok": <value>}` or `{"error": "<message>"}`.

## What a plugin asks

| Request | `ok` |
| --- | --- |
| `{"op": "fetch", "method", "url", "headers": [["name", "value"]], "body": "text"}` | `{"status", "headers", "body"}` |
| `{"op": "secret", "name"}` | the value |
| `{"op": "storage_get", "key"}` | the value, or `null` |
| `{"op": "storage_set", "key", "value"}` | `null` |
| `{"op": "storage_delete", "key"}` | `null` |
| `{"op": "now"}` | milliseconds since the Unix epoch |
| `{"op": "log", "message"}` | `null` |

`headers` and `body` of a fetch are optional. A storage key is 1 to 256 bytes and its value is text; the
Rust SDK keeps JSON in it.

A request the host refuses is an `error` the plugin can handle. A request that is not valid, or a call
over a limit, ends the call.

## Versions

Built plugins keep working as the interface grows. `plugin_v1` only gains requests and optional
fields. Any other change is a new import module, `plugin_v2`.
