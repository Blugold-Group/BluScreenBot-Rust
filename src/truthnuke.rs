use crate::{Context, Data, EMBED_COLOR, Error, guild, is_admin, reply};
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, CreateActionRow, CreateAllowedMentions, CreateAttachment,
    CreateButton, CreateEmbed, CreateEmbedFooter, CreateInteractionResponse,
    CreateInteractionResponseMessage,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_URL_LEN: usize = 1800;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
// ponytail: assumes Discord's 10 MiB unboosted upload limit; larger Tenor GIFs fall back to the direct URL.
const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

/// Extract a valid host from an `http://` or `https://` URL.
fn url_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host_port.split_once(':').map_or(host_port, |(h, _)| h);
    if host.is_empty() || !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    Some(host)
}

fn is_tenor_url(url: &str) -> bool {
    let Some(host) = url_host(url) else {
        return false;
    };
    host.eq_ignore_ascii_case("tenor.com")
        || host.len().checked_sub(".tenor.com".len()).is_some_and(|i| {
            host.is_char_boundary(i) && host[i..].eq_ignore_ascii_case(".tenor.com")
        })
}

/// Normalize and sanity-check a GIF URL before storing it.
fn parse_gif_url(input: &str) -> Option<&str> {
    let url = input.trim();
    let url = url
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(url);
    if url.len() > MAX_URL_LEN || url.chars().any(char::is_whitespace) || url.contains(['<', '>']) {
        return None;
    }
    url_host(url)?;
    Some(url)
}

/// Sniff a media extension from magic bytes so we never upload an HTML page as a `.gif`.
fn media_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() >= 8 && &bytes[4..8] == b"ftyp" {
        Some("mp4")
    } else if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some("webm")
    } else {
        None
    }
}

/// Iterate over the attribute bodies of `<meta ...>` tags in an HTML document.
fn meta_tags(html: &str) -> impl Iterator<Item = &str> {
    let bytes = html.as_bytes();
    let mut pos = 0;
    std::iter::from_fn(move || {
        while pos + 6 < bytes.len() {
            let rel = html[pos..].find('<')?;
            let start = pos + rel;
            let after_lt = start + 1;
            if bytes
                .get(after_lt..after_lt + 4)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"meta"))
                && bytes.get(after_lt + 4).is_some_and(u8::is_ascii_whitespace)
            {
                let mut i = after_lt + 5;
                let mut quote: Option<u8> = None;
                while i < bytes.len() {
                    let b = bytes[i];
                    match quote {
                        Some(q) if b == q => quote = None,
                        Some(_) => {}
                        None if b == b'"' || b == b'\'' => quote = Some(b),
                        None if b == b'>' => {
                            let body = &html[after_lt + 5..i];
                            pos = i + 1;
                            return Some(body.trim_end_matches('/'));
                        }
                        None => {}
                    }
                    i += 1;
                }
                return None;
            }
            pos = after_lt;
        }
        None
    })
}

/// Read an attribute value from the inside of a `<meta ...>` tag.
fn meta_attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = tag;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let name = rest[..eq].split_whitespace().last().unwrap_or("");
        rest = rest[eq + 1..].trim_start();
        let (val, after) = if let Some(q) = rest.chars().next().filter(|c| matches!(c, '"' | '\''))
        {
            let inner = &rest[1..];
            let end = inner.find(q)?;
            (&inner[..end], &inner[end + 1..])
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        if name.eq_ignore_ascii_case(key) {
            return Some(val);
        }
        rest = after;
    }
    None
}

/// Extract a direct Tenor media URL from a Tenor web page's `<meta>` tags.
fn extract_tenor_media_url(html: &str) -> Option<String> {
    let mut content_url = None;
    let mut twitter_image = None;
    for tag in meta_tags(html) {
        let Some(raw) = meta_attr(tag, "content") else {
            continue;
        };
        let candidate = raw.trim().replace("&amp;", "&");
        if !is_tenor_url(&candidate) {
            continue;
        }
        if meta_attr(tag, "property").is_some_and(|v| v.eq_ignore_ascii_case("og:image")) {
            return Some(candidate);
        }
        if meta_attr(tag, "itemprop").is_some_and(|v| v.eq_ignore_ascii_case("contentUrl")) {
            content_url = Some(candidate);
        } else if meta_attr(tag, "name").is_some_and(|v| v.eq_ignore_ascii_case("twitter:image")) {
            twitter_image = Some(candidate);
        }
    }
    content_url.or(twitter_image)
}

