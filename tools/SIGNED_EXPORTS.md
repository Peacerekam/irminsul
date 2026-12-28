# Signed Stygian Onslaught exports

Builds made with a signing key add a `signed` block to every Stygian
Onslaught export. A backend can use it to reject exports that were edited
after export.

**What it protects against:** someone editing the exported file. **What it
doesn't:** the private key is inside the program, so a determined person can
extract it and sign anything. Keep validating the data on the server too.

## Export layout

```jsonc
{
  "format": "StygianOnslaughtHistory",
  "version": 1,
  "source": "Irminsul",
  "irminsulVersion": "0.2.3",
  "exportedAt": "2026-12-04T06:30:00+01:00",
  "uid": 701464050,
  "signingKeyId": 1,
  "solo": [ ... ],
  "coop": [ ... ],
  "characters": [ { "key": "HuTao", "avatarId": 10000046, "obtainedAt": "2021-11-02T19:25:10Z" }, ... ],
  "signed": {
    "keyId": 1,
    "payload": "<base64>",
    "signature": "<base64>"
  }
}
```

- `payload` is base64 of the gzipped, compact JSON of the whole export
  except `signed`. It holds the same data as the readable part, including
  `signingKeyId` and `exportedAt`.
- `signature` is a base64 Ed25519 signature of the payload's **bytes**:
  after base64 decoding and before gunzipping.
- `keyId` says which public key to verify with, so keys can be rotated.

## Verifying on a backend

1. Look up the public key for `signed.keyId`. Reject unknown IDs.
2. Base64-decode `payload` and `signature`.
3. Verify the Ed25519 signature over the decoded payload bytes.
4. Gunzip the payload and parse it as JSON. **Use only this copy.** Ignore
   the readable part of the file, which anyone can edit.
5. Check that the parsed copy's `signingKeyId` equals `signed.keyId`.

Node.js (built-in modules only):

```js
const crypto = require('crypto');
const zlib = require('zlib');

// Public keys by key ID, as printed by the key generator (base64).
const PUBLIC_KEYS = { 1: '<base64 public key>' };

function verifyExport(doc) {
  const signed = doc.signed;
  if (!signed || !(signed.keyId in PUBLIC_KEYS)) throw new Error('unsigned or unknown key');

  // Wrap the raw 32-byte Ed25519 key in the standard SPKI header.
  const spki = Buffer.concat([
    Buffer.from('302a300506032b6570032100', 'hex'),
    Buffer.from(PUBLIC_KEYS[signed.keyId], 'base64'),
  ]);
  const key = crypto.createPublicKey({ key: spki, format: 'der', type: 'spki' });

  const payload = Buffer.from(signed.payload, 'base64');
  const signature = Buffer.from(signed.signature, 'base64');
  if (!crypto.verify(null, payload, key, signature)) throw new Error('bad signature');

  const data = JSON.parse(zlib.gunzipSync(payload));
  if (data.signingKeyId !== signed.keyId) throw new Error('key ID mismatch');
  return data;
}
```

Any language with an Ed25519 library works the same way. For example, in
Python with the `cryptography` package, use
`Ed25519PublicKey.from_public_bytes(raw_key).verify(signature, payload)`.

## Making signed builds

1. Generate a key pair once:

   ```
   cargo run --example signing_keygen
   ```

   It prints a private key (64 hex characters) and the matching public key.
   Keep the private key secret and out of the repository, for example in a
   password manager. Put the public key in your backend.

2. Build with the private key in the environment (PowerShell):

   ```powershell
   $env:IRMINSUL_SIGNING_KEY = "<private key>"
   $env:IRMINSUL_SIGNING_KEY_ID = "1"   # optional, defaults to 1
   cargo build --release
   ```

   The build prints `Signing Stygian exports with key 1, public key ...`.
   Check that the public key matches the one your backend has.

3. Distribute `target\release\irminsul.exe`. Builds made without
   `IRMINSUL_SIGNING_KEY` work normally but produce unsigned exports.

**GitHub releases:** the "Create Release" workflow signs its builds with the
repository secret `IRMINSUL_SIGNING_KEY`, and stops if it isn't set. The key ID
comes from the optional repository variable `IRMINSUL_SIGNING_KEY_ID`.

The key is stored in the program XORed with a random mask, so it doesn't
show up in a plain search of the file. That only deters casual inspection.

**Rotating keys:** generate a new pair, build with a new
`IRMINSUL_SIGNING_KEY_ID`, and add the new public key to the backend under
that ID. Remove the old ID once old builds should no longer be accepted.
