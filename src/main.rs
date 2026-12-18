mod db;
mod roles;
mod truthnuke;
mod webhook;

use poise::serenity_prelude as serenity;
use serenity::Mentionable;

pub struct Data {
    pub db: db::Db,
    /// Serializes review-thread changes so concurrent reactions/clicks can't race.
    // ponytail: one lock for all users; per-user locks if review traffic ever gets heavy.
    pub review_lock: tokio::sync::Mutex<()>,
    /// Where downloaded Tenor GIFs are kept so /truthnuke doesn't refetch them.
    pub gif_cache: std::path::PathBuf,
}
pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Context<'a> = poise::Context<'a, Data, Error>;

/// Discord Administrators always pass, so the server can't lock itself out of the bot.
pub fn member_is_admin(db: &db::Db, member: &serenity::Member) -> Result<bool, Error> {
    if member.permissions.is_some_and(|p| p.administrator()) {
        return Ok(true);
    }
    let admin = db.admin_roles(member.guild_id.get())?;
    Ok(member.roles.iter().any(|r| admin.contains(&r.get())))
}

pub async fn is_admin(ctx: Context<'_>) -> Result<bool, Error> {
    match ctx.author_member().await {
        Some(m) => member_is_admin(&ctx.data().db, &m),
        None => Ok(false),
    }
}

pub async fn reply(ctx: Context<'_>, text: impl Into<String>) -> Result<(), Error> {
    ctx.send(poise::CreateReply::default().content(text).ephemeral(true))
        .await?;
    Ok(())
}

fn guild(ctx: Context<'_>) -> u64 {
    ctx.guild_id().expect("guild_only command").get()
}

pub const EMBED_COLOR: u32 = 0x3498DB;

/// Pop-up editor for an embed's title and text, shared by webhook messages and role panels.
#[derive(Debug, poise::Modal)]
#[name = "Edit embed"]
pub struct EmbedModal {
    #[name = "Title"]
    #[max_length = 256]
    pub title: Option<String>,
    #[name = "Text"]
    #[paragraph]
    #[max_length = 4000] // Discord caps modal inputs at 4000 (embed text allows 4096)
    pub description: String,
}

impl EmbedModal {
    /// Prefill from a message's first embed, falling back to its plain text.
    pub fn from_message(m: &serenity::Message) -> Self {
        match m.embeds.first() {
            Some(e) => Self {
                title: e.title.clone(),
                description: e.description.clone().unwrap_or_default(),
            },
            None => Self {
                title: None,
                description: m.content.clone(),
            },
        }
    }

    pub fn to_embed(self) -> serenity::CreateEmbed {
        let embed = serenity::CreateEmbed::new()
            .description(self.description)
            .color(EMBED_COLOR);
        match self.title.filter(|t| !t.trim().is_empty()) {
            Some(t) => embed.title(t),
            None => embed,
        }
    }

    /// Show the editor. Must be the command's first response. `None` if the user closes it.
    pub async fn ask(ctx: Context<'_>, defaults: Option<Self>) -> Result<Option<Self>, Error> {
        let poise::Context::Application(actx) = ctx else {
            return Ok(None);
        };
        Ok(poise::execute_modal(actx, defaults, None).await?)
    }
}