/// Build a safe attachment filename whose extension matches the sniffed media type.
fn attachment_filename(raw_name: &str, ext: &str) -> String {
    let without_query = raw_name.split(['?', '#']).next().unwrap_or("");
    let stem = without_query
        .rsplit_once('.')
        .map_or(without_query, |(s, _)| s);
    let clean: String = stem
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(64)
        .collect();
    if clean.is_empty() {
        format!("truthnuke.{ext}")
    } else {
        format!("{clean}.{ext}")
    }
}

enum TenorMedia {
    Attachment {
        file: CreateAttachment,
        fallback_url: String,
    },
    Url(String),
}

async fn download_url(http: &serenity::Http, url: &str) -> Result<CreateAttachment, Error> {
    tokio::time::timeout(FETCH_TIMEOUT, CreateAttachment::url(http, url))
        .await
        .map_err(|_| format!("timed out downloading {url}"))?
        .map_err(Into::into)
}

/// Download a Tenor GIF (resolving `tenor.com/view/...` and shortlinks to the actual GIF file).
async fn fetch_tenor_media(http: &serenity::Http, url: &str) -> Result<TenorMedia, Error> {
    let first = download_url(http, url).await?;
    let (media, resolved_url) = if media_extension(&first.data).is_some() {
        (first, url.to_string())
    } else {
        let html = String::from_utf8_lossy(&first.data);
        let media_url = extract_tenor_media_url(&html)
            .ok_or_else(|| format!("could not find GIF URL on Tenor page {url}"))?;
        if media_url == url {
            return Err(format!("Tenor URL {url} did not return media").into());
        }
        let media = download_url(http, &media_url).await?;
        (media, media_url)
    };

    let ext = media_extension(&media.data)
        .ok_or_else(|| format!("Tenor media {resolved_url} was not a recognized image or GIF"))?;
    if media.data.len() > MAX_UPLOAD_BYTES {
        return Ok(TenorMedia::Url(resolved_url));
    }
    let filename = attachment_filename(&media.filename, ext);
    Ok(TenorMedia::Attachment {
        file: CreateAttachment::bytes(media.data, filename),
        fallback_url: resolved_url,
    })
}

// --- local cache of downloaded Tenor GIFs ---
// Files are `<16 hex digit hash of the stored URL>-<name>.<ext>` in `Data.gif_cache`.
// ponytail: never pruned except on /truthnuke-gifs remove; each file is ≤10 MiB.

/// FNV-1a: a stable hash (std's DefaultHasher may change between Rust releases).
fn url_hash(url: &str) -> String {
    let h = url.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{h:016x}")
}

async fn find_cached(dir: &Path, url: &str) -> Option<PathBuf> {
    let prefix = format!("{}-", url_hash(url));
    let mut entries = tokio::fs::read_dir(dir).await.ok()?;
    while let Ok(Some(e)) = entries.next_entry().await {
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            return Some(e.path());
        }
    }
    None
}

async fn load_cached(dir: &Path, url: &str) -> Option<CreateAttachment> {
    let path = find_cached(dir, url).await?;
    let data = tokio::fs::read(&path).await.ok()?;
    if media_extension(&data).is_none() {
        let _ = tokio::fs::remove_file(&path).await; // corrupt; refetch next time
        return None;
    }
    let name = path.file_name()?.to_string_lossy();
    let filename = name.split_once('-').map_or("truthnuke.gif", |(_, n)| n);
    Some(CreateAttachment::bytes(data, filename.to_string()))
}

/// Write via a temp file + rename so a crash never leaves a half-written GIF behind.
async fn store_cached(dir: &Path, url: &str, file: &CreateAttachment, tmp_tag: u64) {
    let tmp = dir.join(format!(".{tmp_tag}.tmp")); // dot-prefixed: never matches a hash prefix
    let dest = dir.join(format!("{}-{}", url_hash(url), file.filename));
    let result = async {
        tokio::fs::write(&tmp, &file.data).await?;
        tokio::fs::rename(&tmp, &dest).await
    }
    .await;
    if let Err(e) = result {
        eprintln!("truthnuke: couldn't cache GIF for {url}: {e}");
        let _ = tokio::fs::remove_file(&tmp).await;
    }
}

