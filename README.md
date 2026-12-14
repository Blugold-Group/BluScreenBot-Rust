# BluScreenbot

Club Discord bot: reaction roles (with optional admin review), editable webhook messages, and `/truthnuke` GIFs.

## Run

```sh
cp .env.example .env && chmod 600 .env   # then put your token in .env
cargo run --release
```

`.env` is read from the directory you run the bot in and is gitignored. `DATABASE_PATH` defaults to `bot.db`. Downloaded Tenor GIFs are cached in `GIF_CACHE_DIR`
(default `gif_cache/`); deleting that folder is safe, GIFs are just re-downloaded.

## Discord setup

1. Developer Portal → your app → Bot: copy the token. No privileged intents needed.
2. Invite with scopes `bot applications.commands` and permissions:
   Manage Roles, Manage Webhooks, Manage Messages, Manage Threads, Create Private Threads,
   Send Messages, Send Messages in Threads, Embed Links, Attach Files, Add Reactions, Read Message History,
   Mention @everyone/@here/All Roles (or make each ping role mentionable).
3. Drag the bot's role **above** every role it should hand out.

## Commands

Anyone:
- `/truthnuke`: posts a random GIF from the server's saved truthnuke GIFs.

Admin-only (Admins = Discord Administrators + roles added with `/adminrole add`):

- `/adminrole add|remove|list`
- `/reactrole panel channel`: opens an editor and posts a role-picker embed. Its "Roles"
  list updates itself as you add/remove roles on it.
- `/reactrole editpanel message`: opens the editor prefilled with a panel's title and text.
- `/reactrole deletepanel message`: deletes a panel and all of its reaction roles.
- `/reactrole add message emoji role review [ping_role]`: `review:true` opens a private
  thread with the user, pings `ping_role`, and shows Approve/Deny buttons.
- `/reactrole remove message emoji`, `/reactrole list`
- `/truthnuke-gifs add url`: adds a GIF URL (e.g. a Tenor, Giphy, or direct `.gif` link) to
  the server's `/truthnuke` pool and prints its `#id`.
- `/truthnuke-gifs list`: a paged embed of saved GIFs with each one's `#id`, link, and who added
  it, with Prev/Next buttons (only visible to you).
- `/truthnuke-gifs remove gif`: removes a saved GIF by its `#id` (e.g. `#3` or `3`) or by URL.
- `/webhook post name channel [username] [avatar_url]`: opens an editor, posts an embed via webhook.
- `/webhook edit name`: opens the editor prefilled; updates the same message.
- `/webhook list`, `/webhook delete name`

Typical role setup: `/reactrole panel channel:#roles`, then `/reactrole add` with that message's
link once per role.
