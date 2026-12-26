# The interface between a plugin and its host

`plugin.wasm` is a core WebAssembly module for `wasm32`. It has no start function and **imports
nothing**: it is a state machine that the host drives. The host gives it an event, it runs until it can
only wait, and it returns what it wants done. While it waits, none of its code is running.

Messages are UTF-8 JSON in the plugin's memory.

## What the module exports

| | |
| --- | --- |
| `memory` | Its one memory. |
| `plugin_alloc(len: i32) -> i32` | Allocates `len` bytes and returns their address. |
| `plugin_step_v1(ptr: i32, len: i32) -> i64` | Handles the event in that buffer and returns its output. |

The host puts each event in a buffer from `plugin_alloc`, which then belongs to the plugin. The output's
address is in the high 32 bits of the result and its length in the low 32. It stays the plugin's, and
must not change until the next event.

## A call

The host makes a new instance and gives it a `tool` event:

```json
{ "type": "tool", "now": 1767225600000, "name": "hello", "input": { "name": "Ada" } }
```

The plugin returns an output. Every field is optional:

```json
{
  "requests": [{ "id": 1, "op": "storage_get", "key": "greeted" }],
  "cancel": [],
  "logs": ["Looking it up"]
}
```

The host runs all open requests at once, up to its limit, and gives each answer as it comes, in any
order:

```json
{ "type": "reply", "now": 1767225600005, "id": 1, "reply": { "ok": "3" } }
```

An output with a `result` ends the call. Requests still open are canceled, and the instance is dropped.

```json
{ "result": { "ok": { "greeting": "Hello, Ada!" } } }
```

`reply` and `result` are `{"ok": <value>}` or `{"error": "<message>"}`. `now` is in milliseconds since the
Unix epoch.

- A request's `id` is a number from 1 up, higher than any the plugin used before in the call.
- `cancel` lists requests whose answer is no longer wanted. What they did may already be done. An `id`
  the host does not know is ignored.

## Requests

| Request | `ok` |
| --- | --- |
| `{"op": "fetch", "method", "url", "headers": [["name", "value"]], "body": "text"}` | `{"status", "headers", "body"}` |
| `{"op": "secret", "name"}` | the value |
| `{"op": "managed_get", "name"}` | the value, or `null` |
| `{"op": "managed_set", "name", "value"}` | `null` |
| `{"op": "managed_delete", "name"}` | `null` |
| `{"op": "managed_lock", "name"}` | `null`, once no other request holds the lock |
| `{"op": "storage_get", "key"}` | the value, or `null` |
| `{"op": "storage_set", "key", "value"}` | `null` |
| `{"op": "storage_swap", "key", "old", "new"}` | `{"swapped", "current"}` |
| `{"op": "storage_delete", "key"}` | `null` |

`headers` and `body` of a fetch are optional. A storage key is 1 to 256 bytes and its value is text; the
Rust SDK keeps JSON in it. `storage_swap` sets `new` only if the key holds `old`, where `null` means
nothing, and otherwise answers what it holds.

`secret` reads the manifest's `secrets`. The `managed_` requests are for the plugin's own secrets, which
the manifest does not list and which never mix with those. Their names are 1 to 256 bytes and their
values text of at most 64 KiB. A lock is held until its request is canceled, even after the answer, or the
call ends. A request that waits for a lock does not count towards the requests open at once.

A request the host refuses is an `error` the plugin can handle. An output that is not valid, waiting with
no request open, or going over a limit ends the call.

## Versions

Built plugins keep working as the interface grows. `plugin_step_v1` only gains events, requests and
optional fields. Any other change is a new export, `plugin_step_v2`.
