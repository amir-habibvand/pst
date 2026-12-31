# Changelog

Write what changed below "Unreleased". The release workflow turns it into the notes of the next release.

## Unreleased

## 0.1.5 (2026-12-31)

- Homebrew installs a ready-made build on Macs with Apple silicon and macOS 15 or later, so you no longer wait for it to compile.
- A script or hook that leaves a program running in the background no longer holds up Pst.
- Secrets in a collection are kept, like pinned ones. They were deleted after 10 minutes, although Pst said that collections are never removed.
- Text that was saved while the check for secrets was off is hidden when you copy it again with the check on.

## 0.1.4 (2026-12-31)

Small additions that make Pst and [Klid](https://github.com/amir-habibvand/klid) work alike.

- **Settings → Automation** has buttons to install and remove the skill for AI agents.
- `pst status --json` for scripts.
- `pst stop` works like `pst quit`, and `pst rm` like `pst delete`.

## 0.1.3 (2026-12-31)

`pst skill install` teaches AI agents to use your clipboard history. It works for Claude Code, Codex, Cursor, Gemini CLI and GitHub Copilot, and needs no Node.js. The skill is a link into the app, so later upgrades update it too. `pst skill remove` takes it away again, which you should do before you uninstall.

`pst skill` prints the guide, and `pst --help` has a short version for agents that don't have it.

## 0.1.2 (2026-12-31)

Pst now works better with AI agents such as Claude Code, Codex and Cursor, and with scripts.

- **Fixed:** `pst list --json` and `pst search --json` printed the text found in images detected as secrets. It is now hidden, like other secrets.
- `pst get`, `pst transform` and `pst save` refuse items detected as secrets. Add `--reveal` if you want them.
- `--json` shortens texts over 500 characters and marks them with `truncated`. Add `--full` for everything.
- A skill teaches agents to use your history carefully: `npx skills add amir-habibvand/pst -g`

If you have scripts that use `pst get` on secrets, or long texts from `--json`, add the options above.

## 0.1.1 (2026-12-30)

`pst ls` now works the same as `pst list`.

## 0.1.0 (2026-12-30)

The first release of Pst, a private, keyboard-first clipboard manager for macOS 14 and later.

```sh
brew install amir-habibvand/tap/pst
pst start
```

Press Control-Shift-V to see what you copied, choose an item with Return, and paste it with Command-V.

This is an early version. Please report problems under Issues.
