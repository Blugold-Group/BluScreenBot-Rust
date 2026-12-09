# BluScreenbot

Club Discord bot: reaction roles (with optional admin review) and editable webhook messages.

## Run

```sh
cp .env.example .env && chmod 600 .env   # then put your token in .env
cargo run --release
```

`.env` is read from the directory you run the bot in and is gitignored. `DATABASE_PATH` defaults to `bot.db`.

## Discord setup

1. Developer Portal → your app → Bot: copy the token. No privileged intents needed.
2. Invite with scopes `bot applications.commands` and permissions:
   Manage Roles, Manage Webhooks, Manage Messages, Manage Threads, Create Private Threads,
   Send Messages, Send Messages in Threads, Embed Links, Add Reactions, Read Message History,
   Mention @everyone/@here/All Roles (or make each ping role mentionable).
3. Drag the bot's role **above** every role it should hand out.

## Commands (all admin-only)

Admins = Discord Administrators + roles added with `/adminrole add`.

- `/adminrole add|remove|list`
- `/reactrole panel channel`: opens an editor and posts a role-picker embed. Its "Roles"
  list updates itself as you add/remove roles on it.
- `/reactrole editpanel message`: opens the editor prefilled with a panel's title and text.
- `/reactrole add message emoji role review [ping_role]`: `review:true` opens a private
  thread with the user, pings `ping_role`, and shows Approve/Deny buttons.
- `/reactrole remove message emoji`, `/reactrole list`
- `/webhook post name channel [username] [avatar_url]`: opens an editor, posts an embed via webhook.
- `/webhook edit name`: opens the editor prefilled; updates the same message.
- `/webhook list`, `/webhook delete name`

Typical role setup: `/reactrole panel channel:#roles`, then `/reactrole add` with that message's
link once per role.
