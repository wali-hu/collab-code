# collab-code

A real-time collaborative code editor. Several people open the same link, edit the same file, see each other's cursors, and run the code in a sandbox.

All application logic is Rust, with a thin JS wrapper around CodeMirror.

> **Status: early development.** The sync core (`crates/collab-core`) and the server (`crates/server`) work and are tested. The editor and code runner do not exist yet, and there is no live demo.

## Design

The full design, security model and numbered rules are in [docs/SPEC.md](docs/SPEC.md).

| Part | Technology |
|---|---|
| Frontend | Leptos (server rendering and hydration), Tailwind CSS, CodeMirror 6 |
| Sync | yrs (CRDT). The same Rust crate runs in the browser and on the server |
| Backend | actix-web, Tokio, WebSockets |
| Storage | Postgres, Redis |
| Code runner | Docker with gVisor |

## Running the server

The settings are described in [.env.example](.env.example). The server creates its tables by itself.

```sh
cp .env.example .env   # then replace the values that start with "change-me"
set -a; . ./.env; set +a
cargo run --release -p collab-server
```

There is no user interface yet, only the HTTP and WebSocket endpoints from [section 5](docs/SPEC.md) of the specification.

## Tests

Every rule in the specification has tests, named after the rule. For example, `r02_...` covers rule R2.

```sh
docker compose -f compose.test.yml up -d --wait
cargo test --workspace
docker compose -f compose.test.yml down
```

The server tests start the real server program, often two instances of it, and talk to it only over HTTP and WebSockets.

Postgres, Redis, Docker and WebSockets are always real in tests, never mocked.

**GitHub login is the one place where the tests differ from production.** Automated tests cannot log in to a real GitHub account, so they use a real OAuth server running in Docker. After each deploy, a person also checks login against the real GitHub.
