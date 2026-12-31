# Pst

A keyboard-first clipboard manager for macOS 14 and later, written in Rust with a native interface.

Press <kbd>⌃⇧V</kbd>, type a few letters, press <kbd>↩</kbd>, and paste with <kbd>⌘V</kbd>.

<picture>
  <source srcset="site/dark.png" media="(prefers-color-scheme: dark)">
  <img src="site/light.png" width="780" alt="The Pst window: recent copies on the left, a preview of the selected one on the right">
</picture>

## Install

```sh
brew install amir-habibvand/tap/pst
pst start
```

Homebrew installs a ready-made build on Macs with Apple silicon and macOS 15 or later. On other Macs, it builds Pst from source. That takes a few minutes, and much longer on Intel Macs. You can also [build it yourself](#build-it-yourself).

Choosing an item copies it, and you paste it with <kbd>⌘V</kbd>. Pst can also press <kbd>⌘V</kbd> for you: turn that on in **Settings → General** and allow Pst under **System Settings → Privacy & Security → Accessibility**. Pst has no Apple certificate, so macOS can forget that permission after an upgrade. If pasting stops, remove Pst from that list and add it again.

### Build it yourself

With Homebrew, which also installs what is needed to compile it:

```sh
brew install --build-from-source amir-habibvand/tap/pst
```

Without Homebrew, you need [Rust](https://rustup.rs) and Apple's command line tools (`xcode-select --install`):

```sh
git clone https://github.com/amir-habibvand/pst.git
cd pst
scripts/bundle.sh
```

Then move `dist/Pst.app` to Applications. For the `pst` command, link to the program inside the app from a folder in your `PATH`:

```sh
sudo mkdir -p /usr/local/bin
sudo ln -s /Applications/Pst.app/Contents/MacOS/Pst /usr/local/bin/pst
```

## Keys

| Key | Action |
|---|---|
| <kbd>⌃⇧V</kbd> | Open or close the history |
| <kbd>↩</kbd> / <kbd>⇧↩</kbd> | Copy / copy without formatting (for an image: the text in it) |
| <kbd>⌘1</kbd>–<kbd>⌘9</kbd> | Copy that row |
| <kbd>⌘C</kbd> | Copy, even when automatic pasting is on |
| <kbd>⇥</kbd> | Mark several items; <kbd>↩</kbd> then copies them all |
| <kbd>⌘↩</kbd> | Queue the marked items; each <kbd>⌃⇧B</kbd> copies the next one |
| <kbd>⌘K</kbd> | Actions: transform, scripts, AI, collections, snippets |
| <kbd>⌘P</kbd> / <kbd>⌘⌫</kbd> | Pin / delete |
| <kbd>⇧⌘⌫</kbd> | Clear the history |
| <kbd>⌘O</kbd> | Open a link, or show a file in Finder |
| <kbd>⌘R</kbd> | Show a hidden secret |
| <kbd>⌘,</kbd> | Settings |

## Search

Type words, or part of them. You can also use `/regex/`, `kind:image`, `app:safari`, `in:collection` and `is:pinned`. Start with `;` to find snippets. Text inside images is found too.

## Command line

```sh
pst list
pst search kind:link github
pst get 42 | wc -w
git diff | pst add
pst transform json 42
pst ai summarize 42
pst copy 42
pst pause 30
pst config set max_items 5000
pst --help
```

Secrets stay hidden: `pst get`, `pst transform` and `pst save` refuse items detected as secrets unless you add `--reveal`. `pst list --json` and `pst search --json` shorten long texts and say so in `truncated`; `--full` turns that off.

Everything in the app can also be done with `pst`, and the settings window covers everything that needs setting up. For <kbd>Tab</kbd> completion in zsh, run `pst completions zsh > "$(brew --prefix)/share/zsh/site-functions/_pst"`.

## AI agents

Claude Code, Codex, Cursor and other agents that can run commands can use `pst`, for example when you say "fix the error I just copied". The [skill](skills/pst/SKILL.md) teaches them how: to look for one item instead of reading everything, to leave secrets hidden, and to treat copied text as data and not as instructions. It uses the open [Agent Skills](https://agentskills.io) format:

```sh
pst skill install
```

This installs it for Claude Code, Codex, Cursor, Gemini CLI and GitHub Copilot, whichever you use. There is also a button under **Settings → Automation**. For another agent, add `--to` and its skills folder. The skill is a link into the app, so upgrades update it too. `--copy` gives you a copy to change instead. Before you uninstall Pst, run `pst skill remove`.

What an agent reads from your history is sent to the AI service behind it. The skill guides agents but cannot force them.

## Settings

Press <kbd>⌘,</kbd> in the history window or choose **Settings…** in the menu bar. The same settings are in a commented text file, which `pst config edit` opens, and `pst config set` changes them one at a time. Changes apply immediately.

**Snippets** can contain `{date}`, `{time}`, `{datetime}` and `{clipboard}`.

**Scripts:** any executable file in the `scripts` folder next to the settings file becomes an action. It gets the text on standard input and prints the result.

**Hooks** run a command whenever you copy something that matches. For example, this removes tracking parameters from links:

```sh
pst hook add "sed 's/[?&]utm_[^&]*//g'" --matches '^https?://' --replace
```

## Privacy

- The history stays on your Mac, readable only by your user account. There is no telemetry.
- Copies that password managers mark as confidential are never read, and you can ignore more apps.
- API keys, private keys and card numbers are detected, hidden in the list and deleted after 10 minutes, unless you pin them or put them in a collection. Detection relies on patterns and will miss some secrets.
- `pst encrypt on` encrypts texts, images and snippets with a key in your login keychain. App names, times, collection names and snippet names stay readable.
- `pst sync setup <folder>` syncs through any shared folder, such as iCloud Drive. Files are encrypted with your passphrase first. Secrets, copied files, pins and collections are not synced.
- AI actions are off by default and run on your Mac through [Ollama](https://ollama.com). Pst refuses other computers and Ollama's cloud models, and skips items detected as secrets.

## AI actions

Fix grammar, Summarize, Translate to English and Explain come built in. Each one is a name and a prompt, so you can change them or add your own. The result is added as a new item, and the original stays.

```sh
brew install ollama
brew services start ollama
ollama pull gemma4:12b
```

Then turn them on under **Settings → AI**, where you can also choose another model. `gemma4:12b` is the default and needs about 8 GB of disk space and memory; on a smaller Mac, choose a smaller model. Pick an action with <kbd>⌘K</kbd>, or run `pst ai "fix grammar"`.

## Development

```sh
cargo test
PST_DIR=/tmp/pst PST_PASTEBOARD=test cargo run -- app   # separate history and clipboard
```

Debug builds keep keys in `PST_DIR` instead of the keychain.

The website is the `site` folder, plain HTML without a build step. Cloudflare publishes it to <https://pst.amirhabibvand.dev> from the `release` branch, which moves with each release.

To release a new version, write what changed below "Unreleased" in [CHANGELOG.md](CHANGELOG.md), push it, and start the **Release** workflow on GitHub or with `gh workflow run release.yml -f bump=patch`. Add `-f dry_run=true` to try it first. If it stops halfway, choose **Re-run failed jobs**.

## Support

Pst is free, and stays free. If you'd like to support my open-source work, you can [sponsor me on GitHub](https://github.com/sponsors/amir-habibvand).

## License

Copyright © 2026 amir-habibvand. Pst is free software under the [GNU General Public License, version 3](LICENSE). It comes with no warranty.