async fn evict_cached(dir: &Path, url: &str) {
    if let Some(path) = find_cached(dir, url).await {
        let _ = tokio::fs::remove_file(path).await;
    }
}

#[derive(Debug, PartialEq)]
enum RemoveTarget<'a> {
    Id(i64),
    Url(&'a str),
}

fn parse_remove_target(input: &str) -> RemoveTarget<'_> {
    let trimmed = input.trim();
    if let Ok(id) = trimmed.strip_prefix('#').unwrap_or(trimmed).parse::<i64>() {
        return RemoveTarget::Id(id);
    }
    let url = trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(trimmed);
    RemoveTarget::Url(url)
}

// Each list page is one embed; Discord caps embed descriptions at 4096 chars.
const PAGE_ROWS: usize = 10;
const PAGE_CHARS: usize = 4000;

/// Split the stored GIFs into embed-description pages of at most PAGE_ROWS rows / PAGE_CHARS.
fn gif_pages(rows: &[(i64, String, Option<u64>)]) -> Vec<String> {
    let mut pages = vec![String::new()];
    let mut count = 0;
    for (id, url, added_by) in rows {
        let who = added_by.map_or("unknown".to_string(), |u| format!("<@{u}>"));
        let line = format!("**#{id}** · {url}\nadded by {who}");
        let page = pages.last_mut().unwrap();
        if count == PAGE_ROWS || (!page.is_empty() && page.len() + 2 + line.len() > PAGE_CHARS) {
            pages.push(String::new());
            count = 0;
        }
        let page = pages.last_mut().unwrap();
        if !page.is_empty() {
            page.push_str("\n\n");
        }
        page.push_str(&line);
        count += 1;
    }
    pages
}

/// Page `page` of the GIF list as an embed plus prev/next buttons. Buttons carry the target
/// page in their id (`tn:list:<page>`), so they keep working after a restart.
fn list_view(
    rows: &[(i64, String, Option<u64>)],
    page: usize,
) -> (CreateEmbed, Vec<CreateActionRow>) {
    if rows.is_empty() {
        let embed = CreateEmbed::new()
            .title("Truthnuke GIFs")
            .description("No truthnuke GIFs yet. Add one with `/truthnuke-gifs add`.")
            .color(EMBED_COLOR);
        return (embed, vec![]);
    }
    let pages = gif_pages(rows);
    let page = page.min(pages.len() - 1);
    let embed = CreateEmbed::new()
        .title("Truthnuke GIFs")
        .description(&pages[page])
        .footer(CreateEmbedFooter::new(format!(
            "Page {} of {} · {} GIFs",
            page + 1,
            pages.len(),
            rows.len()
        )))
        .color(EMBED_COLOR);
    if pages.len() == 1 {
        return (embed, vec![]);
    }
    let buttons = CreateActionRow::Buttons(vec![
        CreateButton::new(format!("tn:list:{}", page.saturating_sub(1)))
            .label("◀ Prev")
            .style(ButtonStyle::Secondary)
            .disabled(page == 0),
        CreateButton::new(format!("tn:list:{}", page + 1))
            .label("Next ▶")
            .style(ButtonStyle::Secondary)
            .disabled(page + 1 >= pages.len()),
    ]);
    (embed, vec![buttons])
}

/// Prev/next clicks on a `/truthnuke-gifs list` embed. The list is ephemeral, so only the admin
/// who ran the command can click; the page is re-read from the DB so it's always current.
pub async fn on_button(
    ctx: &serenity::Context,
    data: &Data,
    i: &serenity::ComponentInteraction,
) -> Result<(), Error> {
    let (Some(page), Some(guild_id)) = (
        i.data
            .custom_id
            .strip_prefix("tn:list:")
            .and_then(|p| p.parse::<usize>().ok()),
        i.guild_id,
    ) else {
        return Ok(());
    };
    let rows = data.db.list_truthnuke_gifs(guild_id.get())?;
    let (embed, components) = list_view(&rows, page);
    let msg = CreateInteractionResponseMessage::new()
        .embed(embed)
        .components(components);
    i.create_response(ctx, CreateInteractionResponse::UpdateMessage(msg))
        .await?;
    Ok(())
}

