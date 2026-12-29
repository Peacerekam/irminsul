// Set-ExecutionPolicy Bypass -Scope Process -Force; [System.Net.ServicePointManager]::SecurityProtocol = [System.Net.ServicePointManager]::SecurityProtocol -bor 3072; iex "&{$((New-Object System.Net.WebClient).DownloadString('https://gist.github.com/MadeBaruna/1d75c1d37d19eca71591ec8a31178235/raw/getlink.ps1'))} global"

//! Finds the wish history link the game leaves in its web cache.
//!
//! Nothing here runs on its own: the game's files are read, and the link is
//! checked with HoYoverse's server, only when the user asks for the link.
//!
//! The link contains a temporary key to the user's wish history, so neither
//! log it nor include it in errors.

use std::env;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use reqwest::Url;
use serde::Deserialize;
use tokio::fs;
use tokio::io::{AsyncBufReadExt, BufReader};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// `retcode` for a link whose key has expired.
const RETCODE_AUTHKEY_TIMEOUT: i32 = -101;

/// Find the most recent wish history link and check that it still works.
pub async fn find_working_url() -> Result<String> {
    let data_dir = get_data_dir(&output_log_path()?).await?;
    let mut cache_path = get_web_cache_dir(data_dir).await?;
    cache_path.push("Cache/Cache_Data/data_2");

    let data = fs::read(&cache_path)
        .await
        .with_context(|| format!("could not open file {cache_path:?}"))?;
    let url = last_wish_url(&String::from_utf8_lossy(&data))?.ok_or_else(|| {
        anyhow!("No wish history link found. Open Wish History in game, then try again.")
    })?;

    validate_url(&url).await?;
    tracing::info!("found a working wish history link");

    Ok(url)
}

fn output_log_path() -> Result<PathBuf> {
    let user_profile = env::var("userprofile").context("could not find userprofile var")?;
    let mut output_log_path = PathBuf::from(user_profile);
    // TODO: support Chinese version path
    output_log_path.push("AppData/LocalLow/miHoYo/Genshin Impact/output_log.txt");

    Ok(output_log_path)
}

/// The game's data directory, as mentioned in its log.
async fn get_data_dir(output_log_path: &Path) -> Result<PathBuf> {
    let file = fs::File::open(output_log_path)
        .await
        .with_context(|| format!("could not open {output_log_path:?}"))?;
    let reader = BufReader::new(file);
    let mut lines = reader.lines();

    let game_data_re = Regex::new(r"(?m).:[/\\].+(GenshinImpact_Data|YuanShen_Data)")?;
    while let Some(line) = lines.next_line().await? {
        if let Some(game_data_path) = game_data_re.find(&line) {
            return Ok(game_data_path.as_str().into());
        }
    }

    Err(anyhow!("Can't find game data path in {output_log_path:?}"))
}

async fn get_web_cache_dir(data_dir: PathBuf) -> Result<PathBuf> {
    let mut web_caches = data_dir;
    web_caches.push("webCaches");
    let mut dir = fs::read_dir(&web_caches)
        .await
        .with_context(|| format!("could not open directory {web_caches:?}"))?;
    let mut latest_dir = (SystemTime::UNIX_EPOCH, None);
    while let Some(entry) = dir.next_entry().await? {
        let metadata = entry.metadata().await?;
        if !metadata.is_dir() {
            continue;
        }
        let modified = metadata.modified()?;
        if modified > latest_dir.0 {
            latest_dir = (modified, Some(entry.path()))
        }
    }

    latest_dir
        .1
        .ok_or_else(|| anyhow!("Unable to find directory in {web_caches:?}"))
}

/// The last wish history link in the web cache's contents.
fn last_wish_url(cache: &str) -> Result<Option<String>> {
    let url_re = Regex::new("(https.+?webview_gacha.+?game_biz=)")?;

    Ok(url_re
        .find_iter(cache)
        .last()
        .map(|url| url.as_str().to_string()))
}

async fn validate_url(url: &str) -> Result<()> {
    let url = Url::parse_with_params(
        url,
        [
            ("lang", "en"),
            ("gacha_type", "301"),
            ("size", "5"),
            ("lang", "en-us"),
        ],
    )?;

    #[derive(Deserialize)]
    struct Response {
        retcode: i32,
    }

    // reqwest's errors include the URL, and with it the key.
    let response: Response = async {
        reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()?
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }
    .await
    .map_err(|e| anyhow!("Unable to check the wish history link: {}", e.without_url()))?;

    check_retcode(response.retcode)
}

fn check_retcode(retcode: i32) -> Result<()> {
    match retcode {
        0 => Ok(()),
        RETCODE_AUTHKEY_TIMEOUT => {
            bail!("The wish history link has expired. Open Wish History in game, then try again.")
        }
        _ => bail!("The wish history link doesn't work (error code {retcode})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_last_wish_url() {
        let cache = "\0\u{1}https://example.invalid/log?authkey_ver=1&auth_appid=webview_gacha\
                     &authkey=old&game_biz=hk4e_global\0\0\n\
                     junk\0https://example.invalid/log?authkey_ver=1&auth_appid=webview_gacha\
                     &authkey=new&game_biz=hk4e_global\0junk";
        assert_eq!(
            last_wish_url(cache).unwrap().as_deref(),
            Some(
                "https://example.invalid/log?authkey_ver=1&auth_appid=webview_gacha\
                 &authkey=new&game_biz="
            )
        );
    }

    #[test]
    fn no_wish_url_in_other_links() {
        let cache = "\0https://example.invalid/event?game_biz=hk4e_global\0";
        assert_eq!(last_wish_url(cache).unwrap(), None);
    }

    #[test]
    fn explains_an_expired_link() {
        check_retcode(0).unwrap();
        let expired = check_retcode(-101).unwrap_err().to_string();
        assert!(expired.contains("expired"), "{expired}");
        let other = check_retcode(-100).unwrap_err().to_string();
        assert!(other.contains("-100"), "{other}");
    }

    /// Errors are shown and logged, so they must not contain the key.
    #[tokio::test]
    async fn request_errors_hide_the_key() {
        // Bind a port and release it, so that nothing is listening there.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}/log?authkey=secret&game_biz=");

        let error = validate_url(&url).await.unwrap_err();
        assert!(!format!("{error:#} {error:?}").contains("secret"));
    }
}
