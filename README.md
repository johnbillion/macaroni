# Macaroni

A read-only desktop inbox for [HackerOne](https://hackerone.com/) bug bounty programs.

Browse and search reports across your program, filter by state or asset, and read full report details without leaving the app.

Macaroni rhymes with HackerOne.

![](screenshot.png)

## How it works

Macaroni mirrors your program's reports into a local SQLite database and works primarily from that mirror, so filtering and searching are instant rather than waiting on the (slow) HackerOne API. On launch it shows the latest open reports right away, then in the background it backfills every report — open and closed — page by page, and fetches each report's full detail. A progress indicator in the top bar shows what the sync is doing. Each time you open the app it also catches up on anything that changed since the last sync. All searches and filters run against the local database; the app remains **read-only** against HackerOne (it only ever issues `GET` requests).

The local database is encrypted at rest with SQLCipher using a random key held in your macOS keychain, so report contents aren't readable by anything that can't get past a keychain prompt.

## Requirements

- macOS 15 or later (Apple Silicon or Intel)
- A HackerOne API token ([create one](https://hackerone.com/users/api_tokens))

## Installing

Download the `.zip` from the [latest release](https://github.com/johnbillion/macaroni/releases), unzip it, and move `Macaroni.app` to your Applications folder.

The app is signed and notarised. If you don't trust the binary you can build it yourself via `npm install && npm run build`.

On launch the app asks for Touch ID (or your password) before it reads your credentials from the keychain.

## Usage

1. Launch the app.
2. Enter your HackerOne API username and token. They're stored securely in your macOS keychain.

On first startup it'll take a few minutes for Macaroni to sync all the reports. Once they're all in, it only pulls in updates since the last sync. This happens periodically as well as when the app window gets refocused.

The report list can be manually refreshed if necessary via the reload button at the top of the inbox table.

### Filtering

Reports can be filtered and searched from the sidebar. There are no pagination controls, all matching results are always shown.

### Discussion view

The tabs at the top left switch the main pane between the inbox and the discussion view, which lists recent activity across every report regardless of its state.

### AI-powered triage

A report can be triaged by AI from the "Triage" section near the top of the details pane of a report. This starts a fresh [WordPress Playground](https://wordpress.github.io/wordpress-playground/) site for the report, then kicks off a Claude Code session in the background that tries to reproduce the issue on that site and reports back once it's made a determination. You may see Chrome briefly pop up in your dock when Playwright MCP spawns a headless instance. You can tweak the prompt before running the triage if necessary (eg. to remove cruft from the report or provide more specific instructions).

This can take a few minutes.

When you start a triage you choose whether the site runs the latest WordPress release (the default) or trunk (the nightly build). Playground downloads WordPress when the site starts, so new releases are picked up without an app update, and the nightly is fetched again once a day. The first triage installs the Playground CLI and WP-CLI into the app's data folder, which takes a minute or two.

Each report's site is kept in the app's data folder after its triage finishes, so the files it created and the `claude --resume` command still work. Sites are deleted a week after their last run. You can delete a report's site sooner from its triage section, or delete every site from the settings dialog. Outgoing email on the site isn't sent; it's saved as JSON files in the site's `wp-content/mail` folder.

The prompt template that gets prepended to the report is editable in the app settings.

Prerequisites:

1. Claude Code installed and available on the cli as `claude`
2. Playwright MCP installed
3. Node.js 20.18 or later, with `npm`

### AI-powered duplicate detection

1. Check the checkbox next to several reports.
2. Click the Duplicates tab in the details pane on the right.
3. Click "Check for duplicates".

This will spawn a Claude Code instance in the background to determine and report back on duplicates. You can then double-check and act upon its results.

This is generally a quick operation, perhaps taking up to one minute.

Prerequisites:

1. Claude Code installed and available on the cli as `claude`

### Downloading reports

- You can download multiple reports as a zip of markdown files by checking their checkboxes and clicking the download button at the top of the inbox table.
- You can download a single report or copy its markdown from the details pane.

### UI controls

- Dark/light mode and side/bottom layout arrangement are controlled by the buttons in the top toolbar.
- Inbox table column visibility are controled via the cog at the top right of the table. They're not all shown by default.

### Keyboard shortcuts

Hit the <kbd>?</kbd> key to display a list of keyboard shortcuts.

## Settings

You can change your credentials or log out at any time from the settings dialog in the top bar. Logging out asks whether to delete the local database along with the credentials: deleting it leaves no report data on disk, while keeping it means the next login carries on from the reports already synced instead of mirroring the program from scratch.

## License

MIT