/// Drop a random truthnuke GIF in the chat
#[poise::command(slash_command, guild_only)]
pub async fn truthnuke(ctx: Context<'_>) -> Result<(), Error> {
    let Some(url) = ctx.data().db.random_truthnuke_gif(guild(ctx))? else {
        return reply(ctx, "No truthnuke GIFs have been added yet.").await;
    };
    if is_tenor_url(&url) {
        // Fetching and uploading a GIF can exceed Discord's 3-second initial response window.
        ctx.defer().await?;
        let cache = &ctx.data().gif_cache;
        let media = match load_cached(cache, &url).await {
            Some(file) => Ok(TenorMedia::Attachment {
                file,
                fallback_url: url.clone(),
            }),
            None => {
                let media = fetch_tenor_media(ctx.http(), &url).await;
                if let Ok(TenorMedia::Attachment { file, .. }) = &media {
                    store_cached(cache, &url, file, ctx.id()).await;
                }
                media
            }
        };
        let fallback = match media {
            Ok(TenorMedia::Attachment { file, fallback_url }) => {
                match ctx
                    .send(
                        poise::CreateReply::default()
                            .attachment(file)
                            .allowed_mentions(CreateAllowedMentions::new()),
                    )
                    .await
                {
                    Ok(_) => return Ok(()),
                    Err(e) => {
                        eprintln!("truthnuke: failed to upload Tenor GIF for {url}: {e}");
                        fallback_url
                    }
                }
            }
            Ok(TenorMedia::Url(resolved)) => resolved,
            Err(e) => {
                eprintln!("truthnuke: failed to fetch Tenor GIF for {url}: {e}");
                url
            }
        };
        ctx.send(
            poise::CreateReply::default()
                .content(fallback)
                .allowed_mentions(CreateAllowedMentions::new()),
        )
        .await?;
        return Ok(());
    }
    ctx.send(
        poise::CreateReply::default()
            .content(url)
            .allowed_mentions(CreateAllowedMentions::new()),
    )
    .await?;
    Ok(())
}

