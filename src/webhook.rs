use crate::{Context, EmbedModal, Error, guild, is_admin, reply};
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, CreateWebhook, EditWebhookMessage, ExecuteWebhook, MessageId, Webhook};

/// Reuse the bot's own webhook in a channel, or create one.
async fn channel_webhook(ctx: Context<'_>, channel: ChannelId) -> Result<Webhook, Error> {
    let me = ctx.cache().current_user().id;
    let existing = channel
        .webhooks(ctx)
        .await?
        .into_iter()
        .find(|w| w.token.is_some() && w.user.as_ref().is_some_and(|u| u.id == me));
    Ok(match existing {
        Some(w) => w,
        None => {
            channel
                .create_webhook(ctx, CreateWebhook::new("BluScreen"))
                .await?
        }
    })
}

/// Bot-managed webhook messages (e.g. rules) that admins can edit in place
#[poise::command(
    slash_command,
    guild_only,
    subcommands("post", "edit", "list", "delete"),
    subcommand_required
)]
pub async fn webhook(_: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Post a new webhook embed (opens an editor)
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn post(
    ctx: Context<'_>,
    #[description = "Name to refer to it by, e.g. rules"] name: String,
    #[description = "Channel to post in"]
    #[channel_types("Text", "News")]
    channel: serenity::GuildChannel,
    #[description = "Display name for the message, e.g. Club Rules"] username: Option<String>,
    #[description = "Avatar image URL (default: the bot's picture)"] avatar_url: Option<String>,
) -> Result<(), Error> {
    if ctx
        .data()
        .db
        .get_webhook_message(guild(ctx), &name)?
        .is_some()
    {
        return reply(
            ctx,
            format!("`{name}` already exists. Use `/webhook edit`."),
        )
        .await;
    }
    let Some(form) = EmbedModal::ask(ctx, None).await? else {
        return Ok(());
    };
    let hook = channel_webhook(ctx, channel.id).await?;
    let mut exec = ExecuteWebhook::new().embed(form.to_embed());
    if let Some(u) = username {
        exec = exec.username(u);
    }
    // Default to the bot's own picture (face() falls back to Discord's default avatar).
    let avatar = avatar_url.unwrap_or_else(|| ctx.cache().current_user().face());
    exec = exec.avatar_url(avatar);
    let msg = hook
        .execute(ctx, true, exec)
        .await?
        .ok_or("Discord didn't return the message")?;
    ctx.data().db.set_webhook_message(
        guild(ctx),
        &name,
        channel.id.get(),
        &hook.url()?,
        msg.id.get(),
    )?;
    reply(ctx, format!("Posted `{name}`: {}", msg.link())).await
}

/// Edit a webhook embed (opens an editor with the current text)
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn edit(
    ctx: Context<'_>,
    #[description = "Name of the message"] name: String,
) -> Result<(), Error> {
    let Some(w) = ctx.data().db.get_webhook_message(guild(ctx), &name)? else {
        return reply(ctx, format!("No webhook message named `{name}`.")).await;
    };
    let hook = Webhook::from_url(ctx, &w.url).await?;
    let id = MessageId::new(w.message_id);
    let current = EmbedModal::from_message(&hook.get_message(ctx, None, id).await?);
    let Some(form) = EmbedModal::ask(ctx, Some(current)).await? else {
        return Ok(());
    };
    // content("") clears the plain text of messages posted before the switch to embeds.
    let edit = EditWebhookMessage::new().content("").embed(form.to_embed());
    let msg = hook.edit_message(ctx, id, edit).await?;
    reply(ctx, format!("Updated `{name}`: {}", msg.link())).await
}

/// List webhook messages
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn list(ctx: Context<'_>) -> Result<(), Error> {
    let rows = ctx.data().db.list_webhook_messages(guild(ctx))?;
    let text = if rows.is_empty() {
        "No webhook messages yet.".to_string()
    } else {
        rows.iter()
            .map(|(n, c)| format!("`{n}` in <#{c}>"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    reply(ctx, text).await
}

/// Delete a webhook message
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn delete(
    ctx: Context<'_>,
    #[description = "Name of the message"] name: String,
) -> Result<(), Error> {
    let Some(w) = ctx.data().db.get_webhook_message(guild(ctx), &name)? else {
        return reply(ctx, format!("No webhook message named `{name}`.")).await;
    };
    // Ignore failures: the message or webhook may already have been deleted by hand.
    if let Ok(hook) = Webhook::from_url(ctx, &w.url).await {
        let _ = hook
            .delete_message(ctx, None, MessageId::new(w.message_id))
            .await;
    }
    ctx.data().db.remove_webhook_message(guild(ctx), &name)?;
    reply(ctx, format!("Deleted `{name}` from <#{}>.", w.channel_id)).await
}
