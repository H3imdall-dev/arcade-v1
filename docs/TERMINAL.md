# Terminal

Every command the arcade answers, typed by name, and the window itself steered by typing. The same commands as the
API (`rpc.help`): a command added to arcaded is in the Terminal at once.

## Where

- **The window** (desktop app and browser `/ui/`, one page): **View → Terminal** in a theme with menus (ArcadeCore),
  **View → Terminal under the window** to dock it below the screens, **Options → Look → Terminal…** in the default look,
  or **Ctrl+`** anywhere. It is not on the tab bar.
- **The command line**: `arcade help`, `arcade <command> ...`, `arcade call <command> ...`, `arcade run <file>`
  (one command a line, `#` comments, stops at the first error) and `arcade terminal` (a prompt).

## Typing a command

    wallet.send to=@frog amount=1.5PEP chain=pep     named arguments
    wallet.send pep @frog 1.5PEP                      bare, in the order `help wallet.send` lists them

- A chain key typed first goes to `chain`.
- Values follow each parameter's type: amounts in satoshis, or in coins with the chain's ticker (`1.5PEP`,
  `2arcade`: 8 decimals, exact); `true/false/yes/no/on/off`; lists as JSON or `a,b,c`; quotes keep spaces.
- `--json` shows the raw answer (`json on` makes it the default in the window); otherwise objects read as
  `key value` lines and lists as tables.
- `help` lists the areas; `help <area>`, `help <command>`, `help <prefix>` (`help wallet.`), `help all`, `help view`.
- In the window: **Tab** completes commands, `key=` names and allowed values; **↑ ↓** history (kept in this browser);
  **Ctrl+L** clears; pasting several lines runs them in turn.

## What it asks first

`rpc.help`'s `confirm` for each command (crates/arcaded/src/commands.rs `confirm_of`):

| confirm | commands | what happens |
| --- | --- | --- |
| `quote` | it takes `send` (wallet.send, ord.send, dunes.send, dd.mint, …) | built and shown first (`send: false`), signed only after you type `yes`, with one `client_ref` so a retry never pays twice |
| `sign` | it signs or pays at once (a.tip, svc.pay, inscribe, tag.claim, faucet.welcome, …) | its arguments shown, then `yes` |
| `danger` | it drops or changes something not easily undone (chains.remove, apps.uninstall, account.switch, update.now, …) | `yes` first |
| `secret` | its arguments or answer hold secrets (wallet.phrase, wallet.create, wallet.link, …) | `yes` first; the line is never kept in the history |

On the command line a script is never asked: it stops instead, unless `--yes` is given.

## Steering the window (`view`)

| | |
| --- | --- |
| `view` | what the window shows: tab, chain, look, whether the Terminal is docked |
| `view tabs` | every tab |
| `view <tab> [chain]` | show a tab (home, wallet, explorer, browser, chains, options, …), on a chain |
| `view chain <key>` | pick the chain every tab follows |
| `view explorer [chain] <page> [id]` | an Explorer page: `view explorer pep block 1000` |
| `view browse <address>` | the Browser at an address (`view browse pond.arcade`) |
| `view app <name or id>` | open an installed app in its own window |
| `view look <theme or default>` | wear an installed theme (the window reloads) |
| `view read [n]` | the shown tab's text |
| `view buttons`, `view fields` | the shown tab's buttons and fields, numbered, with their ids |
| `view click <n or #id or text>` | click a button (a send, remove, publish, … button is asked first) |
| `view fill <n or #id or label> <value>` | type into a field |
| `view scroll <top or bottom or #id>` | scroll |
| `dock`, `undock`, `close` | the Terminal under the window, as a tab, or away |

Switching tabs from the Terminal tab docks it first, so you see the screen it steers. In a theme's desktop layout
the Terminal is its own window, and `view read/buttons/click/fill` act on the last other window used.