/// Manage the GIFs posted by /truthnuke (admin only)
#[poise::command(
    slash_command,
    guild_only,
    rename = "truthnuke-gifs",
    subcommands("add", "remove", "list"),
    subcommand_required
)]
pub async fn truthnuke_gifs(_: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Add a GIF to the /truthnuke pool
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn add(
    ctx: Context<'_>,
    #[description = "GIF URL (e.g. a Tenor or Giphy link)"] url: String,
) -> Result<(), Error> {
    let Some(url) = parse_gif_url(&url) else {
        return reply(
            ctx,
            "Please provide a valid `http://` or `https://` GIF URL.",
        )
        .await;
    };
    match ctx
        .data()
        .db
        .add_truthnuke_gif(guild(ctx), url, ctx.author().id.get())?
    {
        Some(id) => reply(ctx, format!("Added truthnuke GIF #{id}: <{url}>")).await,
        None => reply(ctx, "That GIF is already in the list.").await,
    }
}

/// Remove a GIF from the /truthnuke pool
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn remove(
    ctx: Context<'_>,
    #[description = "GIF ID (from /truthnuke-gifs list) or URL"] gif: String,
) -> Result<(), Error> {
    let g = guild(ctx);
    match parse_remove_target(&gif) {
        RemoveTarget::Id(id) => match ctx.data().db.remove_truthnuke_gif_by_id(g, id)? {
            Some(url) => {
                evict_cached(&ctx.data().gif_cache, &url).await;
                reply(ctx, format!("Removed #{id} (<{url}>).")).await
            }
            None => reply(
                ctx,
                format!(
                    "No truthnuke GIF with ID #{id}. Use `/truthnuke-gifs list` to see saved GIFs."
                ),
            )
            .await,
        },
        RemoveTarget::Url(url) => match ctx.data().db.remove_truthnuke_gif_by_url(g, url)? {
            Some(id) => {
                evict_cached(&ctx.data().gif_cache, url).await;
                reply(ctx, format!("Removed #{id} (<{url}>).")).await
            }
            None => {
                reply(
                    ctx,
                    "That GIF isn't in the list. Use `/truthnuke-gifs list` to see saved GIFs.",
                )
                .await
            }
        },
    }
}

/// List stored /truthnuke GIFs
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn list(ctx: Context<'_>) -> Result<(), Error> {
    let rows = ctx.data().db.list_truthnuke_gifs(guild(ctx))?;
    let (embed, components) = list_view(&rows, 0);
    ctx.send(
        poise::CreateReply::default()
            .embed(embed)
            .components(components)
            .ephemeral(true),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_url_validation() {
        assert_eq!(
            parse_gif_url("https://tenor.com/view/truth-nuke-12345"),
            Some("https://tenor.com/view/truth-nuke-12345")
        );
        assert_eq!(
            parse_gif_url("  <https://media.giphy.com/media/abc/giphy.gif>  "),
            Some("https://media.giphy.com/media/abc/giphy.gif")
        );
        assert_eq!(
            parse_gif_url("http://example.com/a.gif?x=1"),
            Some("http://example.com/a.gif?x=1")
        );
        assert_eq!(parse_gif_url("not a url"), None);
        assert_eq!(parse_gif_url("https://"), None);
        assert_eq!(parse_gif_url("https://localhost/a.gif"), None);
        assert_eq!(parse_gif_url("https://.example.com/a.gif"), None);
        assert_eq!(parse_gif_url("https://tenor.com/a b.gif"), None);
        assert_eq!(parse_gif_url("https://tenor.com/<@123>"), None);
        assert_eq!(
            parse_gif_url(&format!("https://tenor.com/{}", "a".repeat(MAX_URL_LEN))),
            None
        );
    }

    #[test]
    fn remove_target_parsing() {
        assert_eq!(parse_remove_target("3"), RemoveTarget::Id(3));
        assert_eq!(parse_remove_target(" #42 "), RemoveTarget::Id(42));
        assert_eq!(
            parse_remove_target("https://tenor.com/view/a-1"),
            RemoveTarget::Url("https://tenor.com/view/a-1")
        );
        assert_eq!(
            parse_remove_target("<https://tenor.com/view/a-1>"),
            RemoveTarget::Url("https://tenor.com/view/a-1")
        );
    }

    #[test]
    fn gif_list_pages() {
        assert!(list_view(&[], 0).1.is_empty()); // empty list: no buttons

        let rows: Vec<(i64, String, Option<u64>)> = (1..=25)
            .map(|i| (i, format!("https://tenor.com/view/nuke-{i}"), Some(9)))
            .collect();
        let pages = gif_pages(&rows);
        assert_eq!(pages.len(), 3); // 10 + 10 + 5
        assert!(pages[0].starts_with("**#1** · https://tenor.com/view/nuke-1\nadded by <@9>"));
        assert!(pages[2].contains("#25") && !pages[2].contains("#20 "));

        // Long URLs split by size, never past the embed limit.
        let long: Vec<(i64, String, Option<u64>)> = (1..=5)
            .map(|i| (i, format!("https://a.com/{}", "x".repeat(1700)), None))
            .collect();
        let pages = gif_pages(&long);
        assert!(pages.len() >= 3 && pages.iter().all(|p| p.len() <= PAGE_CHARS));
        assert!(pages[0].contains("added by unknown"));

        // Out-of-range page clamps to the last one; single page has no buttons.
        assert_eq!(list_view(&rows, 99).1.len(), 1);
        assert!(list_view(&rows[..3], 0).1.is_empty());
    }

    #[test]
    fn url_hash_is_stable() {
        // Pinned values: cache filenames must not change between builds.
        assert_eq!(url_hash(""), "cbf29ce484222325");
        assert_eq!(url_hash("a"), "af63dc4c8601ec8c");
        assert_ne!(
            url_hash("https://tenor.com/a"),
            url_hash("https://tenor.com/b")
        );
    }

    #[tokio::test]
    async fn gif_cache_round_trip() {
        let dir = std::env::temp_dir().join(format!("bsb-gifcache-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let url = "https://tenor.com/view/nuke-1";
        assert!(load_cached(&dir, url).await.is_none());

        let gif = CreateAttachment::bytes(b"GIF89a-data".to_vec(), "nuke.gif");
        store_cached(&dir, url, &gif, 1).await;
        let hit = load_cached(&dir, url).await.unwrap();
        assert_eq!(
            (hit.data.as_slice(), hit.filename.as_str()),
            (&b"GIF89a-data"[..], "nuke.gif")
        );
        assert!(
            load_cached(&dir, "https://tenor.com/view/other")
                .await
                .is_none()
        );

        evict_cached(&dir, url).await;
        assert!(load_cached(&dir, url).await.is_none());

        // A non-media file is treated as corrupt and dropped.
        let bad = CreateAttachment::bytes(b"<html>".to_vec(), "nuke.gif");
        store_cached(&dir, url, &bad, 2).await;
        assert!(load_cached(&dir, url).await.is_none());
        assert!(find_cached(&dir, url).await.is_none());
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[test]
    fn tenor_host_detection() {
        assert!(is_tenor_url("https://tenor.com/view/truth-nuke-12345"));
        assert!(is_tenor_url("https://TENOR.COM/bSY3R.gif"));
        assert!(is_tenor_url(
            "https://media1.tenor.com/m/abc/truth-nuke.gif"
        ));
        assert!(is_tenor_url("https://media.tenor.com/abc/truth-nuke.gif"));
        assert!(is_tenor_url("https://c.tenor.com/abc/truth-nuke.gif"));
        assert!(is_tenor_url("https://tenor.com:443/view/a-1"));
        assert!(!is_tenor_url("https://not-tenor.com/a.gif"));
        assert!(!is_tenor_url("https://tenor.com.evil.com/a.gif"));
        assert!(!is_tenor_url("https://tenor.com@evil.com/a.gif"));
        assert!(!is_tenor_url("https://klipy.com/gifs/truth-nuke"));
        assert!(!is_tenor_url("https://media.giphy.com/media/abc/giphy.gif"));
    }

    #[test]
    fn media_magic_sniffing() {
        assert_eq!(media_extension(b"GIF89a\x01\x00"), Some("gif"));
        assert_eq!(media_extension(b"GIF87a\x01\x00"), Some("gif"));
        assert_eq!(media_extension(b"RIFF\x00\x00\x00\x00WEBP"), Some("webp"));
        assert_eq!(
            media_extension(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            Some("png")
        );
        assert_eq!(media_extension(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(media_extension(b"\x00\x00\x00\x18ftypmp42"), Some("mp4"));
        assert_eq!(media_extension(&[0x1A, 0x45, 0xDF, 0xA3]), Some("webm"));
        assert_eq!(media_extension(b"<!DOCTYPE html><html>"), None);
        assert_eq!(media_extension(b""), None);
    }

    #[test]
    fn tenor_html_media_extraction() {
        let html = r#"
            <html><head>
            <meta class="dynamic" name="twitter:image" content="https://media1.tenor.com/m/tw/a.gif">
            <meta class="dynamic" property="og:title" content="Truth > Nuke GIF">
            <meta class="dynamic" property="og:image" content="https://media1.tenor.com/m/og/truth-nuke.gif">
            <meta class="dynamic" property="og:image:type" content="image/gif">
            </head></html>
        "#;
        assert_eq!(
            extract_tenor_media_url(html).as_deref(),
            Some("https://media1.tenor.com/m/og/truth-nuke.gif")
        );

        // Falls back to contentUrl / twitter:image and handles reversed attributes & single quotes.
        let fallback_html =
            r#"<meta content='https://media.tenor.com/x/y.gif?a=1&amp;b=2' itemprop='contentUrl'>"#;
        assert_eq!(
            extract_tenor_media_url(fallback_html).as_deref(),
            Some("https://media.tenor.com/x/y.gif?a=1&b=2")
        );

        // Ignores non-Tenor URLs in meta tags.
        let off_host = r#"<meta property="og:image" content="https://evil.example/a.gif">"#;
        assert_eq!(extract_tenor_media_url(off_host), None);
    }

    #[test]
    fn filename_normalization() {
        assert_eq!(attachment_filename("gong-bell.gif", "gif"), "gong-bell.gif");
        assert_eq!(
            attachment_filename("truth-nuke.png?v=1", "gif"),
            "truth-nuke.gif"
        );
        assert_eq!(attachment_filename("", "gif"), "truthnuke.gif");
        assert_eq!(attachment_filename("???", "webp"), "truthnuke.webp");
    }
}
