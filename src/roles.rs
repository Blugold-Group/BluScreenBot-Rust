use crate::{Context, Data, EmbedModal, Error, guild, is_admin, member_is_admin, reply};
use poise::serenity_prelude as serenity;
use serenity::{
    ButtonStyle, ChannelId, ChannelType, CreateActionRow, CreateAllowedMentions, CreateButton,
    CreateEmbed, CreateInteractionResponse, CreateInteractionResponseFollowup,
    CreateInteractionResponseMessage, CreateMessage, CreateThread, EditMessage, GetMessages, Http,
    Mentionable, MessageId, ReactionType, RoleId, UserId,
};

const NO_ROLES: &str = "No roles yet. Add some with `/reactrole add`.";

/// The role-list embed field for a panel message.
fn roles_field(roles: &[(String, u64, bool)]) -> String {
    if roles.is_empty() {
        return NO_ROLES.into();
    }
    // ponytail: embed fields cap at 1024 chars (~30 roles); split across fields if a panel outgrows it.
    roles
        .iter()
        .map(|(emoji, role, review)| {
            let note = if *review { " (needs approval)" } else { "" };
            format!("{emoji} <@&{role}>{note}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// If `message` is a panel the bot posted, rewrite its role list from the DB.
async fn refresh_panel(ctx: Context<'_>, message: &mut serenity::Message) -> Result<(), Error> {
    let me = ctx.cache().current_user().id;
    if message.author.id != me || message.embeds.is_empty() {
        return Ok(());
    }
    let roles = ctx.data().db.message_roles(message.id.get())?;
    let embed =
        EmbedModal::from_message(message)
            .to_embed()
            .field("Roles", roles_field(&roles), false);
    message.edit(ctx, EditMessage::new().embed(embed)).await?;
    Ok(())
}

/// DB lookup key for an emoji: custom emoji by id (names can change), unicode without
/// variation selectors (clients don't always send U+FE0F consistently).
fn emoji_key(e: &ReactionType) -> String {
    match e {
        ReactionType::Custom { id, .. } => id.to_string(),
        ReactionType::Unicode(s) => s.replace('\u{FE0F}', ""),
        other => other.to_string(),
    }
}

#[derive(Debug, PartialEq)]
enum Action {
    Approve(RoleId),
    ApproveAll,
    Deny,
}

/// Button ids: `rr:a:<user>:<role>` approve one role, `rr:A:<user>` approve all,
/// `rr:d:<user>` deny the request. Everything lives in the id, so buttons survive restarts.
fn button_id(action: &Action, user: UserId) -> String {
    match action {
        Action::Approve(role) => format!("rr:a:{user}:{role}"),
        Action::ApproveAll => format!("rr:A:{user}"),
        Action::Deny => format!("rr:d:{user}"),
    }
}

fn parse_button_id(id: &str) -> Option<(Action, UserId)> {
    let mut parts = id.strip_prefix("rr:")?.split(':');
    let kind = parts.next()?;
    let user = UserId::new(parts.next()?.parse().ok()?);
    let action = match kind {
        "a" => Action::Approve(RoleId::new(parts.next()?.parse().ok()?)),
        "A" => Action::ApproveAll,
        "d" => Action::Deny, // older deny buttons carry a role after the user; not needed
        _ => return None,
    };
    Some((action, user))
}

fn role_name(ctx: &serenity::Context, guild: serenity::GuildId, role: RoleId) -> String {
    ctx.cache
        .guild(guild)
        .and_then(|g| g.roles.get(&role).map(|r| r.name.clone()))
        .unwrap_or_else(|| "role".into())
}

/// The review thread's control message: what they're waiting on, plus the buttons.
fn review_panel(
    ctx: &serenity::Context,
    guild: serenity::GuildId,
    user: UserId,
    roles: &[u64],
) -> (String, Vec<CreateActionRow>) {
    if roles.is_empty() {
        return (
            format!("Review for {} is complete.", user.mention()),
            vec![],
        );
    }
    let roles: Vec<(RoleId, String)> = roles
        .iter()
        .map(|&r| (RoleId::new(r), role_name(ctx, guild, RoleId::new(r))))
        .collect();
    let list = roles
        .iter()
        .map(|(_, name)| format!("• **{name}**"))
        .collect::<Vec<_>>()
        .join("\n");
    let content = format!(
        "{} is waiting on:\n{list}\nApprove roles one at a time, approve them all, or deny the request.",
        user.mention()
    );
    // ponytail: 4 rows × 5 buttons = 20 roles shown; switch to a select menu past that.
    let mut rows: Vec<CreateActionRow> = roles
        .chunks(5)
        .take(4)
        .map(|chunk| {
            CreateActionRow::Buttons(
                chunk
                    .iter()
                    .map(|(role, name)| {
                        let label: String = format!("Approve {name}").chars().take(80).collect();
                        CreateButton::new(button_id(&Action::Approve(*role), user))
                            .label(label)
                            .style(ButtonStyle::Success)
                    })
                    .collect(),
            )
        })
        .collect();
    rows.push(CreateActionRow::Buttons(vec![
        CreateButton::new(button_id(&Action::ApproveAll, user))
            .label("Approve all")
            .style(ButtonStyle::Primary),
        CreateButton::new(button_id(&Action::Deny, user))
            .label("Deny request")
            .style(ButtonStyle::Danger),
    ]));
    (content, rows)
}

/// Reaction roles: react to a message to get a role, optionally after admin review
#[poise::command(
    slash_command,
    guild_only,
    subcommands("panel", "editpanel", "deletepanel", "add", "remove", "list"),
    subcommand_required
)]
pub async fn reactrole(_: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Post a role-picker embed (opens an editor), then add roles to it with /reactrole add
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn panel(
    ctx: Context<'_>,
    #[description = "Channel to post in"]
    #[channel_types("Text", "News")]
    channel: serenity::GuildChannel,
) -> Result<(), Error> {
    let Some(form) = EmbedModal::ask(ctx, None).await? else {
        return Ok(());
    };
    let embed: CreateEmbed = form.to_embed().field("Roles", NO_ROLES, false);
    let msg = channel
        .send_message(ctx, CreateMessage::new().embed(embed))
        .await?;
    let link = msg.link();
    reply(
        ctx,
        format!("Posted {link}\nNow run `/reactrole add` with `message:{link}` for each role."),
    )
    .await
}

/// Edit a role-picker panel's title and text (opens an editor)
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn editpanel(
    ctx: Context<'_>,
    #[description = "Panel message link (or ID if in this channel)"] mut message: serenity::Message,
) -> Result<(), Error> {
    if message.author.id != ctx.cache().current_user().id || message.embeds.is_empty() {
        return reply(ctx, "That isn't a role panel posted by this bot.").await;
    }
    let Some(form) = EmbedModal::ask(ctx, Some(EmbedModal::from_message(&message))).await? else {
        return Ok(());
    };
    let roles = ctx.data().db.message_roles(message.id.get())?;
    let embed = form.to_embed().field("Roles", roles_field(&roles), false);
    message.edit(ctx, EditMessage::new().embed(embed)).await?;
    reply(ctx, format!("Updated {}", message.link())).await
}

/// Delete a role-picker panel and all of its reaction roles
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn deletepanel(
    ctx: Context<'_>,
    #[description = "Panel message link (or ID if in this channel)"] message: serenity::Message,
) -> Result<(), Error> {
    if message.author.id != ctx.cache().current_user().id || message.embeds.is_empty() {
        return reply(ctx, "That isn't a role panel posted by this bot.").await;
    }
    // Message first: if Discord refuses, the panel keeps working instead of losing its roles.
    message.delete(ctx).await?;
    let removed = ctx.data().db.remove_message_roles(message.id.get())?;
    reply(
        ctx,
        format!("Deleted the panel and its {removed} reaction role(s). Members keep roles they already have."),
    )
    .await
}

/// Give a role when someone reacts to a message with an emoji
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn add(
    ctx: Context<'_>,
    #[description = "Message link (or ID if in this channel)"] mut message: serenity::Message,
    #[description = "Emoji to react with"] emoji: String,
    #[description = "Role to give"] role: serenity::Role,
    #[description = "Require admin review in a private thread before granting"] review: bool,
    #[description = "Role to ping in review threads (required with review)"] ping_role: Option<
        serenity::Role,
    >,
) -> Result<(), Error> {
    if review && ping_role.is_none() {
        return reply(ctx, "`ping_role` is required when `review` is on.").await;
    }
    let emoji = ReactionType::try_from(emoji.trim())?;
    message.react(ctx, emoji.clone()).await?; // also validates the emoji
    ctx.data().db.set_reaction_role(
        guild(ctx),
        message.channel_id.get(),
        message.id.get(),
        &emoji_key(&emoji),
        &emoji.to_string(),
        role.id.get(),
        review,
        ping_role.map(|r| r.id.get()),
    )?;
    refresh_panel(ctx, &mut message).await?;
    let mode = if review { "after review" } else { "instantly" };
    reply(
        ctx,
        format!(
            "{emoji} on {} now gives {} {mode}.",
            message.link(),
            role.mention()
        ),
    )
    .await
}

/// Stop an emoji on a message from giving a role
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn remove(
    ctx: Context<'_>,
    #[description = "Message link (or ID if in this channel)"] mut message: serenity::Message,
    #[description = "Emoji"] emoji: String,
) -> Result<(), Error> {
    let emoji = ReactionType::try_from(emoji.trim())?;
    if !ctx
        .data()
        .db
        .remove_reaction_role(message.id.get(), &emoji_key(&emoji))?
    {
        return reply(ctx, "No reaction role for that emoji on that message.").await;
    }
    message
        .channel_id
        .delete_reaction(ctx, message.id, None, emoji)
        .await?; // the bot's own
    refresh_panel(ctx, &mut message).await?;
    reply(ctx, "Removed.").await
}

/// List reaction roles in this server
#[poise::command(slash_command, guild_only, check = "is_admin")]
async fn list(ctx: Context<'_>) -> Result<(), Error> {
    let g = guild(ctx);
    let rows = ctx.data().db.list_reaction_roles(g)?;
    if rows.is_empty() {
        return reply(ctx, "No reaction roles yet.").await;
    }
    // ponytail: one message, so this cuts off past ~2000 chars of mappings; paginate if that happens.
    let text = rows
        .iter()
        .map(|(c, m, emoji, role, review, ping)| {
            let review = match (review, ping) {
                (true, Some(p)) => format!(" (review, pings <@&{p}>)"),
                (true, None) => " (review)".into(),
                _ => String::new(),
            };
            format!("https://discord.com/channels/{g}/{c}/{m} {emoji} → <@&{role}>{review}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    reply(ctx, text).await
}

pub async fn on_reaction_add(
    ctx: &serenity::Context,
    data: &Data,
    r: &serenity::Reaction,
) -> Result<(), Error> {
    let (Some(guild_id), Some(user_id), Some(member)) = (r.guild_id, r.user_id, &r.member) else {
        return Ok(());
    };
    if member.user.bot {
        return Ok(());
    }
    let Some(rr) = data
        .db
        .get_reaction_role(r.message_id.get(), &emoji_key(&r.emoji))?
    else {
        return Ok(());
    };
    let role = RoleId::new(rr.role_id);
    if member.roles.contains(&role) {
        return Ok(());
    }
    // Already approved once (then un-reacted): give it back without another review.
    if !rr.review
        || data
            .db
            .is_approved(guild_id.get(), user_id.get(), role.get())?
    {
        ctx.http
            .add_member_role(guild_id, user_id, role, Some("reaction role"))
            .await?;
        return Ok(());
    }

    // One thread per person, bundling every role they're waiting on. The lock keeps a burst
    // of reactions from racing each other into duplicate threads.
    let _lock = data.review_lock.lock().await;
    let (g, u) = (guild_id.get(), user_id.get());
    let new = data.db.add_review_role(g, u, role.get())?;
    if !new {
        // Already waiting on this role: just make sure they're still in their thread.
        // If that fails the thread was deleted by hand, so fall through and open a new one.
        if let Some((thread, _)) = data.db.review_thread(g, u)?
            && ChannelId::new(thread)
                .add_thread_member(ctx, user_id)
                .await
                .is_ok()
        {
            return Ok(());
        }
    }
    let result = request_review(
        ctx,
        data,
        r.channel_id,
        guild_id,
        member,
        role,
        rr.ping_role_id,
    )
    .await;
    if result.is_err() && new {
        data.db.remove_review_role(g, u, role.get())?; // let them retry by reacting again
    }
    result
}

/// Add `role` to the person's open review thread, or open one if they don't have one.
async fn request_review(
    ctx: &serenity::Context,
    data: &Data,
    channel: ChannelId,
    guild_id: serenity::GuildId,
    member: &serenity::Member,
    role: RoleId,
    ping_role: Option<u64>,
) -> Result<(), Error> {
    let user_id = member.user.id;
    let (g, u) = (guild_id.get(), user_id.get());
    let (content, components) = review_panel(ctx, guild_id, user_id, &data.db.review_roles(g, u)?);

    let existing = match data.db.review_thread(g, u)? {
        Some((thread, panel))
            if ChannelId::new(thread)
                .add_thread_member(ctx, user_id)
                .await
                .is_ok() =>
        {
            Some((ChannelId::new(thread), MessageId::new(panel)))
        }
        _ => None,
    };

    // Mentioning the ping role in a private thread pulls its members in.
    let ping = ping_role.map(RoleId::new);
    let ping_text = ping
        .map(|p| format!("{} ", p.mention()))
        .unwrap_or_default();
    let name = role_name(ctx, guild_id, role);
    let mentions = CreateAllowedMentions::new().roles(ping).users([user_id]);

    match existing {
        Some((thread, panel)) => {
            thread
                .edit_message(
                    ctx,
                    panel,
                    EditMessage::new().content(content).components(components),
                )
                .await?;
            thread
                .send_message(
                    ctx,
                    CreateMessage::new()
                        .content(format!("{} also requested **{name}**.", user_id.mention()))
                        // Reviewers were pinged when the thread opened; don't ping again.
                        .allowed_mentions(CreateAllowedMentions::new()),
                )
                .await?;
        }
        None => {
            let thread = channel
                .create_thread(
                    ctx,
                    CreateThread::new(format!("Role review – {}", member.user.name))
                        .kind(ChannelType::PrivateThread)
                        .invitable(false),
                )
                .await?;
            thread.id.add_thread_member(ctx, user_id).await?;
            let panel = thread
                .send_message(
                    ctx,
                    CreateMessage::new()
                        .content(content)
                        .components(components)
                        .allowed_mentions(CreateAllowedMentions::new()),
                )
                .await?;
            data.db
                .set_review_thread(g, u, thread.id.get(), panel.id.get())?;
            thread
                .send_message(
                    ctx,
                    CreateMessage::new()
                        .content(format!(
                            "{ping_text}{} requested **{name}**. Please check they meet the requirements.",
                            user_id.mention()
                        ))
                        .allowed_mentions(mentions),
                )
                .await?;
        }
    }
    Ok(())
}

pub async fn on_reaction_remove(
    ctx: &serenity::Context,
    data: &Data,
    r: &serenity::Reaction,
) -> Result<(), Error> {
    let (Some(guild_id), Some(user_id)) = (r.guild_id, r.user_id) else {
        return Ok(());
    };
    if user_id == ctx.cache.current_user().id {
        return Ok(());
    }
    if let Some(rr) = data
        .db
        .get_reaction_role(r.message_id.get(), &emoji_key(&r.emoji))?
    {
        let role = RoleId::new(rr.role_id);
        ctx.http
            .remove_member_role(guild_id, user_id, role, Some("reaction removed"))
            .await?;
    }
    Ok(())
}

async fn ephemeral(
    ctx: &serenity::Context,
    i: &serenity::ComponentInteraction,
    text: String,
) -> Result<(), Error> {
    let msg = CreateInteractionResponseMessage::new()
        .content(text)
        .ephemeral(true);
    i.create_response(ctx, CreateInteractionResponse::Message(msg))
        .await?;
    Ok(())
}

pub async fn on_button(
    ctx: &serenity::Context,
    data: &Data,
    i: &serenity::ComponentInteraction,
) -> Result<(), Error> {
    let Some((action, user)) = parse_button_id(&i.data.custom_id) else {
        return Ok(());
    };
    let (Some(guild_id), Some(admin)) = (i.guild_id, i.member.as_ref()) else {
        return Ok(());
    };
    if !member_is_admin(&data.db, admin)? {
        return ephemeral(ctx, i, "Only bot admins can review requests.".into()).await;
    }

    let _lock = data.review_lock.lock().await;
    let (g, u) = (guild_id.get(), user.get());
    let pending: Vec<RoleId> = data
        .db
        .review_roles(g, u)?
        .into_iter()
        .map(RoleId::new)
        .collect();
    let (approve, deny) = match action {
        Action::Approve(role) if pending.contains(&role) => (vec![role], vec![]),
        Action::Approve(_) => (vec![], vec![]),
        Action::ApproveAll => (pending, vec![]),
        Action::Deny => (vec![], pending),
    };
    if approve.is_empty() && deny.is_empty() {
        return ephemeral(ctx, i, "That's already been handled.".into()).await;
    }

    let mut log = Vec::new();
    let mut failed = Vec::new();
    for role in approve {
        // Admin permission doesn't bypass role order: Discord only lets the bot assign roles
        // below its own highest role. Collect failures and tell the reviewer.
        match ctx
            .http
            .add_member_role(guild_id, user, role, Some("review approved"))
            .await
        {
            Ok(()) => {
                data.db.add_approval(g, u, role.get())?;
                data.db.remove_review_role(g, u, role.get())?;
                log.push(format!(
                    "✅ {} approved {} for {}.",
                    admin.mention(),
                    role.mention(),
                    user.mention()
                ));
            }
            Err(e) => failed.push(format!("{}: {e}", role.mention())),
        }
    }
    if !deny.is_empty() {
        for role in &deny {
            // Clear their reaction so they can request again later.
            for (channel, message, emoji) in data.db.reaction_sources(role.get())? {
                let emoji = ReactionType::try_from(emoji)?;
                // Ignore failures: the message may be gone or they already un-reacted.
                let _ = ChannelId::new(channel)
                    .delete_reaction(ctx, MessageId::new(message), Some(user), emoji)
                    .await;
            }
            data.db.remove_review_role(g, u, role.get())?;
        }
        let roles: Vec<String> = deny.iter().map(|r| r.mention().to_string()).collect();
        log.push(format!(
            "❌ {} denied the request ({}).",
            admin.mention(),
            roles.join(", ")
        ));
    }

    let remaining = data.db.review_roles(g, u)?;
    if remaining.is_empty() {
        data.db.remove_review_thread(g, u)?;
        data.db.schedule_deletion(i.channel_id.get(), unix_now())?;
        log.push("-# This thread will be deleted in 1 hour.".into());
    }
    let (content, components) = review_panel(ctx, guild_id, user, &remaining);
    let updated = CreateInteractionResponseMessage::new()
        .content(content)
        .components(components)
        .allowed_mentions(CreateAllowedMentions::new());
    i.create_response(ctx, CreateInteractionResponse::UpdateMessage(updated))
        .await?;
    if !log.is_empty() {
        i.channel_id
            .send_message(
                ctx,
                CreateMessage::new()
                    .content(log.join("\n"))
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await?;
    }
    if !failed.is_empty() {
        let hint = format!(
            "Couldn't give {}\nIn Server Settings → Roles, drag the bot's role above them, then try again.",
            failed.join("\n")
        );
        i.create_followup(
            ctx,
            CreateInteractionResponseFollowup::new()
                .content(hint)
                .ephemeral(true),
        )
        .await?;
    }
    Ok(())
}

const DELETE_AFTER: u64 = 60 * 60; // seconds after the decision
const WARN_BEFORE: u64 = 30 * 60; // warning lead time, only if people kept talking

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Smallest Discord snowflake at a unix time, for "messages after this moment".
fn snowflake_at(unix_secs: u64) -> u64 {
    (unix_secs * 1000 - 1_420_070_400_000) << 22
}

/// Keep this review thread from being deleted automatically
#[poise::command(slash_command, guild_only)]
pub async fn keep(ctx: Context<'_>) -> Result<(), Error> {
    if ctx.data().db.cancel_deletion(ctx.channel_id().get())? {
        ctx.say("📌 This thread will be kept.").await?;
        Ok(())
    } else {
        reply(ctx, "This channel isn't scheduled for deletion.").await
    }
}

/// Every minute: warn in, then delete, review threads past their decision.
/// State lives in the DB, so a restart picks up where it left off.
pub async fn cleanup_loop(http: std::sync::Arc<Http>, db: crate::db::Db) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        tick.tick().await;
        let pending = match db.pending_deletions() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("cleanup: {e}");
                continue;
            }
        };
        for (thread, decided_at, warned) in pending {
            if let Err(e) =
                cleanup_thread(&http, &db, ChannelId::new(thread), decided_at, warned).await
            {
                eprintln!("cleanup of thread {thread}: {e}");
            }
        }
    }
}

async fn cleanup_thread(
    http: &Http,
    db: &crate::db::Db,
    thread: ChannelId,
    decided_at: u64,
    warned: bool,
) -> Result<(), Error> {
    let now = unix_now();
    if now >= decided_at + DELETE_AFTER {
        // Drop the row first so a thread someone already deleted doesn't error forever.
        db.cancel_deletion(thread.get())?;
        thread.delete(http).await?;
    } else if !warned && now >= decided_at + DELETE_AFTER - WARN_BEFORE {
        db.mark_warned(thread.get())?; // first, so a failed send can't repeat every minute
        let after = MessageId::new(snowflake_at(decided_at));
        let since = thread
            .messages(http, GetMessages::new().after(after).limit(10))
            .await?;
        if since.iter().any(|m| !m.author.bot) {
            thread
                .say(
                    http,
                    "⏳ This thread will be deleted in 30 minutes. Run `/keep` to keep it.",
                )
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_ids_round_trip_and_fit() {
        let (u, r) = (UserId::new(u64::MAX), RoleId::new(u64::MAX));
        for action in [Action::Approve(r), Action::ApproveAll, Action::Deny] {
            let id = button_id(&action, u);
            assert!(id.len() <= 100, "Discord custom_id limit");
            assert_eq!(parse_button_id(&id), Some((action, u)));
        }
        // Deny buttons from before bundling carried a role; they still parse.
        assert_eq!(
            parse_button_id("rr:d:1:2"),
            Some((Action::Deny, UserId::new(1)))
        );
        assert_eq!(parse_button_id("rr:a:1"), None);
        assert_eq!(parse_button_id("other:a:1:2"), None);
        assert_eq!(parse_button_id("rr:x:1:2"), None);
    }

    #[test]
    fn snowflake_matches_discord_epoch() {
        let t = 1_765_000_000;
        let id = MessageId::new(snowflake_at(t));
        assert_eq!(id.created_at().unix_timestamp() as u64, t);
    }

    #[test]
    fn emoji_keys() {
        assert_eq!(emoji_key(&ReactionType::Unicode("❤️".into())), "❤");
        let custom = ReactionType::try_from("<:uwec:123456>").unwrap();
        assert_eq!(emoji_key(&custom), "123456");
    }
}
