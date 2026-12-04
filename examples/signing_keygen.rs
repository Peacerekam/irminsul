//! Generates an Ed25519 key pair for signing Stygian Onslaught exports.
//!
//! Run with `cargo run --example signing_keygen`.  Keep the private key out of
//! the repository; give it to release builds through the IRMINSUL_SIGNING_KEY
//! environment variable.  The public key goes to the backend that verifies
//! exports.

use base64::prelude::*;
use ed25519_dalek::SigningKey;

fn main() {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).expect("no OS random number generator");
    let key = SigningKey::from_bytes(&seed);
    let public = key.verifying_key();

    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    println!("Private key (IRMINSUL_SIGNING_KEY, keep secret):");
    println!("  {}", hex(&seed));
    println!();
    println!("Public key (for the backend):");
    println!("  hex:    {}", hex(public.as_bytes()));
    println!("  base64: {}", BASE64_STANDARD.encode(public.as_bytes()));
}
