# collab-code: specification

Status: **approved on 2026-12-23** (rules R1 to R38, decisions in section 10).
Last updated: 2026-12-23

collab-code is a real-time collaborative code editor. Several people open the same link, edit the same file at once, see each other's cursors, run the code in a sandbox, and restore older versions. All application logic is Rust, with a thin JS wrapper around CodeMirror.

**How to read this document.** Sections 1 to 8 are the design. Section 9 holds the numbered rules, which become tests. Section 10 records the decisions.

Evidence labels:

- **Measured**: run on the development machine in December 2026.
- **Documented**: read in the vendor's docs or the crate's source on that date.
- **Target**: a goal that has not been proven yet.
- **Unverified**: must be tested before we rely on it.

---

## 1. Scope

**In scope**

- One text file per room, up to 512 KiB, in Python, JavaScript or Rust
- Shareable edit and view links
- Live editing, cursors and presence
- GitHub login
- Version history with restore
- Sandboxed Run button
- Rate limiting and graceful shutdown
- More than one backend instance

**Out of scope for v1**

- Multiple files per room, file trees, Git integration
- Chat, comments, voice
- Autocomplete, language servers, debuggers
- Installing packages in the sandbox, interactive stdin for running programs
- Offline editing that survives closing the tab (edits made during a dropped connection *are* kept while the tab stays open)
- Per-character authorship ("who wrote this line")
- End-to-end encryption: the server can read documents

---

## 2. Architecture

```text
 Browser (one per user)
 +--------------------------------------------------------------+
 |  Leptos UI (WASM)                                            |
 |     |                                                        |
 |  collab-core (WASM) <--- edits / remote changes --->  JS shim|
 |  yrs doc, undo, protocol                         CodeMirror 6|
 +-----|---------------------------------|----------------------+
       | WebSocket: edits, cursors       | HTTPS: pages, server functions
       v                                 v
 +------------- Caddy: TLS, load balancing, health checks ------+
       |                                 |
 +-----v---------------+       +---------v-----------+
 |  web instance A     |       |  web instance B     |   actix-web + tokio
 |  leptos_actix (SSR) |       |  (same binary)      |
 |  room task per room |       |                     |
 |  collab-core        |       |  collab-core        |
 +--|-------|-------|--+       +--|-------|-------|--+
    |       |       |             |       |       |
    |       +-------|---- Redis --|-------+       |     pub/sub, sessions,
    |               |             |               |     rate-limit counters
    +---------------|-- Postgres -+               |     users, rooms, updates,
                    |                             |     versions, runs
                    +------- HTTP + token --------+
                                 |
                        +--------v---------+
                        |  runner          |   holds NO database, Redis
                        |  (bollard)       |   or GitHub credentials
                        +--------|---------+
                                 | Docker API
                        +--------v---------+
                        | one container    |   gVisor, no network, read-only,
                        | per run, deleted |   CPU/memory/PID/time limits
                        +------------------+
```

In production everything below the browser runs on **one VM** (section 8.5). The boxes are separate containers, not separate machines, and that matters for the sandbox (section 6.2).

### 2.1 Workspace layout

| Path | Contents | Compiles to |
|---|---|---|
| `crates/collab-core` | yrs document, sync engine, protocol types, limits. No I/O, no clock, no async runtime | native **and** WASM |
| `crates/app` | Leptos components, routes, server functions | native (`ssr`) and WASM (`hydrate`) |
| `crates/server` | actix-web binary: WebSockets, room tasks, Postgres, Redis, auth | native |
| `crates/runner` | Sandbox service that talks to Docker | native |
| `crates/loadgen` | Load-test client, built on `collab-core` | native |
| `js/editor-shim` | Small wrapper around CodeMirror 6 | one bundled JS file |

### 2.2 How one keystroke travels

1. CodeMirror reports a change. The shim passes it to `collab-core` in WASM, which applies it to the local yrs document.
2. The client sends the resulting yrs update over the WebSocket.
3. The room task on instance A checks role, size and rate limits, then applies the update to its own copy.
4. Every 25 ms the room task merges what arrived and sends one combined update to its local clients and to Redis. Merging matters: 100 people making 5 edits per second would otherwise cause about 50,000 outgoing messages per second.
5. Instance B receives the update from Redis, applies it, and sends it to its own clients.
6. Instance A writes the batch to Postgres at least every 250 ms, then acknowledges it. The author's UI changes from "Saving" to "Saved".

### 2.3 Rules that keep instances consistent

Redis pub/sub does not store messages, so a disconnected instance misses them. The design assumes this will happen.

- **Opening a room:** subscribe to Redis first, buffer incoming messages, load from Postgres, then apply the buffer. Loading first would leave a gap.
- **Repair:** every 10 seconds, and after every Redis reconnect, each instance publishes its state vector (a compact summary of what it has). Instances that hold more reply with the difference.
- **Edits that arrive too early:** if a message was lost, a later edit may build on text the instance does not have. An edit from a client is then not kept: the server answers with `SYNC_REQUEST`, and the client sends everything that is missing in one piece. The server acknowledges nothing from that client until then. An edit from Redis was already accepted by another instance, so it waits in a small queue. When the gap closes, `collab-core` lists every update that became part of the document.
- **Limits apply once, where an edit enters:** an instance checks the limits in section 5.6 only for edits from its own clients. Edits from Postgres, from Redis, and from the server to a browser only have to be well-formed. Two instances can otherwise each accept an edit that fits, and then refuse each other's forever.
- **Edits that build on another instance's edits:** instance B can receive an edit from A before A has saved it. If A crashes then, an edit that B saved on top of it would be unusable after the next restart. A therefore tells the others when a batch is saved, and B adds everything that is not confirmed yet to its own next save. After 5 s without a confirmation, B saves it in any case.
- **Control messages can get lost too:** every 10 seconds, each open room checks in Postgres whether its links were reset or the room was deleted, and in Redis whether the sessions of its people still exist.
- **Durability:** Postgres is the source of truth. Redis can be wiped without losing document data; users would only have to log in again.
- **Unacknowledged edits:** if an instance crashes before saving, the author's browser still holds the edit and sends it again on reconnect.

### 2.4 Pinned versions

Latest stable releases on crates.io and npm on 2026-12-22. Exact versions go in `Cargo.toml`, and both lockfiles are committed.

| Component | Version | Note |
|---|---|---|
| Rust | 1.96.0 | Installed locally; satisfies every minimum version below |
| leptos / leptos_actix / leptos_router | 0.8.23 / 0.8.8 / 0.8.17 | 0.9.0-rc2 exists; we stay on stable (D5) |
| cargo-leptos | 0.3.13 | Not installed locally yet |
| actix-web / actix-ws | 4.24.2 / 0.5.0 | Sessions are our own code (about 200 lines), because guest roles need to be added one at a time |
| yrs | 0.28.2 | |
| tokio | 1.55.0 | |
| sqlx | 0.9.1 | Needs Rust 1.94 or newer |
| redis | 1.8.5 | Its own connection manager shares one connection and reconnects, so there is no pool |
| bollard | 0.22.0 | |
| reqwest | 0.13.5 | For the two requests of the GitHub login, with rustls |
| CodeMirror state / view | 6.7.6 / 6.44.4 | |
| Tailwind CSS | 4.3.5 | |

