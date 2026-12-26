# Multiplayer networking (authoritative server, prediction, and reconciliation)

Formora provides deterministic headless multiplayer simulation and a lightweight UDP transport in `crates/formora-game/src/net`.
External agents configure replication on a project, run reproducible single-process network simulations (`net.simulate`),
or launch an authoritative server (`net.serve`) with connecting clients (`net.join`) over loopback UDP.

> **Security notice**: This UDP transport has **NO encryption and NO authentication**.
> Do **NOT** expose `net.serve` directly to the public internet. By default it binds only to loopback (`127.0.0.1:47600`).

## Conventions and limits

- **Authority**: The server is the sole authority for simulation state. Clients send inputs only; server-only actions (such as entity teleports) sent by clients are ignored and dropped.
- **Units & axes**: Same as [game.md](game.md) — metres, seconds, metres/second, radians/second, right-handed Z-up.
- **Determinism**: `net.simulate` uses zero threads, zero hash maps, zero system clocks, `libm` math, and `DeterministicRng` seeded explicitly by `seed`. Running the same simulation twice with the same seed produces identical packet counts, correction counts, and SHA-256 hashes.
- **Replicated state hash**: Lowercase hex SHA-256 of compact UTF-8 JSON with sorted keys and `-0.0` normalized to `0.0`. Covers **only** the configured `replicated_entities` (default: all entities sorted by ID), `replicated_components` (default: `position`, `rotation`, `linear_velocity`, `angular_velocity`), and `replicated_variables` (default: all global game variables sorted by name). Non-replicated variables and components (such as `random_value`) are excluded.
- **Delta snapshots & fragmentation**: Periodic snapshots encode deltas relative to the last client-acknowledged snapshot baseline (falling back to a full baseline snapshot when none is acknowledged yet or for the final reliable snapshot). Every UDP datagram is strictly capped at **1,200 bytes**. Snapshots larger than the single-datagram payload budget (1,176 bytes after the 24-byte header) are split into indexed fragments and reassembled with strict bounds.
- **Reliable end-of-session snapshot**: After completing all requested ticks, the server transmits a full final snapshot (`is_final = true`) and retransmits unacknowledged fragments until every connected client replies with `FinalAck` (or the 5-second timeout expires).
- **Client prediction, rollback & interpolation**:
  - Each client predicts its owned entity immediately using the same fixed-tick motion step as the server.
  - When an authoritative snapshot arrives for tick `T`, the client resets its owned entity to the server snapshot state, replays all unacknowledged client inputs with `input.tick >= T`, and increments `corrections` if the reconciled state differs from the prior prediction by more than `1e-6`.
  - Remote (non-owned) entities are interpolated smoothly from buffered snapshots delayed by `interpolation_ms` (default `100` ms).
