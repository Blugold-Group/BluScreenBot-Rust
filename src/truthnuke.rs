use crate::{Context, Error, guild, is_admin, reply};
use poise::serenity_prelude::CreateAllowedMentions;
use std::fmt::Write;

const MAX_URL_LEN: usize = 1800;
const MAX_MESSAGE_LEN: usize = 2000;

/// Normalize and sanity-check a GIF URL before storing it.
fn parse_gif_url(input: &str) -> Option<&str> {
    let url = input.trim();
    let url = url
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(url);
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    if url.len() > MAX_URL_LEN || url.chars().any(char::is_whitespace) || url.contains(['<', '>']) {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    Some(url)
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
}
