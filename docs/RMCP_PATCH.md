# Vendored rmcp

`vendor/rmcp` is rmcp 3.13.0 with one patch. `Cargo.toml` selects it:

```toml
[patch.crates-io]
rmcp = { path = "vendor/rmcp" }
```

## Why

rmcp resolves OAuth discovery and token URLs through an SSRF address policy.
The policy allows private answers (RFC 1918, `100.64.0.0/10`) when the manager
is built with `new_allowing_private_addresses`, which is how zerostack builds
it. Loopback answers, however, are allowed only when the base URL itself names
`localhost` or a loopback IP literal:

```
A loopback or private address is allowed only when the base URL itself names
one: a loopback or private IP literal, or `localhost`.
```

A self-hosted MCP server whose configured name resolves to `127.0.0.1` on the
host running it — a `/etc/hosts` entry in front of a local reverse proxy, for
example `http://bifrost.noquiche/mcp` with `127.0.0.1 bifrost.noquiche` —
therefore fails login from the board with:

```
MCP authorization setup failed. Check the server and its OAuth configuration.
WARN rmcp::transport::auth::metadata_resolver: rejecting every resolved address of `bifrost.noquiche` for OAuth requests
```

No request reaches the server. The same server logs in from another machine
where that name resolves to a private (Tailscale) address, which is exactly
the asymmetry the private allowance was added for. The URL comes from the
user's own config, not from a remote peer, so loopback is the same trust
decision. Link-local, cloud-metadata and other reserved ranges stay rejected.

## The patch

Two files change:

1. `src/transport/auth/metadata_resolver.rs` —
   `MetadataAddressResolver::allowing_loopback_addresses` adds `Loopback` to
   the allowed address classes.
2. `src/transport/auth.rs` —
   `AuthorizationManager::new_allowing_private_and_loopback_addresses` builds
   the filtered client with private and loopback answers allowed, and keeps
   `allow_private_metadata_addresses` set so private-IP metadata endpoints
   behave as before. `src/extras/mcp/oauth.rs` calls this constructor.

`is_allowed_metadata_url` is unchanged: endpoints named by discovered metadata
must still be hostnames or match a loopback base URL. The hostname-to-loopback
case (the one above) only needs the resolved-address policy.

## Re-applying after an rmcp upgrade

```sh
# 1. Take the new crate into vendor/
cp -r ~/.cargo/registry/src/index.crates.io-*/rmcp-<ver>/{src,Cargo.toml,build.rs,LICENSE,README.md} vendor/rmcp/
# 2. Apply the patch, fixing the hunks if they moved
patch -p1 -d vendor/rmcp < patches/rmcp-loopback.patch
# 3. Confirm the two markers survived
grep -n new_allowing_private_and_loopback_addresses vendor/rmcp/src/transport/auth.rs
grep -n allowing_loopback_addresses vendor/rmcp/src/transport/auth/metadata_resolver.rs
```

Regenerate the patch so it matches what is on disk:

```sh
for f in src/transport/auth.rs src/transport/auth/metadata_resolver.rs; do
  diff -u "$HOME/.cargo/registry/src/index.crates.io-*/rmcp-<ver>/$f" \
          "vendor/rmcp/$f" --label "a/$f" --label "b/$f"
done > patches/rmcp-loopback.patch
```

Run the vendored policy test:

```sh
cargo test --manifest-path vendor/rmcp/Cargo.toml --lib allowing_loopback_addresses
```
