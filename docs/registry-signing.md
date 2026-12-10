# Registry signing (v0)

The extension registry is a static signed `index.json` (ADR-0017 D2):
the wire format is a 64-byte Ed25519 signature followed by the exact
index JSON bytes. Verification happens over those exact bytes — never
re-serialise the JSON before verifying.

## Keys and custody

- **Private key:** `secrets/registry-ed25519.pem` in this repository
  checkout. The whole `secrets/` directory is gitignored (`.gitignore`
  `/secrets/`); the key must never be committed. It was generated
  locally with `openssl genpkey -algorithm ED25519`. **Back it up into
  a password manager now** — the local file is the only copy, and
  losing it means the pinned public key below can never sign again.
- **Public key (pinned in the binary):**
  `79f657a2a5f9786b47ae8238b5bd17275a87900e4b97974640873e0b354500e6`
  (`PRODUCTION_REGISTRY_PUBKEY` in `crates/sovera-ext/src/registry.rs`).
- Until this key existed the constant was zeroed and every registry
  verification failed closed with `RegistryUnconfigured`.

## Signing an index

```bash
openssl pkeyutl -sign -inkey secrets/registry-ed25519.pem -rawin \
  -in index.json -out index.sig
cat index.sig index.json > index.signed
```

Verify locally before publishing:

```bash
openssl pkey -in secrets/registry-ed25519.pem -pubout -outform PEM \
  -out /tmp/registry-pub.pem
# split the wire file back into signature + index bytes, then:
openssl pkeyutl -verify -pubin -inkey /tmp/registry-pub.pem -rawin \
  -sigfile index.sig -in index.json
sovera ext registry verify index.signed   # CLI command exists (crates/sovera-term/src/main.rs ExtAction::Registry)
```

## Rotation

Generate a new keypair the same way, pin the new public key in a
binary release, and re-sign the index. Old signatures stop verifying
against the new binary; there is no key-chain or expiry mechanism in
v0. Compromise of the private key is treated the same way: rotate by
release, since clients pin exactly one key.

## Test keys

CI and unit tests sign fixtures with a fixed-seed test key
(`SigningKey::from_bytes([7u8; 32])` in `sovera-ext` tests), injected
explicitly — never the production key for fixtures. Note the precise
production-key rule as built: `release.yml` *does* use the production
key in CI, via the `REGISTRY_ED25519_PEM` secret, to Ed25519-sign
release artefacts and `SHA256SUMS` (decoding to `$RUNNER_TEMP`, 0600,
self-verifying against the pubkey derived from the same PEM, then
deleting it). Verify release signatures against the **pinned**
public key above, not only against that self-derived check. The
registry-index signing flow itself (this document) must not reuse
the production key in ordinary PR CI.
