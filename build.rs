use std::collections::hash_map::RandomState;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::path::Path;
use std::{env, io};

use flate2::Compression;
use flate2::write::GzEncoder;
use winresource::WindowsResource;

#[tokio::main]
async fn main() -> io::Result<()> {
    // Any rerun-if line turns off Cargo's default of rerunning this script
    // whenever a package file changes, so list the sources explicitly.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    // Download new game data and save it in a location to be included by the source.
    let out_dir = env::var_os("OUT_DIR").unwrap();
    embed_signing_key(Path::new(&out_dir))?;
    let cache_path = Path::new(&out_dir).join("game_data.json");

    let mut db = anime_game_data::AnimeGameData::new_with_cache(&cache_path);
    if db.needs_update().await.unwrap() {
        db.update().await.unwrap();
        let out_path = Path::new(&out_dir).join("game_data.gz");
        let f = File::create(out_path).unwrap();
        let writer = GzEncoder::new(f, Compression::best());
        db.save_to_writer(writer).unwrap();
    }

    // Add icon to windows binary.
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        WindowsResource::new()
            .set_icon("assets/icon.ico")
            .compile()?;
    }

    #[cfg(all(unix, feature = "static-libpcap"))]
    {
        println!("cargo:rustc-link-lib=static=pcap");
    }
    Ok(())
}

const SIGNING_KEY_ENV: &str = "IRMINSUL_SIGNING_KEY";
const SIGNING_KEY_ID_ENV: &str = "IRMINSUL_SIGNING_KEY_ID";

/// Embeds the export signing key from the environment, if set.
///
/// The key is stored XORed with a random mask so it doesn't appear in the
/// binary as-is.  This only stops casual inspection: anyone with the binary
/// can recover it.
fn embed_signing_key(out_dir: &Path) -> io::Result<()> {
    println!("cargo:rerun-if-env-changed={SIGNING_KEY_ENV}");
    println!("cargo:rerun-if-env-changed={SIGNING_KEY_ID_ENV}");

    let key = env::var(SIGNING_KEY_ENV).unwrap_or_default();
    let key = key.trim();
    let contents = if key.is_empty() {
        // Debug builds are routinely unsigned; a release build without the
        // key is easy to hand out by mistake.
        if env::var("PROFILE").as_deref() == Ok("release") {
            println!(
                "cargo:warning={SIGNING_KEY_ENV} is not set: this build's Stygian exports \
                 will be UNSIGNED"
            );
        }
        "pub static KEY: Option<(u32, [u8; 32], [u8; 32])> = None;
"
        .to_string()
    } else {
        let seed = parse_hex_32(key).unwrap_or_else(|| {
            panic!("{SIGNING_KEY_ENV} must be 64 hex characters (a 32 byte Ed25519 key)")
        });
        let key_id: u32 = env::var(SIGNING_KEY_ID_ENV)
            .ok()
            .map(|id| {
                id.trim().parse().unwrap_or_else(|_| {
                    panic!("{SIGNING_KEY_ID_ENV} must be a non-negative integer")
                })
            })
            .unwrap_or(1);

        let public = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
        let public_hex: String = public
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        println!(
            "cargo:warning=Signing Stygian exports with key {key_id}, public key {public_hex}"
        );

        let mask = random_bytes();
        let masked: Vec<u8> = seed.iter().zip(mask).map(|(s, m)| s ^ m).collect();
        format!(
            "pub static KEY: Option<(u32, [u8; 32], [u8; 32])> = Some(({key_id}, {masked:?}, {mask:?}));
"
        )
    };
    fs::write(out_dir.join("signing_key.rs"), contents)
}

fn parse_hex_32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Random bytes for the mask, using the standard library's randomly seeded
/// hasher so the build needs no extra dependency.
fn random_bytes() -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, chunk) in out.chunks_mut(8).enumerate() {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_usize(i);
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    out
}
