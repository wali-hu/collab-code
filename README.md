# collab-code

A real-time collaborative code editor. Several people open the same link, edit the same file, see each other's cursors, and run the code in a sandbox.

All application logic is Rust, with a thin JS wrapper around CodeMirror.

> **Status: early development.** The specification is approved, and the tests for the sync core are being written before its code. Those tests fail on purpose until the code is written. There is no live demo yet.

## Design

The full design, security model and numbered rules are in [docs/SPEC.md](docs/SPEC.md).

| Part | Technology |
|---|---|
| Frontend | Leptos (server rendering and hydration), Tailwind CSS, CodeMirror 6 |
| Sync | yrs (CRDT). The same Rust crate runs in the browser and on the server |
| Backend | actix-web, Tokio, WebSockets |
| Storage | Postgres, Redis |
| Code runner | Docker with gVisor |

## Tests

Every rule in the specification has tests, named after the rule. For example, `r02_...` covers rule R2.

```sh
cargo test --workspace
```

Postgres, Redis, Docker and WebSockets are always real in tests, never mocked.

**GitHub login is the one place where the tests differ from production.** Automated tests cannot log in to a real GitHub account, so they use a real OAuth server running in Docker. After each deploy, a person also checks login against the real GitHub.