---

## 3. Technology choices

### 3.1 Why Leptos

| | Leptos 0.8 | Dioxus 0.7 | Yew 0.23 |
|---|---|---|---|
| Server rendering + hydration | Yes | Yes | Yes |
| Server functions | Yes | Yes | No built-in equivalent |
| actix-web integration | Official (`leptos_actix`) | Full-stack layer is built on Axum | Written by hand |
| Update model | Fine-grained signals | Virtual DOM with signals | Virtual DOM |
| Main strength | Web apps with a Rust server | One codebase for web, desktop and mobile | Mature client-side apps |

**Leptos fits for two reasons.** It is the only one of the three with an official actix-web integration, and actix-web is a fixed requirement. Fine-grained updates also suit this app: a moving cursor updates one element without re-rendering the components around the editor.

**The cost:** Leptos is still before 1.0, so upgrades can break code. Exact version pins limit that risk.

### 3.2 Editor: CodeMirror 6

| | CodeMirror 6 | Monaco |
|---|---|---|
| Download size | **Measured:** 154 KB brotli, 535 KB raw, with all three languages | Not measured; npm package is 80 MB unpacked, against 1.3 MB for CodeMirror's largest core package |
| Setup | One ES module, no web workers | Needs web workers and special bundling |
| Collaboration fit | Every edit is a transaction listing exact changes, which maps directly to CRDT operations | Possible, through a larger and more imperative API |
| Mobile browsers | Supported | Not officially supported |
| Built-in autocomplete | Basic | Excellent, VS Code quality |

**Choose CodeMirror 6.** Monaco's main advantage is rich language tooling, which is out of scope. CodeMirror is much lighter, and its transaction model makes the Rust binding smaller and easier to test.

**The JavaScript boundary.** CodeMirror is JavaScript, so the claim in this document and the README is "all application logic is Rust, with a thin JS wrapper around CodeMirror". The shim contains no sync logic and has a hard limit of 200 lines. It can only:

- create and destroy the editor
- report local changes
- apply remote changes
- draw remote cursors
- switch language and read-only mode

The wrapper is bundled with esbuild and the bundle is committed, so normal builds need no Node. CI rebuilds it and fails if the result differs.

We do **not** use the `yjs` or `y-codemirror.next` packages. They would put a second CRDT implementation in the browser and defeat the shared-code goal.

### 3.3 How the CRDT code is shared

A CRDT is a data structure whose copies always reach the same result once they have seen the same edits, in any order. `yrs` provides it. `collab-core` wraps it, and both the browser and the server compile that one crate.

```text
                 collab-core::SyncEngine
     bytes in --> [ decode, check limits, apply ] --> bytes to send
                                                  --> text changes for the editor
        ^                                                    ^
  browser: WebSocket events                       server: room task
```

`SyncEngine` has no network or async code, and its clock is passed in. Callers pass in bytes and get bytes back. The same convergence tests can therefore run natively, in WASM, and over real sockets.

Five details that would cause bugs if missed:

1. **Text offsets must be UTF-16 on both sides.** JavaScript counts UTF-16 units, while yrs defaults to UTF-8 bytes (**Documented** in its source). With the default, the first emoji would shift every later edit.
2. **Line endings must not be rewritten.** CodeMirror normalizes `\r\n` by default, which would shift offsets. The shim fixes the line separator to `\n`, so `\r` stays an ordinary character.
3. **Undo comes from yrs, not CodeMirror.** CodeMirror's own history could undo other people's edits. For undo, yrs keeps deleted text in the browser's copy. `collab-core` leaves that text out of size checks and sync replies, because nobody else needs it.
4. **The server must not be built with `panic = "abort"`.** A bug triggered by a hostile update should end one room task, not the whole process.
5. **yrs does not defend itself against hostile input.** All bytes are checked before yrs decodes them (see below).

**Checking updates before yrs sees them.** With yrs 0.28.2, a client ID of 2^53 or more panics in debug builds. In release builds it is silently cut down to another client's ID, so an update can delete someone else's text (**Measured**). Open upstream reports also describe use-after-free and very large allocations (**Documented**). Catching panics would not help with any of these in production.

Our documents contain one plain text and nothing else, so `collab-core` accepts only the part of the format that honest clients use: text and deletions in that one text. Embedded objects, formatting, maps, nested types, other shared texts, gaps, garbage blocks, oversized IDs, clocks above 2^31 - 1, blocks that wait for each other and unexpected trailing bytes are refused as malformed (4400). Lengths claimed by the sender are never trusted.

**Edits that build on missing edits never reach yrs.** yrs would store them inside the document. There, hostile ones could hide 15 MB of text from the size limits, leave visible edits out of sync replies, and overflow the stack (**Measured**). `collab-core` works out what each update needs. Incomplete updates from a client are not kept, because their cost would fall on whoever closes the gap. Incomplete updates from another instance wait in a queue of at most 4 MiB and 10,000 parts. When the queue is full it is emptied. That is safe because the state vector never claims these edits, so the next repair brings them again.

### 3.4 Rendering and hydration

| Page | Server renders | Runs in the browser |
|---|---|---|
| `/` landing | Everything | Login and create buttons |
| `/rooms` my rooms | Room list | Create, delete, copy link |
| `/r/{id}` room | Title, language, toolbar, first 200 lines as read-only text | Editor, sync, presence, run output |
| `/r/{id}/history` | Version list | Preview, restore |

- **Full hydration** in v1. Islands mode would shrink the simpler pages, but the room page needs yrs and the UI code anyway.
- The editor mounts into an empty `<div>` after hydration, so server and client HTML always match.
- The read-only preview is replaced once the first sync finishes, so readers see code before the WASM loads.
- Values that differ between server and client, such as times, colors and random IDs, are sent as data and never computed during rendering.
- CodeMirror loads only on room pages.

### 3.5 Bundle size budget

| Asset | Budget (brotli) | Basis |
|---|---|---|
| App WASM | **650 KB** | Target. `ywasm`, a full build of yrs for browsers, is 254 KB (**Measured**). The rest is room for Leptos and our UI, not yet measured |
| Editor JS | **180 KB** | 154 KB **Measured** |
| CSS | **20 KB** | Target |

CI fails if any budget is exceeded. The WASM build uses a separate profile (`opt-level = "z"`, LTO, one codegen unit) so the server stays optimized for speed. If the first real build is over budget, we first try splitting the room page into its own WASM file, then revisit the number with you.

---

## 4. Data model

### 4.1 Postgres

