# AGENTS.md

Discord bot for a university club server, written in Rust: reaction roles with optional admin review, and editable webhook embeds (for example, the rules). The README covers setup and commands for users. This file is for anyone changing the code.

## Stack
- `poise` 0.7 (slash commands, modals, checks) on `serenity` 0.12. Import serenity through `poise::serenity_prelude as serenity`; it is not a direct dependency.
- `rusqlite` with the `bundled` feature, a single SQLite file (`bot.db`).
- `tokio`.

## Layout
- `src/main.rs`: config loading (`.env`), the `Data` struct, the admin check (`is_admin` / `member_is_admin`), `/adminrole`, event dispatch, error handling, the shared `EmbedModal` editor and `EMBED_COLOR`.
- `src/truthnuke.rs`: `/truthnuke` (public) and `/truthnuke-gifs` (add, remove, list; admin-only).
- `src/roles.rs`: `/reactrole` (panel, editpanel, deletepanel, add, remove, list), reaction add/remove handling, review threads and their buttons, `/keep`, and the review-thread cleanup loop.
- `src/webhook.rs`: `/webhook` (post, edit, list, delete).
- `src/db.rs`: the schema (`CREATE TABLE IF NOT EXISTS` in `Db::open`) and every query. SQL lives only here.

## Commands
```sh
cargo build && cargo clippy --all-targets && cargo test   # keep clippy at zero warnings
cargo fmt
cargo run --release                                      # needs DISCORD_TOKEN in .env
```
Commands are registered globally on startup.

## Conventions
- Keep it small: a few files, no new crates for things a few lines can do, and no abstractions with a single use. Mark deliberate shortcuts with a `// ponytail:` comment that names the limit and how to lift it.
- Every admin command uses `check = "is_admin"`. Discord Administrators always pass the check so the server can't lock itself out. Button handlers call `member_is_admin` themselves.
- Command replies go out through `reply()` (ephemeral). Messages posted in channels set `allowed_mentions` explicitly so they never ping by accident.
- Discord IDs are stored as `i64` (`s()` in `db.rs`) and read back with `as u64`.
- Schema changes: add to the batch in `Db::open`. Write any migration so it is safe to rerun (see the `pending_reviews` migration) and cover it with a test in `db.rs`.
- Tests are plain `#[test]` functions: `db.rs` runs against in-memory SQLite, and `roles.rs` covers the pure helpers. There are no Discord mocks, so check behavior on a test server.

## Things that aren't obvious
- **State in button IDs:** review buttons carry their state in the `custom_id` (`rr:a:<user>:<role>`, `rr:A:<user>`, `rr:d:<user>`, max 100 characters), so they keep working after a restart. Keep older formats parseable, because old threads still have those buttons.
- **One thread per person:** a user's review is one thread (`review_threads`) holding all the roles they're waiting on (`review_roles`). `Data.review_lock` serializes every review mutation. Don't remove it, or a burst of reactions will create duplicate threads.
- **Approvals are remembered:** an approval is stored in `approvals`, so if the person removes and re-adds their reaction they get the role back without another review.
- **Emoji keys:** custom emoji are stored by ID and Unicode emoji with U+FE0F stripped (`emoji_key`). `emoji_raw` keeps the original form for display and for removing reactions.
- **Thread cleanup:** after a decision the thread is deleted an hour later by `cleanup_loop` (runs every minute; state in `thread_deletions`). At the 30-minute mark it posts a warning if anyone spoke after the decision. `/keep` cancels the deletion. Threads are deliberately not locked, so the requester can reply.
- **Role order:** Administrator does not let the bot assign roles above its own highest role. Role failures are shown to the reviewer rather than dropped.
- **Pop-up editors:** `EmbedModal::ask` must be the first response to a command. Do any slow work after it, or keep work before it under Discord's 3-second limit.
- **Keep-warm request:** `keep_http_warm` in `main.rs` calls Discord's API every 60 s so the HTTP connection never sits idle past reqwest's 90 s pool timeout. Without it, the first command after a quiet spell redid DNS + TCP + TLS and could miss Discord's 3 s reply window. `pre_command` logs commands that arrive more than 1.5 s after they were sent.
- **Tenor GIF cache:** `/truthnuke` keeps downloaded Tenor GIFs in `Data.gif_cache` (`GIF_CACHE_DIR`, default `gif_cache/`), named by a stable FNV hash of the stored URL. `/truthnuke-gifs remove` evicts the file. Don't swap the hash for `DefaultHasher`, whose output can change between Rust releases.
- **Role-picker panels:** these are bot-authored embeds whose "Roles" field is rebuilt from the database by `refresh_panel` after each `/reactrole add` or `remove`.

## Don't
- Commit `.env`, `bot.db` or `gif_cache/` (all gitignored).
- Put SQL outside `db.rs`, or hold the DB mutex across an `.await`.
