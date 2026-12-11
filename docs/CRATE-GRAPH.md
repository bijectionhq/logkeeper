# Crate boundaries

The declared graph and its enforcement rules live in
[`crate-graph/rules`](../crate-graph/rules). The [implementation map](endgame/IMPLEMENTATION.md)
names the owner of the source modules.

| Crate | Responsibility |
| --- | --- |
| `logkeeper-law` | Pure decisions without I/O or external dependencies |
| `logkeeper-contract` | Public operations, identity, evidence and key types |
| `logkeeper-proto` | Canonical segment and WAL bodies, hints and signed directory |
| `logkeeper-net` | TLS identity, HTTP/2 transport and S3 object adapter |
| `keyhome` | Two-bucket key custody and erasure |
| `logkeeper-keeper` | Keeper state, durable segment and owner logs, and replay |
| `logkeeper` | Client head CAS, writer, readers and placement |
| `logkeeper-server` | Keeper process configuration and serving |
| `logkeeper-testkit` | Dev-only test doubles and conformance |

Keeper and server code never link the client or key home. The client never
links the keeper or server. Transport takes a segment service as an argument
and does not decide the store's protocol.
