# Serve

`serve.run` (CLI alias `formora serve`) keeps one project in memory and serves JSON-line requests over standard input/output or a user-only Unix domain socket. It opens no network port.

Lengths are metres, Z is up, and the axes are right-handed, as in [operations](operations.md).
Sizes on this page are bytes: 1 MiB is 1048576 bytes.

## Usage

```sh
formora serve --project room.formora                                    # stdio (default)
formora serve --project room.formora --socket /tmp/formora-room.sock    # Unix domain socket (0600)
formora serve --project room.formora --socket /tmp/formora-room.sock --threads 8
```

| Field | Default | Meaning |
|---|---|---|
| `socket` | none | Path of a Unix domain socket to listen on, created with permissions `0600`. Without it, requests are read from standard input and responses are written to standard output. On non-Unix platforms, giving `socket` fails with `input.unsupported`; stdio still works. |
| `threads` | `4` | Fixed number of worker threads for parallel queries, from `1` to `32`. |

`serve.run` is an `external` operation: it refuses `--dry-run` with `input.unsupported` and does not run inside `batch.run` or inside another `serve.run`.
`--expect-revision` is checked once when the server starts.

## Protocol

Each request is one JSON object on a single line terminated by `\n` (optional `\r\n`). Blank lines are ignored.

```json
{"id": 1, "operation": "project.info"}
{"id": 2, "operation": "scene.create", "input": {"id": "floor", "kind": "cube"}, "expect_revision": 0}
{"id": 3, "operation": "scene.inspect", "input": {"id": "floor"}}
```

| Request field | Default | Meaning |
|---|---|---|
| `id` | `null` | Caller identifier (any JSON value), echoed verbatim in the response |
| `operation` | required | Operation name (for example `scene.create`, `project.info`, `batch.run`). `serve.run`, `project.init`, and `project.migrate` are refused with `input.unsupported`. |
| `input` | `{}` | JSON object passed to the operation |
| `expect_revision` | none | Whole number from `0`; fails with `revision.conflict` if the project revision differs |
| `dry_run` | `false` | Boolean; runs the operation without saving or taking the writer lock |

Unknown request fields fail with `input.unknown_field`. Duplicate JSON keys or malformed JSON fail with `input.invalid`.

Each response is one compact JSON line: the standard [operation envelope](operations.md#output) with `"id"` added.

```json
{"id":1,"ok":true,"operation":"project.info","revision":0,"changes":{},"result":{"schema_version":2,"revision":0,"document_bytes":128,"assets":0,"asset_bytes":0,"history_bytes":0,"undo_steps":0,"redo_steps":0},"warnings":[]}
{"id":2,"ok":false,"operation":"scene.create","error":{"code":"revision.conflict","message":"the project has the revision 1, not 0","path":"","hint":"read the project again before you repeat the call"}}
```

In stdio mode, standard output contains only the response lines (one per request) when startup succeeds. On startup failure, `formora serve` writes the standard error envelope to standard output and exits with code 1.
In `--socket` mode, responses go over the client socket; on clean shutdown, `formora serve` writes the final `serve.run` result envelope (`{"requests": N}`) to standard output and exits with code 0.

## Concurrency and consistency

- **Parallel reads:** queries, dry runs, and external operations run on a fixed-size worker thread pool (`threads`, default `4`, max `32`) against an immutable in-memory snapshot of the project. Responses may arrive out of order and are matched by `id`. Each response's `revision` is the revision of the snapshot it read.
- **Serialized writes:** edits (including `batch.run`, `history.undo`, and `history.redo`) run strictly one at a time in arrival order on a dedicated writer thread.
- **Read-your-writes per connection:** if a connection sends an edit and then a query, the query waits until that earlier edit finishes and sees its result. Queries on other connections do not wait for another connection's edit.
- **Short writer lock and disk reload:** the server holds `.lock` only during a write, never while idle or reading. Before serving a request, if `project.json` on disk changed (for example from another `formora` CLI process), the server reloads the project from disk before executing the request.

## Socket, limits, and shutdown

| Limit | Value | Error |
|---|---|---|
| Concurrent connections (socket mode) | `16` | `serve.busy` (written to the rejected connection, which is then closed) |
| In-flight requests per connection | `64` | `serve.busy` (connection and server stay open) |
| Single request line | 16 MiB (`16777216` bytes) | `limit.exceeded` (oversized line is drained without buffering; connection stays open) |
| Query worker threads | `1` to `32` | `input.invalid` at `/threads` |

- **Socket permissions:** on Unix, `--socket` creates a Unix domain socket with mode `0600` (user read/write only) and opens no TCP or UDP port.
- **Address in use and stale sockets:** if a live server is already listening at `--socket`, or if a non-socket file exists there, startup fails with `serve.address_in_use`. If a stale socket file remains from a crashed process (`ConnectionRefused`), `serve.run` removes it before binding.
- **Graceful shutdown:** on `EOF` (in stdio mode) or `SIGINT` / `SIGTERM` (on Unix), the server stops accepting new requests, finishes any in-flight write cleanly, removes its socket file, and exits with code 0.

## Errors

| Code | `path` | Cause |
|---|---|---|
| `serve.address_in_use` | `/socket` | Another server is listening on the socket path, or another file already exists there |
| `serve.busy` | empty | The server reached 16 active connections or the connection reached 64 in-flight requests |
| `input.unsupported` | `/socket` or `/operation` | `--socket` on a non-Unix platform, `--dry-run` on `serve.run`, or a forbidden operation inside `serve` |
| `limit.exceeded` | empty | A request line exceeded 16 MiB |
| `revision.conflict` | empty | `expect_revision` did not match the current revision |
| `project.locked` | empty | Another process holds `.lock` during an edit |
