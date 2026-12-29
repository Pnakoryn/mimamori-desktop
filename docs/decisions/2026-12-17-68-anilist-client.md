# AniList client: reqwest with rustls on ring, tokio

Issue #68 (port step 7), the GraphQL client in `mimamori_service::anilist`.

## Context
The client needs HTTPS, JSON and timers for its retries and rate limit. librqbit (step 9) already runs on tokio and reqwest. reqwest's `rustls` feature brings aws-lc-rs, whose build needs cmake and breaks the Windows `cargo zigbuild` in CI.

## Decision
- **reqwest** with `rustls-no-provider` and `json`, no default features. `Client::new` installs **ring** as the rustls provider first; an error (one already installed) is ignored. ring is deprecated in rustls 0.23.48 for lacking post-quantum key exchange, so that one call allows `deprecated`.
- **tokio** (`rt`, `time`): the client is async. The base URL, the clock and the sleep come from `Options`, so tests use a std-only fake server and never wait.
- One client serves the list and metadata calls; the metadata calls never send the token.

## Consequences
- No post-quantum key exchange until rustls's ring provider has one or aws-lc-rs builds without cmake under zigbuild.
