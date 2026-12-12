use crate::{Context, Error, guild, is_admin, reply};
use poise::serenity_prelude::{self as serenity, CreateAllowedMentions, CreateAttachment};
use std::fmt::Write;
use std::time::Duration;

const MAX_URL_LEN: usize = 1800;
const MAX_MESSAGE_LEN: usize = 2000;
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

/// Format the stored GIFs for `/truthnuke-gifs list`, fitting within Discord's 2000-char limit.
// ponytail: truncates past 2000 chars; paginate with buttons if a server collects dozens of GIFs.
fn format_gif_list(rows: &[(i64, String)]) -> String {
    if rows.is_empty() {
        return "No truthnuke GIFs yet. Add one with `/truthnuke-gifs add`.".into();
    }
    let mut out = String::new();
    for (i, (id, url)) in rows.iter().enumerate() {
        let line = format!("#{id} — <{url}>");
        let remaining = rows.len() - i - 1;
        let sep_len = usize::from(!out.is_empty());
        // Reserve room for a trailing summary line if any rows follow this one.
        let suffix_reserve = if remaining > 0 {
            format!("\n… and {remaining} more.").len()
        } else {
            0
        };
        if out.len() + sep_len + line.len() + suffix_reserve > MAX_MESSAGE_LEN {
            let skipped = rows.len() - i;
            if !out.is_empty() {
                out.push('\n');
            }
            let _ = write!(out, "… and {skipped} more.");
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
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
        let fallback = match fetch_tenor_media(ctx.http(), &url).await {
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
    match ctx.data().db.add_truthnuke_gif(guild(ctx), url)? {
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
            Some(url) => reply(ctx, format!("Removed #{id} (<{url}>).")).await,
            None => reply(
                ctx,
                format!(
                    "No truthnuke GIF with ID #{id}. Use `/truthnuke-gifs list` to see saved GIFs."
                ),
            )
            .await,
        },
        RemoveTarget::Url(url) => match ctx.data().db.remove_truthnuke_gif_by_url(g, url)? {
            Some(id) => reply(ctx, format!("Removed #{id} (<{url}>).")).await,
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
    reply(ctx, format_gif_list(&rows)).await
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
    fn gif_list_formatting_and_truncation() {
        assert!(format_gif_list(&[]).contains("/truthnuke-gifs add"));
        let rows = vec![
            (1, "https://tenor.com/view/a-1".into()),
            (2, "https://tenor.com/view/b-2".into()),
        ];
        assert_eq!(
            format_gif_list(&rows),
            "#1 — <https://tenor.com/view/a-1>\n#2 — <https://tenor.com/view/b-2>"
        );

        let many: Vec<(i64, String)> = (1..=100)
            .map(|i| (i, format!("https://tenor.com/view/truth-nuke-{i:04}")))
            .collect();
        let text = format_gif_list(&many);
        assert!(text.len() <= MAX_MESSAGE_LEN);
        assert!(text.contains("… and "));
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