| Table | Columns | Notes |
|---|---|---|
| `users` | `id` uuid PK, `github_id` bigint unique, `login`, `avatar_url`, `created_at` | The GitHub access token is never stored |
| `rooms` | `id` uuid PK, `owner_id` FK, `title`, `language`, `link_epoch` int, `created_at`, `last_active_at`, `deleted_at` | Raising `link_epoch` invalidates old links |
| `room_members` | (`room_id`, `user_id`) PK, `role`, `link_epoch`, `joined_at` | Role is `editor` or `viewer`, and counts only for the current epoch. The owner is in `rooms.owner_id` |
| `room_state` | `room_id` PK, `state` bytea, `updated_at` | Compacted yrs document |
| `room_updates` | `id` bigserial PK, `room_id` FK, `payload` bytea, `created_at` | Append-only log since the last compaction |
| `versions` | `id` uuid PK, `room_id` FK, `kind`, `label`, `text`, `sha256`, `language`, `created_by`, `created_at` | Kind is `auto`, `manual` or `pre_restore` |
| `runs` | `id` uuid PK, `room_id` FK, `user_id` FK, `language`, `status`, `exit_code`, `output`, `duration_ms`, `created_at`, `finished_at` | A partial unique index allows one active run per room |

- **Loading a room** reads `room_state` and `room_updates` in one repeatable-read transaction, so compaction cannot happen between the two reads.
- **Compaction** runs after 500 updates or when a room empties. It takes the advisory lock `hashtextextended('compact:' || room_id, 0)` and does nothing if another instance holds it. It then merges the rows it read, and deletes *exactly those row IDs*. Deleting "everything up to the highest ID" could lose a row that got a lower ID but committed later.
- **Versions store plain text**, not yrs snapshots. yrs can only rebuild old snapshots when garbage collection is off (**Documented**), which would make every document grow forever.
- **Restore** is an ordinary edit: the server computes the difference between current and old text and applies it. Nobody needs to reload, and nothing is erased from history.

### 4.2 Redis

| Key or channel | Purpose | Expiry |
|---|---|---|
| `room:{id}` channel | Updates, presence, repair, run output and control events between instances | None |
| `session:{hash}` | Login and guest sessions. A guest's roles are stored here, because guests have no row in `users`. The key is an HMAC of the ID in the cookie, so reading Redis is not enough to use a session | 7 days |
| `oauth:{state}` | A login that has started | 10 minutes |
| `authors:{room}:{session}` | New authors that a session has added to a room (R38) | 7 days |
| `rl:{scope}:{subject}` | Rate-limit counters | Length of the window |

Each channel message carries its sender's instance ID, so an instance ignores its own messages.

Presence has no key of its own. Each instance publishes changes at once and its complete list every 10 s. The others forget an instance that has been silent for 30 s.

### 4.3 Shareable links

- A link looks like `/r/{room_id}?k={token}`. The token is an HMAC of the room ID, role and `link_epoch`, made with a server secret, so links are not stored in the database.
- Opening a link checks the token, records the role, and redirects to `/r/{room_id}`. The token leaves the address bar and never reaches other sites through the `Referer` header.
- "Reset links" raises `link_epoch`. Old links stop working, and everyone who joined through them loses access, except the owner.

---

## 5. Protocols

**Endpoint:** `GET /ws/rooms/{room_id}` with subprotocol `collab.v1`.

These checks happen **before** the upgrade:

| Check | Failure |
|---|---|
| `Origin` matches our own site | 403 |
| Valid user or guest session | 401 |
| Room exists and the caller has a role in it | 404 for both, so room IDs cannot be probed |
| Client offers `collab.v1` | 426 |
| The room has fewer than 150 connections | 503 |
| The server is not shutting down | 503 |
| Connection rate limit | 429 |

The WebSocket carries only live data. Run, save version, restore and settings are server functions over HTTPS.

### 5.1 Binary frames: document sync

The first byte is the type. Update payloads use yrs v1 encoding.

| Type | Name | Direction | Payload |
|---|---|---|---|
| `0x01` | `SYNC_REQUEST` | both | State vector: "this is what I have" |
| `0x02` | `SYNC_REPLY` | both | `seq: u32`, then the missing updates |
| `0x03` | `UPDATE` | both | `seq: u32`, then an update |
| `0x04` | `ACK` | server to client | `seq: u32`: everything up to here is saved in Postgres |

`seq` is little-endian and counts up per connection. Server-sent frames use 0.

### 5.2 Text frames: JSON control messages

| `t` | Direction | Fields |
|---|---|---|
| `welcome` | server | `conn_id`, `role`, `name`, `color`, `language`, `limits` |
| `cursor` | client | `anchor`, `head`: positions that stay attached to nearby text as it moves |
| `presence` | server | `upsert: [{conn_id, name, color, avatar_url, anchor, head}]`, `remove: [conn_id]` |
| `language` | server | `language` |
| `version` | server | `id`, `kind`, `label`, `created_at` |
| `run` | server | `run_id`, `event`: `started`, `output` or `finished`, plus event data |
| `error` | server | `code`, `message`, `retry_after_ms` |
| `restarting` | server | `reconnect_after_ms` |

**Clients never send their own name or color.** They send only a cursor, and the server attaches the identity from the session. The standard Yjs presence format lets a client claim to be anyone, which is one reason we use our own.

### 5.3 Connection sequence

```text
client                                   server
  | ---- upgrade (cookie, Origin) -------> |  checks from the table above
  | <--- welcome ------------------------- |
  | <--- presence (everyone) ------------- |
  | ---- SYNC_REQUEST(my state) ---------> |
  | <--- SYNC_REPLY(what I miss) --------- |
  | <--- SYNC_REQUEST(server state) ------ |  editors only, never viewers
  | ---- SYNC_REPLY(what server misses) -> |
  | <--- ACK ----------------------------- |
  | <=== UPDATE / cursor / presence =====> |
```

Reconnecting uses the same sequence, so offline edits need no special path.

### 5.4 Close codes

| Code | Meaning | Client reaction |
|---|---|---|
| 1009 | Frame larger than 1 MiB | Show an error, reload the document |
| 1012 | Server restarting | Reconnect after the given delay |
| 4400 | Malformed or unexpected frame | Show an error, do not retry |
| 4401 | Session expired | Ask to log in again |
| 4403 | Not allowed, or access removed | Show "no access", do not retry |
| 4404 | Room deleted | Go to the room list |
| 4408 | Client too slow to read | Reconnect and resync |
| 4409 | Document size limit reached | Reload the server's copy, show an error |
| 4429 | Too many messages, or processing time used up (R36) | Reconnect after the given delay |

Reconnect delay starts at 0.5 s and doubles up to 15 s, with random jitter so clients do not all return at once. The server pings every 20 s and drops a connection after 45 s of silence.

### 5.5 HTTP endpoints

Pages arrive in Phase 5. They use the same endpoints. Bodies are JSON, and errors look like `{"error": "code"}`.

