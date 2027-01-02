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

The host instantiates the module anew and gives it one first event, which says what to run:

| First event | When | `result` if it went well |
| --- | --- | --- |
| `{"type": "verify"}` | The plugin was added, and its secrets are given. | Anything. An error means it cannot have instances. |
| `{"type": "ui", "event"}` | Something happened on an instance's page. | The [page](#pages) to show. |
| `{"type": "tool", "name", "input"}` | A tool is called. | The tool's result. |

Any first event also has a `redirect_uri`, unless the host has none: where [redirects](#redirects) come
back to. For example:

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

An output with a `result` ends the call. Requests still open are canceled, and the module's instance is dropped.

```json
{ "result": { "ok": { "greeting": "Hello, Ada!" } } }
```

`reply` and `result` are `{"ok": <value>}` or `{"error": "<message>"}`. `now` is in milliseconds since the
Unix epoch.

- A request's `id` is a number from 1 up, higher than any the plugin used before in the call.
- `cancel` lists requests whose answer is no longer wanted. What they did may already be done. An `id`
  the host does not know is ignored.

## Pages

An `event` is one of:

| | |
| --- | --- |
| `"open"` | Someone opened the page. |
| `{"press": {"action", "inputs": {"name": "text"}}}` | Someone pressed the button with that `action`. `inputs` has the text in each input. |
| `{"returned": {"name": "text"}}` | Someone is back from a redirect, with these query parameters. |

The `result` is the whole page:

```json
{
  "ui": {
    "type": "flex",
    "gap": 12,
    "children": [
      { "type": "text", "text": "Which city?" },
      { "type": "input", "name": "city", "label": "City", "value": "Lisbon" },
      { "type": "button", "label": "Save", "action": "save" }
    ]
  },
  "ready": true
}
```

`ready` is whether the instance's tools can be used now, and `false` unless given. The host keeps no state
but shows each page in place of the last.

| Part | Fields | Optional |
| --- | --- | --- |
| `flex` | `children` | `direction`: `column` or `row`. `gap`: 0 to 64 points. `align`: `stretch`, `start`, `center` or `end`. `justify`: `start`, `center`, `end` or `space_between`. `wrap`: `true` or `false`. The first of each is the default, and `wrap` is `false`. |
| `text` | `text`, shown as it is | |
| `image` | `src`, `alt` | |
| `button` | `label`, `action` | |
| `input` | `name`, `label` | `value`, `placeholder`. `secret`: `true` hides what is typed, and allows no `value`. |

- An image's `src` is a path the manifest lists or `data:image/png;base64,…`. It is shown in its own size,
  or smaller where it does not fit.
- An input's `name` is a lowercase letter, then up to 63 lowercase letters, digits and underscores, once in
  the page.
- A page has at most 200 parts, at most 8 inside each other. A text or value is at most 10,000 bytes, a
  label, `alt` or placeholder 200, and an action 1,000.

Any other field or part makes the page invalid, which is an error.

### Redirects

A page with `"redirect": "<url>"` sends the person to that URL: `https://`, and allowed by the manifest's
`network`. The host adds the parameters `redirect_uri` and `state` to it, which the plugin must not set.
When the person is back, the host checks and removes `state`, and gives the plugin the rest as `returned`.

## Requests

| Request | `ok` |
| --- | --- |
| `{"op": "fetch", "method", "url", "headers": [["name", "value"]], "body": "text"}` | `{"status", "headers", "body"}` |
| `{"op": "random"}` | 32 random bytes, as 64 hexadecimal digits |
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

`secret` reads the manifest's `secrets`, the same for all instances, but not one with `send`: the host
adds that to matching requests itself, and a fetch whose answer has it in it is an error. The `managed_` and `storage_`
requests are for one instance, so during `verify` each is an error. Managed secrets are the plugin's own:
the manifest does not list them, and they never mix with those it lists. Their names are 1 to 256 bytes and their
values text of at most 64 KiB. A lock is held until its request is canceled, even after the answer, or the
call ends. A request that waits for a lock does not count towards the requests open at once.

A request the host refuses is an `error` the plugin can handle. An output that is not valid, waiting with
no request open, or going over a limit ends the call.

## Versions

Built plugins keep working as the interface grows. `plugin_step_v1` only gains events, requests and
optional fields. Any other change is a new export, `plugin_step_v2`.