/// Manage which roles may run the bot's admin commands
#[poise::command(
    slash_command,
    guild_only,
    subcommands("adminrole_add", "adminrole_remove", "adminrole_list"),
    subcommand_required
)]
async fn adminrole(_: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Allow a role to run admin commands
#[poise::command(slash_command, guild_only, rename = "add", check = "is_admin")]
async fn adminrole_add(ctx: Context<'_>, role: serenity::Role) -> Result<(), Error> {
    ctx.data().db.add_admin_role(guild(ctx), role.id.get())?;
    reply(
        ctx,
        format!("{} can now run admin commands.", role.mention()),
    )
    .await
}

/// Stop a role from running admin commands
#[poise::command(slash_command, guild_only, rename = "remove", check = "is_admin")]
async fn adminrole_remove(ctx: Context<'_>, role: serenity::Role) -> Result<(), Error> {
    let removed = ctx.data().db.remove_admin_role(guild(ctx), role.id.get())?;
    reply(
        ctx,
        if removed {
            "Removed."
        } else {
            "That role wasn't an admin role."
        },
    )
    .await
}

/// List admin roles
#[poise::command(slash_command, guild_only, rename = "list", check = "is_admin")]
async fn adminrole_list(ctx: Context<'_>) -> Result<(), Error> {
    let roles = ctx.data().db.admin_roles(guild(ctx))?;
    let text = if roles.is_empty() {
        "No admin roles yet (Discord Administrators can always run commands).".to_string()
    } else {
        roles
            .iter()
            .map(|r| format!("<@&{r}>"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    reply(ctx, text).await
}

async fn handle_event(
    ctx: &serenity::Context,
    event: &serenity::FullEvent,
    data: &Data,
) -> Result<(), Error> {
    match event {
        serenity::FullEvent::ReactionAdd { add_reaction } => {
            roles::on_reaction_add(ctx, data, add_reaction).await
        }
        serenity::FullEvent::ReactionRemove { removed_reaction } => {
            roles::on_reaction_remove(ctx, data, removed_reaction).await
        }
        serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(i),
        } => {
            if i.data.custom_id.starts_with("tn:") {
                truthnuke::on_button(ctx, data, i).await
            } else {
                roles::on_button(ctx, data, i).await
            }
        }
        _ => Ok(()),
    }
}

/// A real environment variable wins; otherwise read `KEY=VALUE` from `.env` in the working dir.
fn config(key: &str) -> Option<String> {
    std::env::var(key).ok().or_else(|| {
        std::fs::read_to_string(".env")
            .ok()?
            .lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim().trim_matches('"').to_string())
    })
}

/// Milliseconds since Discord created the snowflake `id` (its creation time is in the id).
fn snowflake_age_ms(id: u64) -> u64 {
    let created = (id >> 22) + 1_420_070_400_000;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    now.saturating_sub(created)
}

/// Diagnostic: Discord gives a command 3 s to get its first reply. Log commands that reached
/// us late, so a timeout can be pinned on delivery (gateway/network) rather than our code.
/// Assumes the host clock is NTP-synced; a skewed clock shows up as a constant offset.
async fn log_late_delivery(ctx: Context<'_>) {
    let age = snowflake_age_ms(ctx.id());
    if age > 1500 {
        eprintln!(
            "/{} reached the bot {age} ms after it was sent (Discord allows 3000 ms to reply)",
            ctx.command().qualified_name
        );
    }
}

/// Keep a connection to Discord's API open. reqwest drops connections idle for 90 s, so
/// after a quiet spell the next command's first reply had to redo DNS + TCP + TLS before it
/// could answer. On a slow host that can exceed Discord's 3 s reply window, which is why
/// the first command after a while timed out and an immediate retry worked.
async fn keep_http_warm(http: std::sync::Arc<serenity::Http>) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        tick.tick().await;
        if let Err(e) = http.get_gateway().await {
            eprintln!("keep-warm request failed: {e}");
        }
    }
}

async fn on_error(err: poise::FrameworkError<'_, Data, Error>) {
    match err {
        poise::FrameworkError::CommandCheckFailed {
            ctx, error: None, ..
        } => {
            let _ = reply(ctx, "You need a bot admin role to use this.").await;
        }
        poise::FrameworkError::Command { error, ctx, .. } => {
            eprintln!(
                "/{} failed {} ms after it was sent: {error}",
                ctx.command().qualified_name,
                snowflake_age_ms(ctx.id())
            );
            let _ = reply(ctx, format!("Something went wrong: {error}")).await;
        }
        poise::FrameworkError::EventHandler { error, .. } => eprintln!("event handler: {error}"),
        other => {
            if let Err(e) = poise::builtins::on_error(other).await {
                eprintln!("error while handling error: {e}");
            }
        }
    }
}

#[tokio::main]
async fn main() {
    let token = config("DISCORD_TOKEN").expect("set DISCORD_TOKEN in .env");
    let db_path = config("DATABASE_PATH").unwrap_or_else(|| "bot.db".into());
    let db = db::Db::open(&db_path).expect("open database");
    let gif_cache: std::path::PathBuf = config("GIF_CACHE_DIR")
        .unwrap_or_else(|| "gif_cache".into())
        .into();
    std::fs::create_dir_all(&gif_cache).expect("create GIF cache dir");

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: vec![
                adminrole(),
                roles::reactrole(),
                roles::keep(),
                truthnuke::truthnuke(),
                truthnuke::truthnuke_gifs(),
                webhook::webhook(),
            ],
            event_handler: |fw, event| {
                Box::pin(handle_event(fw.serenity_context, event, fw.user_data))
            },
            on_error: |err| Box::pin(on_error(err)),
            pre_command: |ctx| Box::pin(log_late_delivery(ctx)),
            ..Default::default()
        })
        .setup(|ctx, ready, framework| {
            Box::pin(async move {
                poise::builtins::register_globally(ctx, &framework.options().commands).await?;
                println!("Logged in as {}", ready.user.name);
                tokio::spawn(roles::cleanup_loop(ctx.http.clone(), db.clone()));
                tokio::spawn(keep_http_warm(ctx.http.clone()));
                Ok(Data {
                    db,
                    review_lock: Default::default(),
                    gif_cache,
                })
            })
        })
        .build();

    let intents =
        serenity::GatewayIntents::GUILDS | serenity::GatewayIntents::GUILD_MESSAGE_REACTIONS;
    serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .await
        .expect("create client")
        .start()
        .await
        .expect("run client");
}

#[cfg(test)]
mod tests {
    #[test]
    fn snowflake_age() {
        // Discord's documented example snowflake was created at 2016-04-30T11:18:25.796Z.
        let age = super::snowflake_age_ms(175_928_847_299_117_063);
        let expected = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
            - 1_462_015_105_796;
        assert!(age.abs_diff(expected) < 1000);
    }
}