| Request | Success | Who |
|---|---|---|
| `GET /auth/github?next=/path` | 303 to GitHub. `next` must be a path on our own site | Anyone |
| `GET /auth/callback` | 303 to `next`; to `/?login=cancelled` if the user cancelled | Anyone |
| `POST /auth/logout` | 204 | Logged in |
| `GET /api/me` | 200 `{id, login, avatar_url}` | Logged in, else 401 |
| `POST /api/rooms` `{title, language}` | 201 `{id}` | Logged in, else 401 |
| `GET /api/rooms/{id}` | 200 `{id, title, language, role}` | Members, else 404 |
| `PATCH /api/rooms/{id}` `{title}` | 200 | Owner, else 403 |
| `DELETE /api/rooms/{id}` | 204 | Owner, else 403 |
| `GET /api/rooms/{id}/links` | 200 `{edit, view}` as paths | Owner, else 403 |
| `POST /api/rooms/{id}/links/reset` | 200 `{edit, view}` | Owner, else 403 |
| `GET /r/{id}?k={token}` | 303 to `/r/{id}`, creates a guest session if needed | Anyone with a valid link, else 404 |
| `GET /r/{id}` | 200 | Members, else 404 |
| `GET /healthz`, `GET /readyz` | 200 | Anyone |

People without any role get 404 instead of 403 for every room request, so room IDs cannot be probed.

### 5.6 Limits

| Limit | Value |
|---|---|
| Incoming frame | 1 MiB |
| Document text | 512 KiB (UTF-8) |
| Stored document state, including deleted text | 2 MiB (measured below) |
| Text blocks in one incoming frame | 10,000 |
| New deletions in one incoming frame | 10,000 separate ranges |
| Authors in one incoming frame | 1,000 |
| Authors in one document | 10,000 (every page load that edits is a new author) |
| New authors per session and room | 1,000 (R38) |
| Processing time per connection | Burst of 1 s, refilled at 0.1 s per second (R36) |
| Connections per room | 150 |
| Outgoing queue per connection | 256 messages or 4 MiB |
| Incoming messages per connection | 60 per second, burst 120 |
| Cursor messages sent by a client | 20 per second |
| Incoming text message | 4 KiB |
| Incoming messages of one connection that wait for the room | 2 MiB, then the server stops reading from it |

These limits apply to edits from clients (section 2.3). If several instances accept edits at the same moment, a document can end up slightly over the text or state limit. It can then still be read by everyone, and edits that make it smaller are accepted.

A CRDT update cannot be removed once applied, so size is checked **before** applying:

1. **Quick check:** if current size plus incoming payload fits, apply it.
2. **Exact check:** otherwise, apply it to a temporary copy, measure the result, and accept or reject it.

The second step is needed because every update carries a few bytes besides its text. The quick check alone would reject a document of exactly 512 KiB, which R9 allows.

**Why 2 MiB.** `crates/collab-core/tests/state_size.rs` simulates long use of a document that starts at 100 KiB. Three of ten keystrokes delete, and each author gets a new client ID after 1,000 keystrokes. **Measured** on 2026-12-23:

| Use | Text at the end | State | Sync reply with nothing new |
|---|---|---|---|
| 500,000 keystrokes, about 40 at one place before moving on | 295 KiB | 1,037 KiB | 53 KiB |
| 500,000 keystrokes, about 10 at one place | 294 KiB | 1,592 KiB | 76 KiB |
| 20 times "replace all" with 5,175 matches | 101 KiB | 1,776 KiB | 19 KiB |
| 500 pastes and deletions of 6 to 110 KiB | 105 KiB | 164 KiB | under 1 KiB |

Typical heavy use needs half of the limit. In a document full of deleted pieces close to the limit, the largest sync reply of an honest client, with as much text pasted offline as still fits, was 373 KiB, well below the frame limit of 1 MiB. CI runs a short version that fails if the growth per keystroke gets worse. A document that does reach 2 MiB can still be read and copied into a new room.

The limits on blocks, deletions and authors exist because yrs needs much more time for some small inputs than their size suggests. **Measured** in release builds:

| Input | Time without the limit | With the limit |
|---|---|---|
| 160,000 separate deletions in a 632 kB frame | 18.5 s | Refused in 3 ms |
| Loading a document whose 25,000 authors build on each other | 5 s (50,000: over 58 s) | At most 0.25 s, with 10,000 authors |

Deletions that the document already has are not counted, because every sync reply lists them all again. A frame above a limit closes the connection with 4409. An honest user can reach the frame limits only with more than 10,000 separate changes in one frame, for example by replacing 10,001 matches at once or by making that many scattered edits offline. The reload after 4409 would lose that work, so the browser must split such changes into several frames (R37).

---

## 6. Sandbox security model

### 6.1 Assumptions

The submitted code is hostile. It will try to reach the network, read secrets, use up resources, escape the container and outlive its time limit.

**What we protect, in order:** credentials and user data, the host, other users' runs, service availability.

### 6.2 Layers

1. **Separate service.** Only the runner can access the Docker socket, which is equivalent to root on its host. The web server has no Docker access.
2. **No credentials in the runner.** It has no database, Redis or GitHub secrets. Its only secret is the token the web server uses to call it, and that token is never passed to a container.
3. **Locked container.** One new container per run, deleted afterwards and never reused.
4. **gVisor, required in production.** gVisor (`runsc`) is a second kernel that runs in user space. Sandboxed code talks to it instead of the VM's real Linux kernel. In production the runner **refuses to start** if `runsc` is missing or does not work.
5. **Separate Docker networks.** The runner shares a network only with the web server. It cannot reach Postgres or Redis.

**What this does not give us: a separate machine.** The free hosting plan has one VM, so the runner shares it with the web server, Postgres and Redis. Someone who escaped gVisor *and* the container would have root on the VM that holds all user data. Layers 2 and 5 would not stop them at that point, because root on the VM can read every container. This is why gVisor is mandatory here, and why the stored data is kept small: public GitHub profile fields and room contents, with no passwords and no GitHub tokens.

### 6.3 Container settings

| Setting | Value | Stops |
|---|---|---|
| Network | `none` | Data theft, attacks on other systems, cloud metadata access |
| Root filesystem | Read-only | Tampering, persistence |
| Writable space | 64 MiB tmpfs at `/work`, `nosuid,nodev`; `noexec` except for Rust | Filling the disk |
| User | 65534 (nobody) | Root inside the container |
| Capabilities | All dropped | Kernel attack surface |
| Privilege gain | `no-new-privileges` | setuid programs |
| Seccomp | Docker's default profile, never `unconfined` | Dangerous system calls |
| Runtime | `runsc` (gVisor), required in production; `runc` allowed locally | Direct access to the host kernel |
| Memory | 256 MiB, or 512 MiB for Rust; no swap | Memory exhaustion |
| CPU | 1 core | Starving other runs |
| Processes | 64 (see the note below) | Fork bombs |
| Open files / core dumps | 256 / 0 | Resource exhaustion |
| IPC | `none` | Shared-memory abuse |
| Wall time | 10 s, or 30 s for Rust including compilation | Infinite loops |
| Output | 64 KiB, then the run is killed | Flooding |
| Docker logging | `none`; output is read by attaching | Filling the host disk with logs |
| Mounts, devices, environment | None added | Access to the host or secrets |
| Images | Pinned by digest, pulled at deploy time only | Changed or missing images |

**Process limit and gVisor.** gVisor uses several host threads for each sandboxed process. With a host limit of 64 the whole sandbox died at about 10 processes, which would break honest programs. Under gVisor, the limit of 64 is therefore set *inside* the sandbox (`nproc`), with a host limit of 256 as a second barrier. Under `runc`, the host limit of 64 is enough.