- **Input speed clamping**: On the server, client movement inputs (`move_forward`, `move_right`, `move_x`, `move_y`) are clamped to `[-1.0, 1.0]`, and linear velocity vectors (`set_velocity`, `add_velocity`, and diagonal movement) are clamped so speed never exceeds `max_input_speed` (or the entity's `character.speed`, or default `10.0` m/s). Per-tick displacement on the server never exceeds `max_speed / tick_rate + 1e-6`.
- **Packet hardening**: Every incoming datagram is validated for max length (`<= 1,200` bytes), magic (`FMNP`), exact header length (`24` bytes), exact `payload_len`, IEEE CRC-32 checksum, known message kind, bounded fragment count (`1..=256`), valid fragment index, and stale/duplicate sequence rejection. Malformed, oversized, truncated, duplicate, or stale packets never panic and never allocate from unchecked wire sizes; they are dropped and counted in `packets_dropped`.

| Parameter | Default | Limit | Error |
|---|---|---|---|
| `protocol_version` | `1` | exact match with server | `net.version_mismatch` |
| `project_sha256` | computed from scene | exact match with server | `net.project_mismatch` |
| `snapshot_rate` | `20` Hz | `1..=240` Hz | `input.invalid` |
| `interpolation_ms` | `100` ms | `0..=5000` ms | `input.invalid` |
| `max_clients` / `clients` / `expect_clients` | `16` (`net.configure`), `2` (`net.simulate`), `1` (`net.serve`) | `1..=16` | `net.server_full` |
| `max_input_speed` | entity `character.speed` or `10.0` m/s | finite, `> 0..=1e9` m/s | `input.invalid` |
| `max_udp_payload_bytes` | `1200` bytes | fixed | dropped (`packets_dropped++`) |
| `header_bytes` | `24` bytes | fixed | dropped (`packets_dropped++`) |
| `max_snapshot_fragments` | `256` | fixed | dropped (`packets_dropped++`) |
| `latency_ms` | `0` ms | `0..=10000` ms | `input.invalid` |
| `jitter_ms` | `0` ms | `0..=5000` ms | `input.invalid` |
| `loss` | `0.0` | `0.0..=1.0` | `input.invalid` |
| `timeout_ms` | `5000` ms | `100..=60000` ms | `net.timeout` |
| `bind` | `127.0.0.1:47600` | valid socket address | `net.bind_failed` |
| `fuzz_packets` (`net.simulate`) | `0` | `0..=100_000` | `input.invalid` |

Allowed `replicated_components` values: `position`, `rotation`, `linear_velocity`, `angular_velocity`, `variables`.
Default `replicated_components`: `["position", "rotation", "linear_velocity", "angular_velocity"]`.

## Wire protocol (`FMNP` v1)

All multi-byte integers are little-endian. Fixed 24-byte header:

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | `4` | `magic` | ASCII `FMNP` (`[0x46, 0x4D, 0x4E, 0x50]`) |
| `4` | `4` | `protocol_version` | `u32` (currently `1`) |
| `8` | `1` | `kind` | `1` Hello, `2` Welcome, `3` Reject, `4` Input, `5` SnapshotFrag, `6` SnapshotAck, `7` FinalAck, `8` Disconnect, `9` Ping |
| `9` | `2` | `frag_index` | `u16` zero-based fragment index (`< frag_count`) |
| `11` | `2` | `frag_count` | `u16` total fragments (`1..=256`) |
| `13` | `4` | `msg_id` | `u32` message identifier for reassembly / sequencing |
| `17` | `2` | `payload_len` | `u16` payload length in bytes (`<= 1176`) |
| `19` | `1` | `client_id` | `u8` assigned client ID (`0..16`, `255` during Hello) |
| `20` | `4` | `crc32` | IEEE CRC-32 over header bytes `[0..20]` followed by payload bytes |

Total datagram length must equal `24 + payload_len` and must be `<= 1200`.

### Handshake and shutdown

1. Client sends `Hello { protocol_version, project_sha256 }` (retried every 100 ms until `timeout_ms`, default 5,000 ms).
2. Server validates:
   - `protocol_version` mismatch -> sends `Reject { code: "net.version_mismatch", message }`.
   - `project_sha256` mismatch -> sends `Reject { code: "net.project_mismatch", message }`.
   - Full server (`clients.len() >= max_clients`) -> sends `Reject { code: "net.server_full", message }`.
   - Otherwise assigns a deterministic `client_id` and `owned_entity` and sends `Welcome { client_id, tick_rate, snapshot_rate, interpolation_ms, max_input_speed, ticks, owned_entity, seed }`.
3. Client sends `Input` packets carrying its unacknowledged input events; server replies with delta `SnapshotFrag` packets carrying `ack_input_seq`.
4. After tick `ticks` completes, server sends a full reliable `SnapshotFrag` (`is_final = true`) and waits for `FinalAck` from every connected client (retransmitting until acked or `timeout_ms`).

## Operations

| Operation | Effect | CLI alias | Purpose |
|---|---|---|---|
| `net.configure` | `edit` | `formora net configure` | Configure replicated entities, components, variables, `snapshot_rate`, `interpolation_ms`, `max_clients`, and `max_input_speed` in `game.net` |
| `net.simulate` | `query` | `formora net simulate` | Run a deterministic single-process simulation with 1 authoritative server, `clients` predicted clients, simulated latency/jitter/loss, optional server events, and optional fuzz packet injection |
| `net.serve` | `external` | `formora net serve` | Bind a UDP socket (default `127.0.0.1:47600`), accept `expect_clients`, execute `ticks` authoritative ticks, send reliable final snapshot, and report replicated state hash and diagnostics |
| `net.join` | `external` | `formora net join` | Connect to a `net.serve` UDP server, verify protocol version and project content hash, send client inputs, predict/reconcile/interpolate, apply final snapshot, and report state hash and corrections |

Examples:

```sh
formora net configure --project course.formora --snapshot-rate 20 --interpolation-ms 100
formora net simulate --project course.formora --clients 2 --ticks 1200 --latency-ms 100 --jitter-ms 20 --loss 0.05 --seed 7 --input-log net_inputs.json
formora net serve --project course.formora --bind 127.0.0.1:47600 --ticks 1200 --expect-clients 2
formora net join --project course.formora --server 127.0.0.1:47600 --input-log client1.json
```

### Input log format for networking

Both `net.simulate` and `net.join` accept standard `InputLog` files (`schema_version: 1`, `events: [{ tick, action, entity?, value? }]`).
For `net.simulate`, events may also carry an optional `"client": <0..15>` field to route the input through that client's simulated link (default `0`).

### Server-only events (`net.simulate`)

`net.simulate` accepts an optional `server_events` array (or JSON file path via `server_events_file`) containing authoritative server-only events such as:

```json
{ "tick": 60, "action": "teleport", "entity": "p0", "value": [1.0, 0.0, 0.0] }
```

Clients never execute server-only events directly and learn of them solely via authoritative server snapshots.

## Storage in `project.json`

Network configuration is stored in the optional `game.net` section of `project.json` (omitted when not configured, keeping `schema_version: 2` backward compatible):

```json
{
  "game": {
    "net": {
      "snapshot_rate": 20,
      "interpolation_ms": 100,
      "max_clients": 16,
      "replicated_components": ["position", "rotation", "linear_velocity", "angular_velocity"]
    }
  }
}
```

## Errors and check results

| Code | Exit | Meaning |
|---|---|---|
| `net.bind_failed` | 1 | Failed to bind the UDP socket on the requested address. |
| `net.desync` | 2 | Check result (`ok: true`, `result.passed: false`, `result.code: "net.desync"`): final replicated state SHA-256 disagreed across server and clients. |
| `net.project_mismatch` | 1 | Client project content hash differs from the server's project content hash. |
| `net.server_full` | 1 | Server has reached its maximum client capacity (up to 16). |
| `net.timeout` | 1 | Handshake or server communication exceeded the timeout (default 5 s). |
| `net.version_mismatch` | 1 | Client protocol version differs from the server's protocol version. |

## Out of scope

- Matchmaking, NAT traversal, and user accounts
- Encryption and complete anti-cheat
- Late-join history replay, host migration, and lag-compensated hit detection
- Networked rigid-body / cloth / fluid physics replication
- Interest management for massive entity counts