**Evidence so far** (**Measured** with `scripts/sandbox-probe.sh`, December 2026):

| Machine | `runc` | gVisor 20261222.0 |
|---|---|---|
| Development machine, x86-64 | All checks pass | Not tested: gVisor is not installed there |
| GitHub Actions, x86-64 | All checks pass | All checks pass |
| GitHub Actions, arm64 | All checks pass | All checks pass |

- The probe covers normal programs in all three languages, identity, privileged operations, network access, memory, processes, disk, CPU and killing an endless loop.
- `rustc` peaked at about 130 MB and 2.0 s for a small optimized program on the development machine. The 512 MiB limit leaves room for larger programs and for tmpfs, which counts towards memory.
- The probe tests Docker's settings, not our runner, which does not exist yet. Rules R22 to R26 cover the runner. The Oracle VM itself also has to pass the probe before the first deploy.

### 6.4 Life of a run

1. The web server checks login, role, rate limit and source size, then inserts a `queued` row. The unique index rejects a second active run in the same room.
2. It sends the source to the runner over the private network with the shared token.
3. The runner accepts it if a slot is free: 2 by default, 1 on the production VM. Otherwise it queues up to 10, then answers 503.
4. The source enters the container through stdin and is written to `/work`. No host directory is mounted, and source text never becomes part of a shell command.
5. Output streams back to the web server and reaches everyone in the room through Redis.
6. The container is killed and removed on exit, timeout, output limit, cancellation or lost connection.
7. At startup and every minute, the runner removes leftover containers it created, identified by label. The web server marks runs stuck for more than 60 s as `lost`.

### 6.5 Risks that remain

- **Shared VM (highest risk).** A combined gVisor and container escape exposes the database and all secrets on the VM. We accept this for a zero-budget demo, not for a real product. A real product would run the sandbox on its own machine.
- **Runner takeover.** The runner controls Docker, so a bug in the runner itself is as serious as an escape. It has a small API, accepts only a language name and source text, and is not reachable from the internet.
- **CPU side channels.** Code on the same processor might infer something about other processes. gVisor does not claim to prevent this.
- **Slower app during runs.** The VM has 2 CPU cores, so only one run is active at a time there.
- **Abuse such as mining.** Login, rate limits and the 10 s limit make it unattractive.
- **Local development** may use plain `runc`, which has only the container boundary. Do not expose a local instance to the internet.

---

## 7. Application security

| Threat | Protection |
|---|---|
| Another site opens a WebSocket with the user's cookie | `Origin` check before the upgrade |
| Forged form posts (CSRF) | `SameSite=Lax` cookies plus an `Origin` check on every state-changing request |
| OAuth login attacks | Single-use `state` value tied to the session, PKCE, fixed redirect URL, new session ID at login |
| Script injection through names, titles, code or output | Rendered as text only; a CSP with nonces that allows WASM but not `eval` |
| Stolen session | `HttpOnly`, `Secure`, 7-day expiry, logout deletes it on the server |
| Leaked link | "Reset links" |
| Fake client IP to avoid limits | The proxy's IP header is trusted only when configured |
| Secrets in logs | Tokens, cookies and document text are never logged |

GitHub login requests **no scopes**, so it can read only the public profile. The access token is used once and then dropped.

**Accepted risk:** someone with edit access and a modified client can make copies of that room's document disagree. They can reuse operation IDs, place text between characters that are not neighbours, or refer to edits that never arrive. They can also split an emoji, which turns it into `�` for everyone. They could already delete all the text, so this gains them little. Other rooms are unaffected, and version history provides recovery.

---

## 8. Quality, operations and deployment

### 8.1 Test layers

| Code | Layer | Uses |
|---|---|---|
| **U** | Unit | `collab-core`, natively and in WASM |
| **P** | Property and fuzz | proptest with random edits, orders and bytes |
| **I** | Integration | Real server, real Postgres, real Redis |
| **W** | Multi-client WebSocket | Real sockets, two server instances |
| **S** | Sandbox | Real Docker, real hostile programs |
| **B** | Browser | Headless Chrome driven from Rust |
| **L** | Load | `loadgen` |
| **C** | CI check | GitHub Actions |
| **M** | Manual | Written checklist on the deployed site |

"No mocks" means Postgres, Redis, Docker and WebSockets are always real. Login tests use a real OAuth server in Docker in place of GitHub, see D4. Each test gets its own database and Redis key prefix, so tests can run in parallel.

**Server tests are black-box.** They start the real `collab-server` program with its own database and Redis prefix, and talk to it only over HTTP and WebSockets. Between the server and its Postgres and Redis sits a small TCP relay inside the test, which can cut or delay the connection. That way a test can take Redis away from one instance without disturbing the others.

### 8.2 Load test

**Scenario:** 100 clients in one room, split across 2 instances, each making 5 edits per second for 60 seconds.

| Metric | Target |
|---|---|
| Time from edit to visible on another client, p95 | 150 ms or less |
| Same, p99 | 300 ms or less |
| Unexpected disconnects | 0 |
| Final documents | All 100 identical |
| Memory per server instance | 256 MiB or less |

The README will show the measured results, including any missed target, with hardware, commit and exact command. Results from a laptop running both server and clients will be labelled as such.

### 8.3 CI

GitHub Actions runs on every push and pull request:

- `cargo fmt --check` and `cargo clippy -D warnings`, for native and WASM targets
- Unit, property, integration and WebSocket tests with Postgres and Redis service containers
- Sandbox tests on x86-64 and arm64, with both `runc` and gVisor
- Release images for `linux/arm64` and `linux/amd64`, built on native machines and published to GitHub Container Registry
- WASM release build with the size budget
- Committed editor bundle matches its source
- Browser tests
- `cargo audit`
- A 20-client, 15-second load smoke test that checks convergence, not speed

The full load test runs by hand because shared CI machines give unreliable timings.

### 8.4 Local development

- `docker compose up` starts Postgres, Redis, the runner, two web instances and the OAuth test server.
- Heavy local builds and tests run through the shared lock, so they do not compete with the Lean jobs: `~/projects/lean-bounties/scripts/heavy.sh --wait -- <command>`.
- `.env` and local tooling files are gitignored. `.env.example` contains only example values, and the server refuses to start with them in production.

### 8.5 Deployment: budget $0

No paid services are used. Plan A is the target. Plan B is used only if Oracle signup fails.

#### Plan A: one Oracle Cloud Always Free VM

**What the free tier gives (Documented, 2026-12-23):** 2 Arm CPU cores (OCPUs) and 12 GB of memory in total, plus 200 GB of disk. Many guides still say 4 cores and 24 GB; Oracle's current documentation says half of that.

| Container | Memory limit | Role |
|---|---|---|
| Caddy | 128 MB | TLS certificates, load balancing between web instances |
| web × 2 | 512 MB each | Shows live sync between instances |
| Postgres 17 | 1.5 GB | Data on a named volume |
| Redis 8 | 256 MB | No persistence |
| runner | 256 MB | Docker socket; one run at a time |
| one sandbox run | up to 512 MB | gVisor |
| **Total** | **about 3.7 GB of 12 GB** | |

- **Images** are built for `linux/arm64`. The VM only pulls them and never compiles.
- **Domain and TLS:** a free DuckDNS name with a Let's Encrypt certificate obtained by Caddy. sslip.io is the fallback; all its users share one name, so certificate rate limits are more likely.
- **Firewall:** only ports 80, 443 and SSH (keys only) are open. Postgres, Redis and the runner publish no ports.
- **Deploy:** run migrations, then replace the web instances one at a time. Caddy sends traffic only to instances that pass `/readyz`. Migrations must work with the previous version, because both run during a deploy.
- **Shutdown:** Docker sends `SIGTERM` and waits 30 s (`stop_grace_period`). The app finishes within 20 s.
- **Backups:** a nightly `pg_dump`, copied off the VM. Oracle's free tier includes 20 GB of object storage.
- **After each deploy:** a person checks login with the real GitHub, following a written checklist.

**Limits of this plan**

- **One VM is one point of failure.** Two web instances demonstrate syncing and rolling deploys, not high availability.
- **Oracle may reclaim idle VMs.** The documented test is a 7-day period in which CPU (95th percentile), network and memory use are all below 20%. A quiet demo could meet it. The whole setup must therefore be rebuildable from the repository plus a backup, and the README will include those steps.
- **Free Arm capacity is not guaranteed** in every region when the VM is created.

#### Plan B: separate free services

| Part | Service | Limits (**Documented** unless noted) |
|---|---|---|
| web × 1 | Koyeb free, or Render free | Koyeb sleeps after 1 hour without traffic (its reported size, 0.1 CPU and 512 MB, is from third parties). Render sleeps after 15 minutes and takes about 1 minute to wake |
| Postgres | Neon free | 1 GB storage, 100 compute-hours a month, sleeps after 5 minutes |
| Redis | Upstash free | 500,000 commands a month, 10 GB traffic |
| Sandbox | None | Run is disabled |

- **Run is disabled** on the hosted demo. The button stays visible, with the message "Running code is turned off on this demo. It works when you run the project locally."
- **Redis traffic does not fit the free limit as designed.** While people type, a room can publish 40 merged updates per second, or 144,000 commands an hour. That alone uses the monthly allowance in about 3.5 hours. Slower presence and repair messages would not fix it.
- **Solution:** Plan B has only one web instance, so nothing needs to be shared. A `SINGLE_INSTANCE=true` setting turns off all Redis pub/sub, presence and repair messages. Redis then holds only sessions and rate-limit counters.
- **What the demo loses:** sync between instances. It is still tested in CI and can be run locally.

---

## 9. Rules

Rule numbers are permanent. A dropped rule is marked "removed" and its number is not reused. Test names start with the rule number, for example `r03_viewer_update_is_rejected`.

### Sync and editing

**R1. Clients that have received the same edits show identical text.** Layers: U, P, W
- Must pass:
  - 5 clients on 2 instances each make 200 random edits at once; all 5 texts and both server copies are identical
  - Any set of updates, applied in any order and with duplicates, gives the same text
- Must fail:
  - A client with one update withheld is reported as different, which proves the check can detect divergence

**R2. Text positions are UTF-16 in the browser and on the server.** Layers: U, P, B
- Must pass:
  - Editing after `😀`, `é`, Arabic text and `\r\n` puts text in the same place on all clients
  - Inserting directly before, after or between two emoji works, and so does deleting or replacing a whole emoji
- Must fail:
  - An edit beyond the end of the document returns `OutOfBounds`, without a panic or any change
  - An edit whose start or end falls inside a UTF-16 surrogate pair (the middle of an emoji) returns `SplitsCharacter` and changes nothing, even if other edits in the same step are valid

**R3. Only owners and editors can change the document.** Layers: I, W
- Must pass:
  - An editor's update reaches everyone
  - A viewer receives live updates
- Must fail:
  - A viewer sends `UPDATE` or `SYNC_REPLY`: closed with 4403, document unchanged

**R4. An acknowledged edit survives a crash.** Layers: I, W
- Must pass:
  - Edit, receive `ACK`, kill the server with `SIGKILL`, restart: the edit is there
  - Edit, kill before `ACK`: the client resends after reconnecting and the edit appears once
- Must fail:
  - With Postgres unavailable, no `ACK` is sent and the UI does not show "Saved"

**R5. Edits made while disconnected are merged on reconnect.** Layers: W, B
- Must pass:
  - Two clients edit during a 30 s disconnect; both sets of edits survive
- Must fail:
  - Reconnecting after access was removed is refused with 404 and the edits are not applied
  - An edit whose predecessor was lost is not acknowledged; the server asks for what is missing, and then saves both

**R6. Instances stay in sync even when Redis loses messages.** Layers: I, W
- Must pass:
  - Redis stops for 15 s while clients on both instances edit; all converge within 15 s of its return
  - An update published while an instance is loading the room is not lost
- Must fail:
  - An instance ignores its own Redis messages; an edit is never applied or sent twice

**R7. Undo reverts only the user's own edits.** Layers: U, B
- Must pass:
  - A types, B types, A undoes: only A's text disappears; redo brings it back
- Must fail:
  - A user with no edits presses undo: nothing changes and no update is sent

**R8. Malformed input never crashes the server or affects another room.** Layers: P, I
- Must pass:
  - After 10,000 random and mutated frames, a second room still works normally
- Must fail:
  - Unknown type, truncated frame, invalid update or invalid JSON: closed with 4400, document unchanged

**R9. Size limits are checked before an edit is applied.** Layers: U, I
- Must pass:
  - Text of exactly 512 KiB is accepted
  - Two instances each accept an edit that fits, but not both together: both keep both edits, and the text can still shrink
  - After pasting and deleting 10 MB in one session, an almost empty document can still be edited, and undo still works
- Must fail:
  - An edit that would exceed the limit: closed with 4409, document unchanged
  - A frame with more than 10,000 blocks, 10,000 new deletions or 1,000 authors, or that brings the document above 10,000 authors: closed with 4409
  - A frame over 1 MiB: closed with 1009
  - The 151st connection to a room: refused with 503

**R10. Compaction never changes or loses document data.** Layers: P, I
- Must pass:
  - Text is identical before and after compaction, with edits arriving during it
- Must fail:
  - Two instances compact the same room at once: one is refused the lock and does nothing
  - An update row not read by the compaction is not deleted

**R36. One connection cannot use up the server's processing time.** Layers: U, W

Some small frames take yrs seconds to apply (section 5.6). Each connection therefore has a budget of processing time: a burst of 1 s that refills at 0.1 s per second. The budget belongs to the session and room, so reconnecting does not refill it. The budget counts only time spent computing, so a busy machine does not use it up. A single frame is also given up when it blocks its room for too long in real time. A frame is tried in small slices on a copy when it has many blocks, and is given up when the budget runs out. The real document changes only if the whole frame fits. Room work never runs on the threads that serve sockets.

- Must pass:
  - Honest heavy frames are accepted: a 500 KiB paste, 1,000 replacements in one step, and one hour of offline typing
  - While a room is under attack, a user in another room still sees edits within 1 s
- Must fail:
  - A 35 kB frame with 5,000 blocks at one position: closed with 4429 within 2 s, document unchanged, and others in the same room can still edit
  - Many smaller frames that are slow only together: closed with 4429
  - Reconnecting after 4429 and sending the same frame again: closed again within 1 s

**R38. One session cannot use up the authors of a room.** Layers: W

A document has room for 10,000 authors (section 5.6), and every page load that edits is a new one. A session can add at most 1,000 authors to one room. The count is kept in Redis for as long as a session can last, so it holds on all instances and after reconnecting.

- Must pass:
  - 1,000 new authors from one session are accepted
  - After that, other sessions can still open the room and edit
- Must fail:
  - One more new author from the same session, on another instance: closed with 4409, document unchanged

**R37. Large edits are split so that the server accepts them.** Layers: U, B (Phase 5)

The browser never sends a frame above the limits in section 5.6. It splits one edit with many separate changes into steps of at most 1,000 changes, and sends each step as its own frame. All steps together are one undo step.

- Must pass:
  - Replacing 25,000 matches at once: every frame is accepted, the server and other clients show the full result, and one undo brings the old text back
  - The same edit made while offline is accepted after reconnecting
- Must fail:
  - An edit above the text limit is refused as a whole; no part of it is sent

### Presence

**R11. Everyone sees who is online and where their cursor is.** Layers: W, B
- Must pass:
  - A user on instance A appears to a user on instance B within 1 s, with name, color and cursor
  - A cursor stays next to the same character when text is inserted before it
- Must fail:
  - After a normal disconnect, the user disappears within 2 s
  - After an instance is killed, its users disappear within 35 s

**R12. A user cannot pretend to be someone else.** Layers: I, W
- Must pass:
  - Name and color come from the session
- Must fail:
  - A `cursor` message with extra `name`, `color` or `conn_id` fields: closed with 4400
  - A name containing HTML is shown as plain text and does not run

### Rooms and access

**R13. A link gives exactly the role it was made for.** Layers: I
- Must pass:
  - An edit link gives editor and a view link gives viewer
  - An editor who opens a view link stays an editor
- Must fail:
  - A changed token, a token from another room, or a view token altered to claim edit: 404
  - Opening `/r/{id}` without a link or membership: 404

**R14. Resetting links removes access gained through the old ones.** Layers: I, W
- Must pass:
  - New links work and the owner stays connected
- Must fail:
  - An old link: 404
  - People connected through an old link, on any instance: closed with 4403 within 2 s

**R15. Only the owner can rename, delete or reset links for a room.** Layers: I
- Must pass:
  - The owner deletes the room: everyone is closed with 4404
- Must fail:
  - An editor, viewer or guest tries any of these: 403, nothing changed
  - Opening a deleted room: 404

### Login and sessions

**R16. GitHub login creates or finds exactly one user.** Layers: I, M (see D4)
- Must pass:
  - First login creates a user; the second finds the same one, even after a GitHub username change
- Must fail:
  - Missing, wrong, reused or expired `state`: 400, no session
  - Login cancelled at GitHub: back to the landing page with a message, no session

**R17. Sessions are secure and can be ended.** Layers: I
- Must pass:
  - The session ID changes at login, and the cookie is `HttpOnly`, `Secure` and `SameSite=Lax`
- Must fail:
  - A cookie used after logout: 401
  - A tampered cookie: 401

**R18. Other websites cannot act for a logged-in user.** Layers: I
- Must pass:
  - Requests from our own origin work
- Must fail:
  - WebSocket upgrade with a foreign or missing `Origin`: 403
  - State-changing request with a foreign or missing `Origin`: 403

### Version history

**R19. Versions are saved automatically and on request.** Layers: I
- Must pass:
  - An editor saves a named version with exactly the current text
  - An active room gets one automatic version every 5 minutes, even with 2 instances
- Must fail:
  - A viewer saves a version: 403
  - Nothing changed since the last version: no automatic version is created

**R20. Restore brings back the old text for everyone and can be reversed.** Layers: I, W, B
- Must pass:
  - After a restore, all connected clients show the old text without reloading
  - The text from before the restore is saved as a `pre_restore` version
- Must fail:
  - A viewer restores: 403
  - A version ID from another room: 404
  - Two restores of one version at the same moment on 2 instances: the text appears once, not doubled

### Running code

**R21. Editors who are logged in can run code, and everyone in the room sees the output.** Layers: I, S
- Must pass:
  - Hello-world in Python, JavaScript and Rust streams output to clients on both instances, with exit code 0
  - A Rust compile error shows the compiler message and a non-zero exit code
- Must fail:
  - A viewer: 403. A guest: 401
  - A second run while one is active in the room: 409
  - Runner unavailable or full: 503, and editing still works
  - Run turned off by configuration: 503 with code `run_disabled`, and the page shows the message from section 8.5

**R22. Sandboxed code has no network access.** Layers: S
- Must pass:
  - A program that uses no network runs normally
- Must fail:
  - Connecting to a public IP, a hostname, the host, Postgres, Redis or `169.254.169.254`: every attempt errors
  - Listing interfaces shows only loopback

**R23. Sandboxed code cannot exceed its limits.** Layers: S
- Must pass:
  - A program using 100 MiB for 5 seconds finishes normally
- Must fail:
  - Infinite loop: `timeout`, container gone within 2 s of the limit
  - Allocating too much memory: `out_of_memory`
  - Fork bomb: process creation fails and the runner stays responsive
  - Endless output: `output_limit` with at most 64 KiB kept
  - Writing 100 MiB to `/work`: disk-full error or `out_of_memory`

**R24. Sandboxed code cannot gain privileges or reach the host.** Layers: S
- Must pass:
  - The program runs as user 65534 with zero capabilities and seccomp active
- Must fail:
  - In production mode, the runner refuses to start when `runsc` is missing or not working
  - Writing outside `/work`, mounting, `unshare`, `ptrace` of another process, loading a kernel module, or becoming root: every attempt errors
  - The Docker socket, host files and secrets are not visible in the filesystem or environment

**R25. Runs leave nothing behind.** Layers: S
- Must pass:
  - After 50 mixed runs, no container or volume created by the runner remains
- Must fail:
  - A file written by one run is not visible to the next
  - If the runner is killed during a run, the container is removed when it restarts

**R26. Only the web server can use the runner.** Layers: I, S
- Must pass:
  - A request with the correct token runs
- Must fail:
  - Missing or wrong token: 401, no container created
  - Unknown language: 400
  - Source containing shell syntax or quotes is treated only as source and never executed by a shell

### Reliability and operations

**R27. Rate limits apply across all instances.** Layers: I

| Action | Limit |
|---|---|
| Login attempts | 10 per minute per IP |
| WebSocket connections | 30 per minute per IP |
| Creating rooms | 10 per hour per user |
| Runs | 5 per minute and 100 per day per user |
| WebSocket messages | 60 per second per connection, burst 120 |

- Must pass:
  - Use just below each limit works, and access returns after the window ends
- Must fail:
  - Exceeding a limit by alternating between instances: 429 with `Retry-After`, or close code 4429
  - A fake IP header from an untrusted source does not avoid the limit
  - If Redis is down, runs are refused with 503; other actions use a per-instance limit

**R28. A slow client cannot slow down the room.** Layers: W
- Must pass:
  - With one client not reading, the others stay within the latency target
- Must fail:
  - The slow client is closed with 4408 when its queue is full, and server memory stays bounded
  - A client that reads nothing at all is dropped 5 s later, because no close message can reach it

**R29. The server shuts down cleanly on SIGINT and SIGTERM.** Layers: I
- Must pass:
  - For each signal: clients get `restarting` and 1012, all accepted edits are saved, and the process exits with 0 within 20 s
- Must fail:
  - New connections during shutdown are refused, and `/readyz` returns 503
  - A second signal exits immediately with a non-zero code

**R30. Health checks show the real state.** Layers: I
- Must pass:
  - `/healthz` returns 200 while the process runs; `/readyz` returns 200 when Postgres and Redis respond
- Must fail:
  - `/readyz` returns 503 when either is down, without revealing addresses or credentials

**R31. Pages work before and after hydration.** Layers: I, B
- Must pass:
  - The room page HTML contains the title and first lines of code before any script runs
  - Every page hydrates without console errors
- Must fail:
  - Code containing `</script><script>` in the server-rendered preview is shown as text and does not run
  - The CSP blocks an injected inline script

**R32. Downloads stay within the size budget.** Layers: C
- Must pass:
  - WASM, JS and CSS are within the limits in section 3.5
- Must fail:
  - CI fails when a budget is set below the actual size, which proves the check works

**R33. One room supports 100 active clients.** Layers: L
- Must pass:
  - The scenario in section 8.2 meets every target
- Must fail:
  - The load tool exits non-zero if any document differs, any client disconnects or a target is missed

**R34. Secrets and private content stay out of logs and Git.** Layers: I, C
- Must pass:
  - Logs contain request ID, room ID, status and duration
- Must fail:
  - A test puts marker values in a session, link token, OAuth code and document; none appear in the logs
  - The server refuses to start in production with a missing or example secret

### Data retention

**R35. Old data is deleted on schedule, and nothing else is.** Layers: I

| Data | Kept |
|---|---|
| Automatic versions, including `pre_restore` | Latest 100 per room |
| Named versions | Latest 50 per room |
| Runs | 30 days |
| Rooms | Until 90 days without activity |

- Must pass:
  - After cleanup, a room with 101 automatic and 51 named versions keeps the newest 100 and 50
  - A room last active 89 days ago and a run 29 days old are kept
  - Deleting a room also deletes its members, document, versions and runs
- Must fail:
  - A room last active 91 days ago is gone: opening it returns 404
  - A room with someone connected is never deleted, whatever its last activity date
  - Two instances run cleanup at once: only one gets the lock, and the other does nothing

---

## 10. Decisions

Approved on 2026-12-23.

| # | Question | Decision |
|---|---|---|
| **D1** | Editor | CodeMirror 6 |
| **D2** | Joining without login | Allowed. Guests join by link with a generated name. Running code and creating rooms need login |
| **D3** | Where the sandbox runs | On the Plan A VM with Docker and gVisor. gVisor is required. Disabled on Plan B |
| **D4** | Testing GitHub login | A real OAuth server in Docker, plus a manual check with real GitHub after each deploy (details below) |
| **D5** | Leptos version | 0.8.23. Moving to 0.9 is a separate change after its stable release |
| **D6** | CodeMirror bundle | Built with esbuild and committed, with a CI check that it matches its source |
| **D7** | Redis hosting | Our own container on Plan A. Upstash free on Plan B |
| **D8** | Budget | $0. No Fly.io and no paid services |
| **D9** | Data retention | See R35 |
| **D10** | Build order | Slices, each starting with failing tests |

### D4 in detail: testing GitHub login

An automated test cannot log in to the real GitHub without a real account's password and 2FA. Tests therefore use [`mock-oauth2-server`](https://github.com/navikt/mock-oauth2-server) 8.1.0 in Docker. Despite its name, it is a standalone OAuth 2.0 and OpenID Connect server that the app talks to over HTTP. No OAuth code is faked in our tests.

It was chosen over Dex because its user-info response can carry GitHub's own fields (`id`, `login`, `avatar_url`). The app needs only different URLs in its configuration, not a test-only code path. **Measured:** version 8.1.0 returned these fields, and it rejected a reused code, a wrong PKCE verifier and an invalid access token. It has an arm64 image.

**What it does not check:** the client secret, and whether the redirect URL is registered. GitHub checks both. The manual check after each deploy covers them, and the README says so.

All other tests log in through the same server, so no test needs to know how sessions are stored.

---

## 11. Proposed phases

Each phase follows the same steps: failing tests, build, adversarial checks, independent review, results table, then your decision.

| Phase | Content | Rules |
|---|---|---|
| 1 | This specification | None |
| 2 | Workspace, CI and **failing tests** for `collab-core`. Then stop for review | R1 (U, P), R2 (U, P), R7 (U), R8 (P), R9 (U) |
| 3 | Build `collab-core` until those tests pass | Same as Phase 2 |
| 4 | Server, Postgres, Redis, WebSockets, access and login | R1 (W), R3 to R6, R8 to R18, R28 to R30, R34, R36, R38 |
| 5 | Leptos UI, editor, presence, version history, retention | R19, R20, R31, R32, R35, R37, and the browser tests for earlier rules |
| 6 | Sandbox and rate limits. This includes limits per IP address and per user on new guest sessions and new authors, because someone can get around R38 with many guest sessions | R21 to R27 |
| 7 | Load test, deployment, README, live demo | R33, manual checks |

### Known risks

| Risk | Plan |
|---|---|
| gVisor may enforce some limits differently from plain Docker | A probe script checks every limit on x86-64 and arm64 in CI before the sandbox is built |
| Oracle signup may fail, or the VM may be reclaimed | Plan B, plus rebuild steps in the README |
| WASM may exceed 650 KB | Measure in Phase 5 and split the room page if needed |
| Latency targets are estimates | Measure in Phase 7 and publish the real numbers |
| yrs is slow with many blocks at one position: a hostile 35 kB frame with 5,000 blocks took about 4 s, and slow frames can be repeated | R36 |
| One edit with 10,000 separate changes, such as "replace all", takes about 3 s | R37 |
| A room can run out of authors (10,000): after years of use, or within a second if someone with edit access does it on purpose. New people then cannot type | The text can still be read and copied into a new room. Restoring a version does not help, because it is an ordinary edit. R38 limits one session, and Phase 6 limits all sessions of one IP address or user together |
| Leptos is pre-1.0 and yrs is 0.x | Exact pins; upgrades are separate changes |
| The development machine has 6 cores and 11 GB RAM, shared with the Lean jobs | Shared lock for heavy work; full load test only when the machine is idle |
